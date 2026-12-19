//! Метаданные документов, контейнеры и операции инкрементального обновления.
//!
//! Вынесено из `storage/mod.rs`: `DocMeta`/`DocInfo`, `docs_meta.bin` + ops-журнал,
//! `docs_containers.*`, подсчёт документов по префиксам папок.

use super::*;

/// Метаданные документа для `docs_meta.bin` (без текста).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocMeta {
    pub path: String,
    pub file_name: String,
    pub title: String,
    pub category: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub hash: u64,
}

impl DocMeta {
    pub fn from_document(doc: &Document, hash: u64) -> Self {
        Self {
            path: doc.path.clone(),
            file_name: doc.file_name.clone(),
            title: doc.title.clone().unwrap_or_default(),
            category: doc.category.as_xml_str().to_string(),
            size: doc.size,
            mtime_ms: doc.mtime_ms,
            hash,
        }
    }
}

pub(super) const DOCS_META_FILE: &str = "docs_meta.bin";
pub(super) const DOCS_META_LOG: &str = "docs_meta.log";
/// Сайдкар групп дубликатов контента (V3): hash -> пути (канонический первый).
const DUPS_FILE: &str = "docs_dups.bin";
const DUPS_MAGIC: [u8; 8] = *b"GDDUPS01";
/// Карта групп дубликатов: hash != 0 -> отсортированные пути (len >= 2).
pub type DupsMap = std::collections::HashMap<u64, Vec<String>>;

fn build_dups_map(map: &DocInfoMap) -> DupsMap {
    let mut groups: DupsMap = DupsMap::new();
    for (path, info) in map {
        if info.hash != 0 {
            groups.entry(info.hash).or_default().push(path.clone());
        }
    }
    groups.retain(|_, paths| paths.len() >= 2);
    for paths in groups.values_mut() {
        paths.sort();
    }
    groups
}

/// Сохраняет сайдкар дубликатов из полной карты docs_meta (атомарно, zlib).
pub fn save_dups(dir: &Path, map: &DocInfoMap) -> io::Result<()> {
    let groups = build_dups_map(map);
    let tmp = tmp_path(dir, DUPS_FILE);
    {
        let file = File::create(&tmp)?;
        let mut out = BufWriter::new(file);
        out.write_all(&DUPS_MAGIC)?;
        let mut encoder = ZlibEncoder::new(out, Compression::default());
        let mut hashes: Vec<u64> = groups.keys().copied().collect();
        hashes.sort_unstable();
        encoder.write_all(&(hashes.len() as u64).to_le_bytes())?;
        for hash in hashes {
            let paths = &groups[&hash];
            encoder.write_all(&hash.to_le_bytes())?;
            encoder.write_all(&(paths.len() as u32).to_le_bytes())?;
            for p in paths {
                let bytes = p.as_bytes();
                let len = u32::try_from(bytes.len()).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "путь дубликата слишком длинный",
                    )
                })?;
                encoder.write_all(&len.to_le_bytes())?;
                encoder.write_all(bytes)?;
            }
        }
        let mut out = encoder.finish()?;
        out.flush()?;
        out.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(DUPS_FILE))?;
    Ok(())
}

/// Загружает сайдкар дубликатов; при отсутствии/повреждении — пустая карта
/// (старый индекс без сайдкара продолжает работать по хешам в выдаче).
pub fn load_dups(dir: &Path) -> DupsMap {
    (|| -> Option<DupsMap> {
        let file = File::open(dir.join(DUPS_FILE)).ok()?;
        let mut reader = BufReader::new(file);
        let mut magic = [0u8; 8];
        reader.read_exact(&mut magic).ok()?;
        if magic != DUPS_MAGIC {
            return None;
        }
        let mut decoder = ZlibDecoder::new(reader);
        let mut b = [0u8; 8];
        decoder.read_exact(&mut b).ok()?;
        let count = u64::from_le_bytes(b);
        if count > 100_000_000 {
            return None;
        }
        let mut map = DupsMap::new();
        for _ in 0..count {
            let mut hb = [0u8; 8];
            decoder.read_exact(&mut hb).ok()?;
            let hash = u64::from_le_bytes(hb);
            let mut lb = [0u8; 4];
            decoder.read_exact(&mut lb).ok()?;
            let n = u32::from_le_bytes(lb) as usize;
            if n == 0 || n > 1_000_000 {
                return None;
            }
            let mut paths = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                decoder.read_exact(&mut lb).ok()?;
                let len = u32::from_le_bytes(lb) as usize;
                if len == 0 || len > 1 << 20 {
                    return None;
                }
                let mut buf = vec![0u8; len];
                decoder.read_exact(&mut buf).ok()?;
                paths.push(String::from_utf8(buf).ok()?);
            }
            map.insert(hash, paths);
        }
        Some(map)
    })()
    .unwrap_or_default()
}

/// Перестраивает сайдкар дубликатов по текущей карте docs_meta.
pub fn rebuild_dups(dir: &Path, map: &DocInfoMap) -> io::Result<()> {
    save_dups(dir, map)
}
/// Заголовок версии `docs_meta.bin`; старые файлы без заголовка читаются как
/// legacy-формат (первое u64 — сразу количество записей).
/// Магия нового сжатого формата `docs_meta.bin` (GDDMETA2, zlib).
pub(super) const DOCS_META_MAGIC: [u8; 8] = *b"GDDMETA2";
/// Магия прежнего несжатого формата (читается для обратной совместимости).
const DOCS_META_LEGACY_MAGIC: [u8; 8] = *b"GDDMETA1";
/// Журнал операций вотчера (upsert/delete в порядке применения). Отдельный от
/// `docs_meta.log` (там исторически только upsert'ы): старые журналы читаются
/// первыми, затем операции применяются по порядку.
pub(super) const DOCS_META_OPS: &str = "docs_meta.ops";
const META_OPS_MAGIC: [u8; 8] = *b"GDMETA01";
/// Порог компактирования журнала операций в `docs_meta.bin`.
const META_OPS_COMPACT_BYTES: u64 = 32 * 1024 * 1024;

/// Операция над метаданными документов (журнал вотчера).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MetaOp {
    Upsert(Vec<DocMeta>),
    Delete(Vec<String>),
}
const DOCS_CONTAINERS_FILE: &str = "docs_containers.bin";
const DOCS_CONTAINERS_LOG: &str = "docs_containers.log";
/// Версия формата сайдкара контейнеров (zip/mbox): при несовпадении файл
/// игнорируется (контейнеры один раз переразбираются, данные не теряются).
const DOCS_CONTAINERS_VERSION: u32 = 1;

/// Метаданные файла-контейнера (zip/mbox), чьи документы хранятся под ключами
/// `container!entry` / `container#N`: позволяет не переразбирать неизменённый архив
/// и корректно сохранять его внутренние документы при prune.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub mtime_ms: i64,
    pub size: u64,
}

/// Карта контейнеров: путь к архиву/`.mbox` → его mtime/size.
pub type ContainerMap = std::collections::HashMap<String, ContainerInfo>;

/// Читает сайдкар контейнеров (база + журнал изменений). Ошибки/старый формат
/// не роняют индекс: возвращается то, что удалось прочитать.
pub fn load_containers(dir: &Path) -> ContainerMap {
    let mut map = ContainerMap::new();
    if let Ok(file) = File::open(dir.join(DOCS_CONTAINERS_FILE)) {
        let mut reader = BufReader::new(file);
        let mut ver = [0u8; 4];
        if reader.read_exact(&mut ver).is_ok() && u32::from_le_bytes(ver) == DOCS_CONTAINERS_VERSION
        {
            let mut len_bytes = [0u8; 8];
            if reader.read_exact(&mut len_bytes).is_ok() {
                let count = u64::from_le_bytes(len_bytes);
                if count <= 10_000_000 {
                    for _ in 0..count {
                        match bincode::deserialize_from::<_, (String, ContainerInfo)>(&mut reader) {
                            Ok((path, info)) => {
                                map.insert(path, info);
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        }
    }
    if let Ok(file) = File::open(dir.join(DOCS_CONTAINERS_LOG)) {
        let mut reader = BufReader::new(file);
        loop {
            let mut len_bytes = [0u8; 8];
            if reader.read_exact(&mut len_bytes).is_err() {
                break;
            }
            let len = u64::from_le_bytes(len_bytes);
            if len == 0 || len > 1 << 30 {
                break;
            }
            let mut buf = vec![0u8; len as usize];
            if reader.read_exact(&mut buf).is_err() {
                break;
            }
            match bincode::deserialize::<Vec<(String, ContainerInfo)>>(&buf) {
                Ok(list) => {
                    for (path, info) in list {
                        map.insert(path, info);
                    }
                }
                Err(_) => break,
            }
        }
    }
    map
}

/// Дописывает изменения контейнеров в журнал (маленькая запись).
pub fn append_containers(dir: &Path, entries: &[(String, ContainerInfo)]) -> io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let payload =
        bincode::serialize(entries).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(DOCS_CONTAINERS_LOG))?;
    file.write_all(&(payload.len() as u64).to_le_bytes())?;
    file.write_all(&payload)?;
    file.flush()?;
    Ok(())
}

/// Полная атомарная запись сайдкара контейнеров и очистка журнала.
pub fn save_containers(dir: &Path, map: &ContainerMap) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, DOCS_CONTAINERS_FILE);
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        writer.write_all(&DOCS_CONTAINERS_VERSION.to_le_bytes())?;
        writer.write_all(&(map.len() as u64).to_le_bytes())?;
        for (path, info) in map {
            bincode::serialize_into(&mut writer, &(path, info))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(DOCS_CONTAINERS_FILE))?;
    let _ = fs::remove_file(dir.join(DOCS_CONTAINERS_LOG));
    Ok(())
}

/// Метаданные документа в памяти: **без пути** (путь — ключ `HashMap`), чтобы
/// не хранить каждую строку пути дважды (на 5 млн это ~0.5 ГБ).
#[derive(Debug, Clone)]
pub struct DocInfo {
    pub file_name: String,
    pub title: String,
    pub category: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub hash: u64,
}

impl DocInfo {
    pub fn from_document(doc: &Document, hash: u64) -> Self {
        Self {
            file_name: doc.file_name.clone(),
            title: doc.title.clone().unwrap_or_default(),
            category: doc.category.as_xml_str().to_string(),
            size: doc.size,
            mtime_ms: doc.mtime_ms,
            hash,
        }
    }

    pub fn from_meta(meta: &DocMeta) -> Self {
        Self {
            file_name: meta.file_name.clone(),
            title: meta.title.clone(),
            category: meta.category.clone(),
            size: meta.size,
            mtime_ms: meta.mtime_ms,
            hash: meta.hash,
        }
    }
}

/// Карта метаданных: путь → сведения о документе.
pub type DocInfoMap = std::collections::HashMap<String, DocInfo>;

/// Представление записи для записи в `docs_meta.bin` без клонирования пути.
#[derive(Serialize)]
struct DocMetaRef<'a> {
    path: &'a str,
    file_name: &'a str,
    title: &'a str,
    category: &'a str,
    size: u64,
    mtime_ms: i64,
    hash: u64,
}

/// Загружает метаданные всех документов (база + журнал изменений) без текстов.
///
/// База читается потоково, запись за записью — без промежуточного `Vec<DocMeta>`
/// (на 5 млн документов это экономит несколько гигабайт пиковой памяти).
/// Открывает поток с базовыми метаданными: распаковывает GDDMETA2 (zlib)
/// или возвращает сырой поток старого `GDDMETA1`/legacy-без-magic.
fn open_docs_meta_base(dir: &Path) -> Option<Box<dyn Read>> {
    let mut file = File::open(dir.join(DOCS_META_FILE)).ok()?;
    let mut first = [0u8; 8];
    file.read_exact(&mut first).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    if first == DOCS_META_MAGIC {
        // Magic уже прочитан — пропускаем его для zlib-декодера.
        file.seek(SeekFrom::Start(8)).ok()?;
        Some(Box::new(ZlibDecoder::new(file)))
    } else {
        Some(Box::new(file))
    }
}

/// Читает записи базового файла (внутри — прежний формат GDDMETA1/count).
fn read_docs_meta_base<R: Read>(mut reader: R, sink: &mut dyn FnMut(DocMeta)) {
    let mut first = [0u8; 8];
    if reader.read_exact(&mut first).is_err() {
        return;
    }
    let count = if first == DOCS_META_LEGACY_MAGIC || first == DOCS_META_MAGIC {
        let mut len_bytes = [0u8; 8];
        if reader.read_exact(&mut len_bytes).is_ok() {
            u64::from_le_bytes(len_bytes)
        } else {
            0
        }
    } else {
        u64::from_le_bytes(first)
    };
    for _ in 0..count {
        match bincode::deserialize_from::<_, DocMeta>(&mut reader) {
            Ok(meta) => sink(meta),
            Err(_) => break,
        }
    }
}

/// Загружает метаданные документов (база + log + ops для совместимости).
pub fn load_docs_meta(dir: &Path) -> DocInfoMap {
    let mut map: DocInfoMap = std::collections::HashMap::new();
    if let Some(reader) = open_docs_meta_base(dir) {
        read_docs_meta_base(reader, &mut |meta| {
            let info = DocInfo::from_meta(&meta);
            map.insert(meta.path, info);
        });
    }
    if let Ok(file) = File::open(dir.join(DOCS_META_LOG)) {
        let mut reader = BufReader::new(file);
        loop {
            let mut len_bytes = [0u8; 8];
            if reader.read_exact(&mut len_bytes).is_err() {
                break;
            }
            let len = u64::from_le_bytes(len_bytes);
            if len == 0 || len > 1 << 30 {
                break;
            }
            let mut buf = vec![0u8; len as usize];
            if reader.read_exact(&mut buf).is_err() {
                break;
            }
            match bincode::deserialize::<Vec<DocMeta>>(&buf) {
                Ok(list) => {
                    for meta in list {
                        let info = DocInfo::from_meta(&meta);
                        map.insert(meta.path, info);
                    }
                }
                Err(_) => break,
            }
        }
    }
    // Новый журнал операций вотчера: upsert/delete в порядке записи.
    if let Ok(file) = File::open(dir.join(DOCS_META_OPS)) {
        let mut reader = BufReader::new(file);
        let mut magic = [0u8; 8];
        if reader.read_exact(&mut magic).is_ok() && magic == META_OPS_MAGIC {
            loop {
                let mut len_bytes = [0u8; 8];
                if reader.read_exact(&mut len_bytes).is_err() {
                    break;
                }
                let len = u64::from_le_bytes(len_bytes);
                if len == 0 || len > 1 << 30 {
                    break;
                }
                let mut buf = vec![0u8; len as usize];
                if reader.read_exact(&mut buf).is_err() {
                    break;
                }
                match bincode::deserialize::<MetaOp>(&buf) {
                    Ok(MetaOp::Upsert(list)) => {
                        for meta in list {
                            let info = DocInfo::from_meta(&meta);
                            map.insert(meta.path, info);
                        }
                    }
                    Ok(MetaOp::Delete(paths)) => {
                        for path in paths {
                            map.remove(&path);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    map
}

/// Дописывает операции вотчера (upsert/delete) в `docs_meta.ops`.
pub fn append_meta_ops(dir: &Path, ops: &[MetaOp]) -> io::Result<()> {
    if ops.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let path = dir.join(DOCS_META_OPS);
    let existing_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    if existing_len == 0 {
        file.write_all(&META_OPS_MAGIC)?;
    }
    for op in ops {
        let payload =
            bincode::serialize(op).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        file.write_all(&(payload.len() as u64).to_le_bytes())?;
        file.write_all(&payload)?;
    }
    file.flush()?;
    Ok(())
}

/// Компактирует разросшийся журнал операций вотчера в `docs_meta.bin`.
pub fn compact_meta_if_needed(dir: &Path, map: &DocInfoMap) -> io::Result<()> {
    let len = fs::metadata(dir.join(DOCS_META_OPS))
        .map(|m| m.len())
        .unwrap_or(0);
    if len > META_OPS_COMPACT_BYTES {
        save_docs_meta(dir, map)?;
    }
    Ok(())
}

/// Дописывает изменения метаданных (маленькие записи без содержимого).
pub fn append_docs_meta(dir: &Path, metas: &[DocMeta]) -> io::Result<()> {
    if metas.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let payload =
        bincode::serialize(metas).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(DOCS_META_LOG))?;
    file.write_all(&(payload.len() as u64).to_le_bytes())?;
    file.write_all(&payload)?;
    file.flush()?;
    Ok(())
}

/// Полная компиляция метаданных (атомарно) и очистка журнала изменений.
pub fn save_docs_meta(dir: &Path, map: &DocInfoMap) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, DOCS_META_FILE);
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        writer.write_all(&DOCS_META_MAGIC)?;
        let mut encoder = ZlibEncoder::new(writer, Compression::default());
        encoder.write_all(&DOCS_META_LEGACY_MAGIC)?;
        encoder.write_all(&(map.len() as u64).to_le_bytes())?;
        for (path, info) in map {
            let record = DocMetaRef {
                path,
                file_name: &info.file_name,
                title: &info.title,
                category: &info.category,
                size: info.size,
                mtime_ms: info.mtime_ms,
                hash: info.hash,
            };
            bincode::serialize_into(&mut encoder, &record)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        let mut writer = encoder.finish()?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(DOCS_META_FILE))?;
    let _ = fs::remove_file(dir.join(DOCS_META_LOG));
    let _ = fs::remove_file(dir.join(DOCS_META_OPS));
    save_dups(dir, map)?;
    Ok(())
}

/// Переупаковывает живые метаданные в сжатый GDDMETA2 и удаляет старые
/// `docs_meta.log`/`docs_meta.ops`. Возвращает число документов.
pub fn compact_docs_meta(dir: &Path) -> io::Result<usize> {
    let map = load_docs_meta(dir);
    save_docs_meta(dir, &map)?;
    Ok(map.len())
}

/// Считает документы по префиксам путей (корням) потоково по `docs_meta` —
/// без загрузки всего списка путей в память (для счётчиков в настройках).
pub fn count_meta_by_prefix(dir: &Path, prefixes: &[String]) -> Vec<usize> {
    if prefixes.is_empty() {
        return Vec::new();
    }
    let norm: Vec<String> = prefixes
        .iter()
        .map(|p| {
            p.trim_end_matches(['\\', '/'])
                .to_lowercase()
                .replace('/', "\\")
        })
        .collect();
    let mut counts = vec![0usize; norm.len()];
    let count_one = |path: &str, counts: &mut Vec<usize>| {
        let lower = path.to_lowercase();
        for (i, prefix) in norm.iter().enumerate() {
            if lower.starts_with(prefix.as_str()) {
                counts[i] += 1;
            }
        }
    };
    // Итоговое состояние путей, затронутых журналом операций вотчера: базовые
    // записи для них не считаем, затем добавляем финальные upsert'ы.
    let mut finals: std::collections::HashMap<String, Option<DocMeta>> =
        std::collections::HashMap::new();
    if let Ok(file) = File::open(dir.join(DOCS_META_OPS)) {
        let mut reader = BufReader::new(file);
        let mut magic = [0u8; 8];
        if reader.read_exact(&mut magic).is_ok() && magic == META_OPS_MAGIC {
            loop {
                let mut len_bytes = [0u8; 8];
                if reader.read_exact(&mut len_bytes).is_err() {
                    break;
                }
                let len = u64::from_le_bytes(len_bytes);
                if len == 0 || len > 1 << 30 {
                    break;
                }
                let mut buf = vec![0u8; len as usize];
                if reader.read_exact(&mut buf).is_err() {
                    break;
                }
                match bincode::deserialize::<MetaOp>(&buf) {
                    Ok(MetaOp::Upsert(list)) => {
                        for meta in list {
                            finals.insert(meta.path.clone(), Some(meta));
                        }
                    }
                    Ok(MetaOp::Delete(paths)) => {
                        for path in paths {
                            finals.insert(path, None);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    if let Some(base) = open_docs_meta_base(dir) {
        read_docs_meta_base(base, &mut |meta| {
            if !finals.contains_key(&meta.path) {
                count_one(&meta.path, &mut counts);
            }
        });
    }
    if let Ok(file) = File::open(dir.join(DOCS_META_LOG)) {
        let mut reader = BufReader::new(file);
        loop {
            let mut len_bytes = [0u8; 8];
            if reader.read_exact(&mut len_bytes).is_err() {
                break;
            }
            let len = u64::from_le_bytes(len_bytes);
            if len == 0 || len > 1 << 30 {
                break;
            }
            let mut buf = vec![0u8; len as usize];
            if reader.read_exact(&mut buf).is_err() {
                break;
            }
            match bincode::deserialize::<Vec<DocMeta>>(&buf) {
                Ok(list) => {
                    for meta in list {
                        if !finals.contains_key(&meta.path) {
                            count_one(&meta.path, &mut counts);
                        }
                    }
                }
                Err(_) => break,
            }
        }
    }
    for meta in finals.into_values().flatten() {
        count_one(&meta.path, &mut counts);
    }
    counts
}
