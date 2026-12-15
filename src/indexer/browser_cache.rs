//! Кэш страниц браузеров: **blockfile**-формат Chromium (Chrome/Edge).
//!
//! Современные версии Chrome обычно используют Simple Cache, но в корпоративных
//! сборках/профилях встречается старый blockfile-кэш: `index` + `data_0..N` + `f_*`.
//! Формат описан в `net/disk_cache/blockfile/disk_format.h`:
//! - `index` — заголовок (368 байт) и хеш-таблица адресов `EntryStore`;
//! - `data_0` — 36-байтные блоки (rankings), `data_1` — 256 (записи), `data_2` — 1024,
//!   `data_3` — 4096 (потоки); данные > 16 КБ лежат в отдельных файлах `f_*`;
//! - у каждого `EntryStore` до 4 потоков: 0 — HTTP-заголовки, 1 — тело ответа.
//!
//! Из кэша берутся только текстовые страницы (`text/*`, `html`, `json`, `xml`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Прочитанная страница из кэша.
#[derive(Debug, Clone)]
pub struct CachedPage {
    pub url: String,
    pub content_type: String,
    /// Текст страницы (тело ответа, декодированное из gzip/deflate при необходимости).
    pub body: String,
}

/// Заголовок блочного файла занимает 8192 байта (структура — первые 60).
const BLOCK_HEADER_SIZE: usize = 8192;
const DATA_MAGIC: u32 = 0xC104_CAC3;
const INDEX_MAGIC: u32 = 0xC103_CAC3;
/// Смещение таблицы в `index` (sizeof(IndexHeader)).
const INDEX_TABLE_OFFSET: usize = 368;
/// Сколько байт ключа помещается в саму запись (дальше — соседние блоки или `f_*`).
/// Максимальный блок blockfile (4 contiguous-блока по 4096).
const MAX_BLOCK_DATA: usize = 4 * 4096;

const INITIALIZED: u32 = 0x8000_0000;
const FILE_TYPE_SHIFT: u32 = 28;
const NUM_BLOCKS_SHIFT: u32 = 24;
const FILE_SELECTOR_SHIFT: u32 = 16;
const START_BLOCK_MASK: u32 = 0xFFFF;
const FILE_NAME_MASK: u32 = 0x0FFF_FFFF;

/// Блочные файлы: `entry_size` → файлы `data_N` по возрастанию `this_file`.
struct BlockFiles {
    by_size: HashMap<i32, Vec<(i16, PathBuf)>>,
    contents: HashMap<PathBuf, Vec<u8>>,
}

impl BlockFiles {
    fn load(dir: &Path) -> Self {
        let mut by_size: HashMap<i32, Vec<(i16, PathBuf)>> = HashMap::new();
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_data = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("data_"));
                if !is_data {
                    continue;
                }
                if let Ok(bytes) = fs::read(&path)
                    && let Some((size, this_file)) = parse_block_header(&bytes)
                {
                    by_size.entry(size).or_default().push((this_file, path));
                }
            }
        }
        let by_size = by_size
            .into_iter()
            .map(|(size, mut files)| {
                files.sort_by_key(|(n, _)| *n);
                (size, files)
            })
            .collect();
        Self {
            by_size,
            contents: HashMap::new(),
        }
    }

    fn file(&mut self, size: i32, selector: u32) -> Option<&[u8]> {
        // Селектор адреса — это номер блочного файла (`this_file`), а не позиция в списке.
        let path = self
            .by_size
            .get(&size)?
            .iter()
            .find(|(n, _)| u32::from(*n as u16) == selector)
            .map(|(_, p)| p.clone())?;
        if !self.contents.contains_key(&path) {
            let bytes = fs::read(&path).ok()?;
            self.contents.insert(path.clone(), bytes);
        }
        self.contents.get(&path).map(Vec::as_slice)
    }

    /// Читает данные по blockfile-адресу (не более `len` байт).
    fn read_addr(&mut self, addr: u32, len: usize) -> Option<Vec<u8>> {
        if addr & INITIALIZED == 0 {
            return None;
        }
        let file_type = (addr >> FILE_TYPE_SHIFT) & 0x7;
        let size = block_size(file_type)?;
        let blocks = num_blocks(addr) as usize;
        let selector = (addr >> FILE_SELECTOR_SHIFT) & 0xFF;
        let start = (addr & START_BLOCK_MASK) as usize;
        let data = self.file(size, selector)?;
        let offset = BLOCK_HEADER_SIZE.checked_add(start.checked_mul(size as usize)?)?;
        let available = (blocks * size as usize).min(len);
        let end = offset.checked_add(available)?;
        data.get(offset..end).map(<[u8]>::to_vec)
    }

    /// Читает поток: blockfile-адрес (до 16 КБ) или отдельный файл `f_*`.
    fn read_stream(&mut self, addr: u32, len: usize, dir: &Path) -> Option<Vec<u8>> {
        if addr & INITIALIZED == 0 || len == 0 {
            return None;
        }
        if (addr >> FILE_TYPE_SHIFT) & 0x7 == 0 {
            let file_no = addr & FILE_NAME_MASK;
            let bytes = fs::read(dir.join(format!("f_{file_no:06x}"))).ok()?;
            return Some(bytes.get(..len.min(bytes.len()))?.to_vec());
        }
        self.read_addr(addr, len.min(MAX_BLOCK_DATA))
    }
}

/// Размер блока по типу файла (`Addr::BlockSizeForFileType`).
fn block_size(file_type: u32) -> Option<i32> {
    Some(match file_type {
        1 => 36,   // rankings
        2 => 256,  // записи
        3 => 1024, // данные
        4 => 4096, // данные
        5 => 8,    // блоки внешних файлов
        6 => 104,  // активные записи
        7 => 48,   // вытесненные записи
        _ => return None,
    })
}

fn num_blocks(addr: u32) -> u32 {
    ((addr >> NUM_BLOCKS_SHIFT) & 0x3) + 1
}

/// Разбирает заголовок блочного файла: `(entry_size, this_file)`.
fn parse_block_header(bytes: &[u8]) -> Option<(i32, i16)> {
    if bytes.len() < 24 {
        return None;
    }
    let magic = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
    if magic != DATA_MAGIC {
        return None;
    }
    let this_file = i16::from_le_bytes(bytes[8..10].try_into().ok()?);
    let entry_size = i32::from_le_bytes(bytes[12..16].try_into().ok()?);
    Some((entry_size, this_file))
}

/// Поля `EntryStore` (256 байт; ключ начинается с 96-го байта).
#[derive(Debug, Default)]
struct EntryStore {
    next: u32,
    state: i32,
    key_len: i32,
    long_key: u32,
    data_size: [i32; 4],
    data_addr: [u32; 4],
}

impl EntryStore {
    fn parse(bytes: &[u8]) -> Self {
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let i32_at = |o: usize| i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        Self {
            next: u32_at(4),
            state: i32_at(20),
            key_len: i32_at(32),
            long_key: u32_at(36),
            data_size: [i32_at(40), i32_at(44), i32_at(48), i32_at(52)],
            data_addr: [u32_at(56), u32_at(60), u32_at(64), u32_at(68)],
        }
    }
}

/// Читает записи кэша из каталога `Cache_Data` (blockfile).
///
/// Возвращает до `limit` текстовых страниц. Ошибки отдельных записей пропускаются.
pub fn read_blockfile_cache(dir: &Path, limit: usize) -> Result<Vec<CachedPage>, String> {
    read_blockfile_cache_with(dir, limit, false)
}

/// Как [`read_blockfile_cache`], но можно включить JS/CSS (`include_assets`).
pub fn read_blockfile_cache_with(
    dir: &Path,
    limit: usize,
    include_assets: bool,
) -> Result<Vec<CachedPage>, String> {
    let index = fs::read(dir.join("index")).map_err(|e| format!("нет index-файла: {e}"))?;
    if index.len() < INDEX_TABLE_OFFSET {
        return Err("index-файл короче заголовка".into());
    }
    let magic = u32::from_le_bytes(index[0..4].try_into().unwrap());
    if magic != INDEX_MAGIC {
        return Err(format!(
            "не blockfile-кэш (magic {magic:#x}); вероятно, используется Simple Cache"
        ));
    }
    let table_len_raw = i32::from_le_bytes(index[28..32].try_into().unwrap());
    let table_len = if table_len_raw == 0 {
        0x1_0000usize
    } else {
        (table_len_raw as usize).max(1)
    };
    let mut blocks = BlockFiles::load(dir);
    let mut out = Vec::new();
    let mut visited: HashSet<u32> = HashSet::new();

    for bucket in 0..table_len {
        let off = INDEX_TABLE_OFFSET + bucket * 4;
        let Some(bytes) = index.get(off..off + 4) else {
            break;
        };
        let mut addr = u32::from_le_bytes(bytes.try_into().unwrap());
        let mut hops = 0;
        while addr & INITIALIZED != 0 && hops < 64 && visited.insert(addr) {
            hops += 1;
            let Some((entry, key)) = read_entry(&mut blocks, addr, dir) else {
                break;
            };
            let next = entry.next;
            if let Some(url) = normalize_key(&key)
                && let Some(page) = read_page(&mut blocks, &entry, &url, dir, include_assets)
            {
                out.push(page);
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            addr = next;
        }
    }
    Ok(out)
}

/// Читает `EntryStore` и его ключ (включая длинные ключи в соседних блоках/файле).
fn read_entry(blocks: &mut BlockFiles, addr: u32, dir: &Path) -> Option<(EntryStore, Vec<u8>)> {
    let blocks_count = num_blocks(addr) as usize;
    let record = blocks.read_addr(addr, blocks_count * 256)?;
    if record.len() < 256 {
        return None;
    }
    let entry = EntryStore::parse(&record);
    if entry.state != 0 {
        // ENTRY_EVICTED / ENTRY_DOOMED — данные недостоверны.
        return None;
    }
    let key_len = usize::try_from(entry.key_len).ok()?;
    if key_len == 0 || key_len > 64 * 1024 {
        return None;
    }
    let key = if key_len <= record.len().saturating_sub(96) {
        record.get(96..96 + key_len)?.to_vec()
    } else {
        blocks.read_stream(entry.long_key, key_len, dir)?
    };
    Some((entry, key))
}

/// Ключ записи → URL: обычный `http(s)://…` или code-cache вида
/// `1/0/_dk_<страница> <origin> <ресурс>` (берём ресурс).
fn normalize_key(key: &[u8]) -> Option<String> {
    let url = std::str::from_utf8(key).ok()?.trim_end_matches('\0');
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(url.to_string());
    }
    if let Some(rest) = url.rsplit_once(' ')
        && let Some(resource) = rest.1.split_whitespace().last()
        && (resource.starts_with("http://") || resource.starts_with("https://"))
    {
        return Some(resource.to_string());
    }
    None
}

/// Читает поток 1 (тело) и отбирает текстовые страницы.
fn read_page(
    blocks: &mut BlockFiles,
    entry: &EntryStore,
    url: &str,
    dir: &Path,
    include_assets: bool,
) -> Option<CachedPage> {
    let size = usize::try_from(entry.data_size[1]).ok()?;
    if size == 0 || size > 8 * 1024 * 1024 {
        return None;
    }
    let headers = blocks
        .read_stream(entry.data_addr[0], entry.data_size[0].max(0) as usize, dir)
        .unwrap_or_default();
    let (content_type, content_encoding) = parse_headers(&headers);
    let is_document = content_type.contains("text/html")
        || content_type.contains("text/plain")
        || content_type.contains("json")
        || content_type.contains("application/xml")
        || content_type.contains("text/xml");
    let is_asset = content_type.contains("javascript") || content_type.contains("text/css");
    let accepted = is_document || (include_assets && is_asset);
    if !accepted {
        return None;
    }
    let raw = blocks.read_stream(entry.data_addr[1], size, dir)?;
    let body = decode_body(&raw, &content_encoding)?;
    if !looks_like_text(&body) {
        return None;
    }
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    Some(CachedPage {
        url: url.to_string(),
        content_type,
        body: body.to_string(),
    })
}

/// Достаёт `Content-Type` и `Content-Encoding` из потока 0.
///
/// В blockfile заголовки лежат после служебного префикса и сертификатов, разделены
/// `\0` (а не `\r\n`), поэтому режем по обоим разделителям.
fn parse_headers(raw: &[u8]) -> (String, String) {
    let text = String::from_utf8_lossy(raw);
    let mut content_type = String::new();
    let mut content_encoding = String::new();
    for part in text.split(['\0', '\n', '\r']) {
        let part = part.trim();
        let lower = part.to_lowercase();
        if let Some(v) = lower.strip_prefix("content-type:") {
            content_type = v.trim().to_string();
        } else if let Some(v) = lower.strip_prefix("content-encoding:") {
            content_encoding = v.trim().to_string();
        }
    }
    (content_type, content_encoding)
}

/// Текст ли это: не больше 5% «мусорных» управляющих байтов.
fn looks_like_text(body: &str) -> bool {
    let total = body.chars().count();
    if total == 0 {
        return false;
    }
    let bad = body
        .chars()
        .filter(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        .count();
    bad * 20 <= total
}

/// Максимум распакованного тела страницы (защита от «бомб» в кэше).
const MAX_UNPACKED_BODY: usize = 32 * 1024 * 1024;

/// Декодирует gzip/deflate/brotli (по магическим байтам или `Content-Encoding`).
fn decode_body(raw: &[u8], encoding: &str) -> Option<String> {
    decode_body_limited(raw, encoding, MAX_UNPACKED_BODY)
}

/// Как [`decode_body`], но с явным лимитом распакованного размера.
fn decode_body_limited(raw: &[u8], encoding: &str, limit: usize) -> Option<String> {
    use std::io::Read as _;

    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(raw)
            .take(limit as u64)
            .read_to_end(&mut out)
            .ok()?;
        return Some(String::from_utf8_lossy(&out).into_owned());
    }
    if encoding.contains("br") {
        let mut cap = CapWriter::new(limit);
        let mut input = std::io::Cursor::new(raw);
        match brotli_decompressor::BrotliDecompress(&mut input, &mut cap) {
            Ok(()) => {}
            // Лимит достигнут — используем то, что успели распаковать.
            Err(_) if !cap.buf.is_empty() => {}
            Err(_) => return None,
        }
        return Some(String::from_utf8_lossy(&cap.buf).into_owned());
    }
    if encoding.contains("deflate") || encoding.contains("gzip") {
        let mut out = Vec::new();
        flate2::read::DeflateDecoder::new(raw)
            .take(limit as u64)
            .read_to_end(&mut out)
            .ok()?;
        return Some(String::from_utf8_lossy(&out).into_owned());
    }
    Some(String::from_utf8_lossy(raw).into_owned())
}

/// Писатель с жёстким лимитом: не даёт распаковке выйти за отведённый размер.
struct CapWriter {
    buf: Vec<u8>,
    limit: usize,
}

impl CapWriter {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
        }
    }
}

impl std::io::Write for CapWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let room = self.limit.saturating_sub(self.buf.len());
        if room == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "лимит распаковки",
            ));
        }
        let take = data.len().min(room);
        self.buf.extend_from_slice(&data[..take]);
        Ok(take)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Стандартные пути blockfile-кэша Chrome/Edge.
pub fn default_cache_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(base);
        dirs.push(base.join("Google/Chrome/User Data/Default/Cache/Cache_Data"));
        dirs.push(base.join("Microsoft/Edge/User Data/Default/Cache/Cache_Data"));
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_header_is_parsed() {
        let mut bytes = vec![0u8; 24];
        bytes[0..4].copy_from_slice(&DATA_MAGIC.to_le_bytes());
        bytes[8..10].copy_from_slice(&3i16.to_le_bytes());
        bytes[12..16].copy_from_slice(&4096i32.to_le_bytes());
        assert_eq!(parse_block_header(&bytes), Some((4096, 3)));
    }

    #[test]
    fn missing_index_is_reported() {
        let dir = std::env::temp_dir().join("poiskovik_cache_missing");
        fs::create_dir_all(&dir).unwrap();
        let err = read_blockfile_cache(&dir, 10).unwrap_err();
        assert!(err.contains("index"), "неожиданная ошибка: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_magic_is_reported() {
        let dir = std::env::temp_dir().join("poiskovik_cache_bad");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("index"), vec![0u8; INDEX_TABLE_OFFSET + 4]).unwrap();
        let err = read_blockfile_cache(&dir, 10).unwrap_err();
        assert!(err.contains("blockfile"), "неожиданная ошибка: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn entries_store_offsets() {
        let mut raw = [0u8; 256];
        raw[4..8].copy_from_slice(&123u32.to_le_bytes());
        raw[20..24].copy_from_slice(&0i32.to_le_bytes());
        raw[32..36].copy_from_slice(&12i32.to_le_bytes());
        raw[40..44].copy_from_slice(&7i32.to_le_bytes());
        raw[56..60].copy_from_slice(&0x8000_0010u32.to_le_bytes());
        raw[96..108].copy_from_slice(b"http://a.com");
        let entry = EntryStore::parse(&raw);
        assert_eq!(entry.next, 123);
        assert_eq!(entry.key_len, 12);
        assert_eq!(entry.data_size[0], 7);
        assert_eq!(entry.data_addr[0], 0x8000_0010);
        assert_eq!(&raw[96..108], b"http://a.com");
    }

    #[test]
    fn long_key_is_read_from_external_file() {
        let dir = std::env::temp_dir().join("poiskovik_cache_longkey");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let url = format!("http://example.com/{}", "a".repeat(180));
        fs::write(dir.join("f_000001"), url.as_bytes()).unwrap();

        let headers = b"HTTP/1.1 200\0Content-Type: text/html\0\0".to_vec();
        let body = b"<html><body>long key page</body></html>".to_vec();
        write_block_file(
            &dir.join("data_3"),
            4096,
            3,
            &[headers.clone(), body.clone()],
        );

        let mut entry = [0u8; 256];
        entry[20..24].copy_from_slice(&0i32.to_le_bytes()); // state NORMAL
        entry[32..36].copy_from_slice(&(url.len() as i32).to_le_bytes());
        // Отдельный файл `f_000001` (тип 0 + инициализированный бит).
        entry[36..40].copy_from_slice(&0x8000_0001u32.to_le_bytes());
        entry[40..44].copy_from_slice(&(headers.len() as i32).to_le_bytes());
        entry[44..48].copy_from_slice(&(body.len() as i32).to_le_bytes());
        entry[56..60].copy_from_slice(&0xC003_0000u32.to_le_bytes());
        entry[60..64].copy_from_slice(&0xC003_0001u32.to_le_bytes());
        write_block_file(&dir.join("data_1"), 256, 1, &[entry.to_vec()]);

        let mut index = vec![0u8; INDEX_TABLE_OFFSET + 16];
        index[0..4].copy_from_slice(&INDEX_MAGIC.to_le_bytes());
        index[4..8].copy_from_slice(&0x0003_0000u32.to_le_bytes());
        index[8..12].copy_from_slice(&1i32.to_le_bytes());
        index[28..32].copy_from_slice(&4i32.to_le_bytes());
        index[INDEX_TABLE_OFFSET..INDEX_TABLE_OFFSET + 4]
            .copy_from_slice(&0xA001_0000u32.to_le_bytes());
        fs::write(dir.join("index"), index).unwrap();

        let pages = read_blockfile_cache(&dir, 10).unwrap();
        assert_eq!(pages.len(), 1, "страницы: {pages:?}");
        assert_eq!(pages[0].url, url, "длинный ключ должен читаться из f_*");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompression_respects_limit() {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&vec![b'a'; 1_000_000]).unwrap();
        let gz = encoder.finish().unwrap();
        let body = decode_body_limited(&gz, "gzip", 1000).expect("gzip распаковывается");
        assert_eq!(body.len(), 1000, "распаковка должна обрезаться по лимиту");
    }

    #[test]
    fn key_is_normalized_only_for_http() {
        assert_eq!(
            normalize_key(b"https://a.com\0"),
            Some("https://a.com".into())
        );
        assert_eq!(normalize_key(b"_dk_https://a.com"), None);
        assert_eq!(normalize_key(b"ftp://a.com"), None);
        // code-cache ключ: `1/0/_dk_<страница> <origin> <ресурс>`.
        assert_eq!(
            normalize_key(b"1/0/_dk_https://site https://site https://site/a.js\0"),
            Some("https://site/a.js".into())
        );
    }

    #[test]
    fn headers_are_parsed_after_null_separators() {
        let raw = b"\x01\x02\x03\0HTTP/1.1 200\0Content-Type: text/html; charset=utf-8\0Content-Encoding: br\0\0";
        let (ct, ce) = parse_headers(raw);
        assert_eq!(ct, "text/html; charset=utf-8");
        assert_eq!(ce, "br");
        assert_eq!(parse_headers(b"garbage"), (String::new(), String::new()));
    }

    #[test]
    fn text_detection_rejects_binary() {
        assert!(looks_like_text("привет, мир\nстрока"));
        assert!(!looks_like_text("\u{1}\u{2}\u{3}\u{4}\u{5}"));
    }

    /// Пишет блочный файл: заголовок (8192) + блоки по `entry_size`.
    fn write_block_file(path: &Path, entry_size: usize, this_file: i16, blocks: &[Vec<u8>]) {
        let max_entries = 16usize;
        let mut data = vec![0u8; BLOCK_HEADER_SIZE + entry_size * max_entries];
        data[0..4].copy_from_slice(&DATA_MAGIC.to_le_bytes());
        data[4..8].copy_from_slice(&0x0002_0000u32.to_le_bytes()); // version 2.0
        data[8..10].copy_from_slice(&this_file.to_le_bytes());
        data[12..16].copy_from_slice(&(entry_size as i32).to_le_bytes());
        data[16..20].copy_from_slice(&(blocks.len() as i32).to_le_bytes());
        data[20..24].copy_from_slice(&(max_entries as i32).to_le_bytes());
        for (i, block) in blocks.iter().enumerate() {
            let off = BLOCK_HEADER_SIZE + i * entry_size;
            data[off..off + block.len()].copy_from_slice(block);
        }
        fs::write(path, data).unwrap();
    }

    #[test]
    fn synthetic_cache_entry_is_read_end_to_end() {
        let dir = std::env::temp_dir().join("poiskovik_cache_synth");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let headers = b"HTTP/1.1 200\0Content-Type: text/html; charset=utf-8\0\0".to_vec();
        let body =
            b"<html><head><title>Synth</title></head><body>hello cache</body></html>".to_vec();
        write_block_file(
            &dir.join("data_3"),
            4096,
            3,
            &[headers.clone(), body.clone()],
        );

        let mut entry = [0u8; 256];
        let url = b"http://example.com/page";
        entry[20..24].copy_from_slice(&0i32.to_le_bytes()); // state NORMAL
        entry[32..36].copy_from_slice(&(url.len() as i32).to_le_bytes());
        entry[40..44].copy_from_slice(&(headers.len() as i32).to_le_bytes());
        entry[44..48].copy_from_slice(&(body.len() as i32).to_le_bytes());
        // type=4 (4096), 1 block, selector=3, start=0/1
        entry[56..60].copy_from_slice(&0xC003_0000u32.to_le_bytes());
        entry[60..64].copy_from_slice(&0xC003_0001u32.to_le_bytes());
        entry[96..96 + url.len()].copy_from_slice(url);
        write_block_file(&dir.join("data_1"), 256, 1, &[entry.to_vec()]);

        // index: заголовок 368 байт + таблица из 4 адресов.
        let mut index = vec![0u8; INDEX_TABLE_OFFSET + 16];
        index[0..4].copy_from_slice(&INDEX_MAGIC.to_le_bytes());
        index[4..8].copy_from_slice(&0x0003_0000u32.to_le_bytes());
        index[8..12].copy_from_slice(&1i32.to_le_bytes());
        index[28..32].copy_from_slice(&4i32.to_le_bytes());
        // type=2 (256), selector=1, start=0
        index[INDEX_TABLE_OFFSET..INDEX_TABLE_OFFSET + 4]
            .copy_from_slice(&0xA001_0000u32.to_le_bytes());
        fs::write(dir.join("index"), index).unwrap();

        let pages = read_blockfile_cache(&dir, 10).unwrap();
        assert_eq!(pages.len(), 1, "ожидалась одна страница: {pages:?}");
        assert_eq!(pages[0].url, "http://example.com/page");
        assert_eq!(pages[0].content_type, "text/html; charset=utf-8");
        assert!(pages[0].body.contains("hello cache"));
        let _ = fs::remove_dir_all(&dir);
    }
}
