//! Внешний content-addressed store (этап V5): содержимое документов хранится
//! вне docstore Tantivy, один раз на hash, сжато zstd, с индексом смещений и
//! LRU-кэшем декодирования для сниппетов TopDocs.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::tmp_path;

pub const CONTENT_DAT_FILE: &str = "docs_content.dat";
pub const CONTENT_IDX_FILE: &str = "docs_content.idx";
const CONTENT_IDX_MAGIC: [u8; 8] = *b"GDCIDX01";
const RECORD_MAGIC: u32 = 0x3143_4447; // "GDC1"
const CODEC_ZSTD: u8 = 1;
const RECORD_HEADER_LEN: usize = 4 + 8 + 8 + 8 + 1;
const DEFAULT_ZSTD_LEVEL: i32 = 1;
const CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const CACHE_MAX_ENTRIES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentEntry {
    pub offset: u64,
    pub comp_len: u64,
    pub raw_len: u64,
    pub codec: u8,
}

/// Загружает idx-файл content store (пустая карта при отсутствии/повреждении).
fn load_index_map(dir: &Path) -> HashMap<u64, ContentEntry> {
    (|| -> Option<HashMap<u64, ContentEntry>> {
        let file = File::open(dir.join(CONTENT_IDX_FILE)).ok()?;
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).ok()?;
        if magic != CONTENT_IDX_MAGIC {
            return None;
        }
        let mut b = [0u8; 8];
        r.read_exact(&mut b).ok()?;
        let count = u64::from_le_bytes(b);
        if count > 20_000_000 {
            return None;
        }
        let mut map = HashMap::with_capacity(count.min(2_000_000) as usize);
        for _ in 0..count {
            r.read_exact(&mut b).ok()?;
            let hash = u64::from_le_bytes(b);
            let mut e = [0u8; 8];
            r.read_exact(&mut e).ok()?;
            let offset = u64::from_le_bytes(e);
            r.read_exact(&mut e).ok()?;
            let comp_len = u64::from_le_bytes(e);
            r.read_exact(&mut e).ok()?;
            let raw_len = u64::from_le_bytes(e);
            let mut c = [0u8; 1];
            r.read_exact(&mut c).ok()?;
            map.insert(
                hash,
                ContentEntry {
                    offset,
                    comp_len,
                    raw_len,
                    codec: c[0],
                },
            );
        }
        Some(map)
    })()
    .unwrap_or_default()
}

fn save_index_map(dir: &Path, entries: &HashMap<u64, ContentEntry>) -> io::Result<()> {
    let tmp = tmp_path(dir, CONTENT_IDX_FILE);
    {
        let file = File::create(&tmp)?;
        let mut w = BufWriter::new(file);
        w.write_all(&CONTENT_IDX_MAGIC)?;
        w.write_all(&(entries.len() as u64).to_le_bytes())?;
        let mut keys: Vec<u64> = entries.keys().copied().collect();
        keys.sort_unstable();
        for hash in keys {
            let e = entries[&hash];
            w.write_all(&hash.to_le_bytes())?;
            w.write_all(&e.offset.to_le_bytes())?;
            w.write_all(&e.comp_len.to_le_bytes())?;
            w.write_all(&e.raw_len.to_le_bytes())?;
            w.write_all(&[e.codec])?;
        }
        w.flush()?;
        w.get_ref().sync_all()?;
    }
    std::fs::rename(&tmp, dir.join(CONTENT_IDX_FILE))?;
    Ok(())
}

struct CacheState {
    set: HashMap<u64, (String, u64)>,
    order: VecDeque<(u64, u64)>,
    bytes: usize,
    tick: u64,
}

impl CacheState {
    fn new() -> Self {
        Self {
            set: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            tick: 0,
        }
    }

    fn get(&mut self, hash: u64) -> Option<String> {
        self.tick += 1;
        let tick = self.tick;
        if let Some((s, t)) = self.set.get_mut(&hash) {
            *t = tick;
            self.order.push_back((hash, tick));
            return Some(s.clone());
        }
        None
    }

    fn insert(&mut self, hash: u64, content: String) {
        if content.len() > CACHE_MAX_BYTES {
            return;
        }
        self.tick += 1;
        let tick = self.tick;
        if let Some((old, _)) = self.set.insert(hash, (content.clone(), tick)) {
            self.bytes = self.bytes.saturating_sub(old.len());
        }
        self.bytes += content.len();
        self.order.push_back((hash, tick));
        while self.set.len() > CACHE_MAX_ENTRIES || self.bytes > CACHE_MAX_BYTES {
            let Some((old_hash, old_tick)) = self.order.pop_front() else {
                break;
            };
            if self.set.get(&old_hash).is_some_and(|(_, t)| *t == old_tick)
                && let Some((old, _)) = self.set.remove(&old_hash)
            {
                self.bytes = self.bytes.saturating_sub(old.len());
            }
        }
    }
}

/// Читает точный диапазон по смещению, не меняя позицию файлового курсора
/// (нужно для параллельного чтения TopDocs из нескольких потоков rayon).
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = {
            use std::os::windows::fs::FileExt;
            file.seek_read(buf, offset)?
        };
        #[cfg(unix)]
        let n = {
            use std::os::unix::fs::FileExt;
            file.read_at(buf, offset)?
        };
        #[cfg(not(any(windows, unix)))]
        let n = {
            use std::io::{Seek, SeekFrom};
            let mut f = file.try_clone()?;
            f.seek(SeekFrom::Start(offset))?;
            f.read(buf)?
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF в content store",
            ));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// Читатель внешнего content store для поиска/сниппетов.
pub struct ContentStore {
    entries: HashMap<u64, ContentEntry>,
    cache: Mutex<CacheState>,
    dat: Option<File>,
}

impl ContentStore {
    fn from_entries(dir: &Path, entries: HashMap<u64, ContentEntry>) -> Self {
        let dat = File::open(dir.join(CONTENT_DAT_FILE)).ok();
        Self {
            entries,
            cache: Mutex::new(CacheState::new()),
            dat,
        }
    }

    pub fn load(dir: &Path) -> Self {
        Self::from_entries(dir, load_index_map(dir))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, hash: u64) -> bool {
        self.entries.contains_key(&hash)
    }

    fn read_entry(&self, entry: ContentEntry) -> Option<String> {
        if entry.codec != CODEC_ZSTD || entry.raw_len > 2 * 1024 * 1024 * 1024 {
            return None;
        }
        let file = self.dat.as_ref()?;
        let mut header = [0u8; RECORD_HEADER_LEN];
        read_exact_at(file, &mut header, entry.offset).ok()?;
        let magic = u32::from_le_bytes(header[0..4].try_into().ok()?);
        if magic != RECORD_MAGIC {
            return None;
        }
        let raw_len = u64::from_le_bytes(header[12..20].try_into().ok()?);
        let comp_len = u64::from_le_bytes(header[20..28].try_into().ok()?);
        let codec = header[28];
        if raw_len != entry.raw_len || comp_len != entry.comp_len || codec != entry.codec {
            return None;
        }
        let mut comp = vec![0u8; comp_len as usize];
        read_exact_at(file, &mut comp, entry.offset + RECORD_HEADER_LEN as u64).ok()?;
        let raw = zstd::stream::decode_all(&comp[..]).ok()?;
        if raw.len() as u64 != raw_len {
            return None;
        }
        Some(String::from_utf8_lossy(&raw).into_owned())
    }

    pub fn get(&self, hash: u64) -> Option<String> {
        if hash == 0 {
            return None;
        }
        if let Ok(mut cache) = self.cache.lock()
            && let Some(v) = cache.get(hash)
        {
            return Some(v);
        }
        let entry = *self.entries.get(&hash)?;
        let content = self.read_entry(entry)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(hash, content.clone());
        }
        Some(content)
    }

    /// Одноразовое чтение по hash (для миграции/переназначения канона).
    pub fn read_hash(dir: &Path, hash: u64) -> Option<String> {
        if hash == 0 {
            return None;
        }
        let entries = load_index_map(dir);
        let entry = *entries.get(&hash)?;
        let store = Self::from_entries(dir, entries);
        store.read_entry(entry)
    }
}

/// Потоковая запись content store (append-only dat + атомарный idx).
pub struct ContentStoreWriter {
    dir: PathBuf,
    file: File,
    entries: HashMap<u64, ContentEntry>,
    offset: u64,
    level: i32,
    dirty: bool,
}

impl ContentStoreWriter {
    pub fn open(dir: &Path, level: i32) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let entries = load_index_map(dir);
        let dat = dir.join(CONTENT_DAT_FILE);
        let file = OpenOptions::new().create(true).append(true).open(&dat)?;
        let offset = file.metadata()?.len();
        Ok(Self {
            dir: dir.to_path_buf(),
            file,
            entries,
            offset,
            level,
            dirty: false,
        })
    }

    pub fn open_default(dir: &Path) -> io::Result<Self> {
        Self::open(dir, DEFAULT_ZSTD_LEVEL)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Сохраняет content по hash (если уже есть — считаем контент неизменным).
    pub fn put(&mut self, hash: u64, content: &str) -> io::Result<()> {
        if hash == 0 || content.is_empty() || self.entries.contains_key(&hash) {
            return Ok(());
        }
        let comp = zstd::stream::encode_all(content.as_bytes(), self.level)?;
        let record_offset = self.offset;
        let mut header = [0u8; RECORD_HEADER_LEN];
        header[0..4].copy_from_slice(&RECORD_MAGIC.to_le_bytes());
        header[4..12].copy_from_slice(&hash.to_le_bytes());
        header[12..20].copy_from_slice(&(content.len() as u64).to_le_bytes());
        header[20..28].copy_from_slice(&(comp.len() as u64).to_le_bytes());
        header[28] = CODEC_ZSTD;
        self.file.write_all(&header)?;
        self.file.write_all(&comp)?;
        let rec_len = (RECORD_HEADER_LEN + comp.len()) as u64;
        self.entries.insert(
            hash,
            ContentEntry {
                offset: record_offset,
                comp_len: comp.len() as u64,
                raw_len: content.len() as u64,
                codec: CODEC_ZSTD,
            },
        );
        self.offset += rec_len;
        self.dirty = true;
        Ok(())
    }

    pub fn flush_index(&mut self) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        self.file.flush()?;
        save_index_map(&self.dir, &self.entries)?;
        self.dirty = false;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.sync_all()?;
        save_index_map(&self.dir, &self.entries)?;
        self.dirty = false;
        Ok(())
    }
}

impl Drop for ContentStoreWriter {
    fn drop(&mut self) {
        if self.dirty {
            let _ = self.file.flush();
            let _ = save_index_map(&self.dir, &self.entries);
        }
    }
}

/// Удаляет файлы content store (при пересоздании кандидата).
pub fn remove_content_store(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(CONTENT_DAT_FILE));
    let _ = std::fs::remove_file(dir.join(CONTENT_IDX_FILE));
}

/// Пересобирает content store из карты docs_meta и старого content store:
/// удаляет неиспользуемые после удалений/обновлений записи. Если у документа
/// контента в старом сторе нет (V2-индекс), операция не меняет стор.
pub fn compact_content_store_from_store(dir: &Path, keep_hashes: &[u64]) -> io::Result<()> {
    let old = ContentStore::load(dir);
    if old.is_empty() {
        return Ok(());
    }
    let keep: std::collections::HashSet<u64> = keep_hashes.iter().copied().collect();
    let tmp_dir = tmp_path(dir, "content-compact");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let mut writer = ContentStoreWriter::open_default(&tmp_dir)?;
    for &hash in &keep {
        if let Some(content) = old.get(hash) {
            writer.put(hash, &content)?;
        }
    }
    writer.finish()?;
    let dat = tmp_dir.join(CONTENT_DAT_FILE);
    let idx = tmp_dir.join(CONTENT_IDX_FILE);
    let _ = std::fs::rename(dat, dir.join(CONTENT_DAT_FILE));
    let _ = std::fs::rename(idx, dir.join(CONTENT_IDX_FILE));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(())
}
