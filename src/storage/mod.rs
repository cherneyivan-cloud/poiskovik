//! Персистентное хранилище индекса.
//!
//! Формат v2:
//! - `index.json` — документы (пишется потоково, без промежуточного `Vec<u8>` и без
//!   клонирования всех документов; атомарно: temp + rename);
//! - `meta.json` — лёгкая статистика для `status` (чтобы не парсить весь индекс).
//!
//! `schema` версионирует формат: несовместимая версия даёт явную ошибку, а не тихий
//! «пустой индекс». Различаются три состояния: нет файла / загружено / повреждено.

use std::fs;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use bincode::Options;

use crate::core::Document;

const INDEX_BIN: &str = "index.bin";
const INDEX_JSON: &str = "index.json";
const META_FILE: &str = "meta.json";
const ROOTS_FILE: &str = "roots.json";
const SETTINGS_FILE: &str = "settings.json";
const POSTINGS_FILE: &str = "postings.bin";
/// Список файлов незавершённого скана: при следующем запуске не нужно обходить дерево.
const SCAN_LIST_FILE: &str = "scan_candidates.txt";
const SCAN_LIST_META: &str = "scan_candidates.json";
/// Журнал документов незавершённого скана (дописывается по ходу разбора).
const JOURNAL_FILE: &str = "scan_journal.bin";
/// Замок записи индекса (межпроцессная блокировка).
const LOCK_FILE: &str = "index.lock";
/// Версия схемы хранения. Меняется при несовместимом изменении формата.
pub const SCHEMA_VERSION: u32 = 3;

/// Метаданные сохранённого индекса.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStats {
    pub version: String,
    pub saved_at_ms: i64,
    pub documents: usize,
    /// Размер файла индекса в байтах.
    pub bytes: u64,
    /// Есть ли на диске сам файл индекса (а не только метаданные).
    #[serde(default)]
    pub index_present: bool,
    /// Схема индекса из `meta.json` (0 — метаданных нет/схема неизвестна).
    #[serde(default)]
    pub schema: u32,
}

/// Результат попытки загрузки индекса.
#[derive(Debug)]
pub enum LoadOutcome {
    /// Файла индекса нет.
    Missing,
    /// Индекс загружен.
    Loaded(Vec<Document>),
    /// Файл есть, но нечитаем/несовместим (текст ошибки для пользователя).
    Corrupt(String),
}

/// Сериализуемое представление индекса по ссылке (без клонирования документов).
#[derive(Serialize)]
struct IndexBinRef<'a> {
    schema: u32,
    version: &'a str,
    saved_at_ms: i64,
    documents: &'a [Document],
}

/// Старый JSON-формат индекса (legacy, только чтение).
#[derive(Serialize, Deserialize)]
struct IndexFile {
    #[serde(default)]
    schema: u32,
    version: String,
    saved_at_ms: i64,
    documents: Vec<Document>,
}

#[derive(Deserialize)]
struct IndexBin {
    schema: u32,
    #[expect(dead_code, reason = "метаданные продублированы в meta.json")]
    version: String,
    #[expect(dead_code, reason = "метаданные продублированы в meta.json")]
    saved_at_ms: i64,
    documents: Vec<Document>,
}

#[derive(Serialize, Deserialize)]
struct MetaFile {
    schema: u32,
    version: String,
    saved_at_ms: i64,
    documents: usize,
    bytes: u64,
}

/// Каталог индекса по умолчанию для текущего пользователя.
fn local_app_base() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn default_index_dir() -> PathBuf {
    local_app_base().join("poiskovik").join("index")
}

/// Каталог индекса с учётом переменной окружения `GDESKTOP_INDEX_DIR`.
/// При первом запуске новой версии старый каталог `%LOCALAPPDATA%\gdesktop`
/// переносится в `%LOCALAPPDATA%\poiskovik`, чтобы существующий индекс не терялся.
pub fn index_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("GDESKTOP_INDEX_DIR") {
        return PathBuf::from(dir);
    }
    let base = local_app_base();
    let new_base = base.join("poiskovik");
    let new_index = new_base.join("index");
    let old_index = base.join("gdesktop").join("index");
    // Установщик 0.2.20 уже мог создать папку `poiskovik` (без index),
    // поэтому проверяем именно наличие индекса, а не базовой папки.
    if old_index.exists() && !new_index.exists() {
        let _ = std::fs::create_dir_all(&new_base);
        let _ = std::fs::rename(&old_index, &new_index);
    }
    default_index_dir()
}

/// Максимальный размер, который декодер готов принять (защита от мусорных
/// length-prefix в повреждённом файле).
const MAX_BIN_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Опции bincode, единые для записи и чтения.
fn encode_bin<W: std::io::Write>(writer: W, payload: &IndexBinRef<'_>) -> io::Result<()> {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_BIN_BYTES)
        .serialize_into(writer, payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn decode_bin<R: std::io::Read>(reader: R) -> Result<IndexBin, Box<bincode::ErrorKind>> {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_BIN_BYTES)
        .deserialize_from(reader)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Уникальное имя временного файла: два процесса (например, `watch` и ручной `index`)
/// или два потока не должны писать в один и тот же `*.tmp` — иначе возможна гонка.
fn tmp_path(dir: &Path, name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{name}.{}.{seq}.tmp", std::process::id()))
}

/// Сохраняет документы в каталог индекса (бинарно и атомарно).
pub fn save(dir: &Path, documents: &[Document]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let saved_at_ms = now_ms();
    let payload = IndexBinRef {
        schema: SCHEMA_VERSION,
        version: crate::ENGINE_VERSION,
        saved_at_ms,
        documents,
    };

    let target = dir.join(INDEX_BIN);
    let tmp = tmp_path(dir, INDEX_BIN);
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        encode_bin(&mut writer, &payload)?;
        writer.flush()?;
        // fsync: гарантируем данные на диске до атомарного rename.
        writer.get_ref().sync_all()?;
    }
    fs::rename(&tmp, &target)?;
    // Убираем устаревший JSON-индекс, если остался от прежних версий.
    let _ = fs::remove_file(dir.join(INDEX_JSON));

    let bytes = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
    let meta = MetaFile {
        schema: SCHEMA_VERSION,
        version: crate::ENGINE_VERSION.to_string(),
        saved_at_ms,
        documents: documents.len(),
        bytes,
    };
    let meta_tmp = tmp_path(dir, META_FILE);
    {
        let file = File::create(&meta_tmp)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, &meta)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        writer.flush()?;
    }
    fs::rename(&meta_tmp, dir.join(META_FILE))?;

    // Снимок инвертированного индекса устарел: `index` запишет новый, остальные
    // команды пересоберут из документов.
    invalidate_index(dir);

    // P2-5: обновляем дисковый Tantivy-индекс (если включён). Манифест позволяет
    // переиндексировать только изменённые файлы.
    if crate::search::tantivy_engine::enabled()
        && let Err(e) = crate::search::tantivy_engine::update(dir, documents, false)
    {
        eprintln!("tantivy: не удалось обновить индекс: {e}");
    }
    // Всё, что было в журнале, теперь в index.bin и Tantivy.
    clear_journal(dir);
    Ok(())
}

/// Полная переиндексация Tantivy (для `index --full`): удаляет дисковый индекс.
pub fn reset_tantivy(dir: &Path) {
    let _ = fs::remove_dir_all(dir.join("tantivy"));
    let _ = fs::remove_file(dir.join("tantivy_manifest.bin"));
    let _ = fs::remove_file(dir.join("tantivy_manifest.json"));
    let _ = fs::remove_file(dir.join("tantivy_hashes.bin"));
}

/// Открывает движок поиска: Tantivy (если есть), иначе прежний in-memory.
///
/// При первом запуске после обновления Tantivy-каталога ещё нет: он строится из уже
/// сохранённого `index.bin` (без повторного чтения файлов с диска/сети), после чего
/// поиск идёт по дисковому индексу. Если миграция не удалась — работаем на старом
/// движке, ничего не теряя.
pub fn load_engine(dir: &Path) -> Option<crate::search::Engine> {
    if crate::search::tantivy_engine::enabled() {
        if let Some(t) = crate::search::tantivy_engine::TantivyEngine::open(dir) {
            return Some(crate::search::Engine::Tantivy(t));
        }
        if let LoadOutcome::Loaded(docs) = load_outcome(dir)
            && crate::search::tantivy_engine::update(dir, &docs, true).is_ok()
            && let Some(t) = crate::search::tantivy_engine::TantivyEngine::open(dir)
        {
            return Some(crate::search::Engine::Tantivy(t));
        }
    }
    if let Some(index) = load_index(dir) {
        return Some(crate::search::Engine::Legacy(index));
    }
    match load_outcome(dir) {
        LoadOutcome::Loaded(docs) => Some(crate::search::Engine::Legacy(
            crate::search::Index::build(docs),
        )),
        _ => None,
    }
}

/// Заголовок снимка постингов: версия формата снимка, схема индекса и поколение
/// (`saved_at_ms` из meta.json).
#[derive(Serialize, Deserialize)]
struct SnapshotHeader {
    schema: u32,
    generation: i64,
    /// Версия сериализации постингов (поля `Posting`/`Index`). Инкрементировать при
    /// изменении структуры снимка: старые снимки (другой `format`) отклоняются и индекс
    /// пересобирается из документов — иначе bincode прочитал бы их «мимо» и выдал мусор
    /// (P0-2, docs/architecture-review-3.md).
    format: u32,
}

/// Текущая версия формата снимка постингов.
pub const SNAPSHOT_FORMAT: u32 = 2;

/// Сохраняет готовый инвертированный индекс (postings) рядом с документами.
///
/// В снимок пишутся только постинги и хеши: документы уже лежат в `index.bin`, второй
/// копии нет. Снимок помечается поколением из `meta.json`; `load_index` принимает его
/// только при точном совпадении.
pub fn save_index(dir: &Path, index: &crate::search::Index) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let Some(meta) = load_meta(dir) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "нет meta.json: сначала сохраните индекс",
        ));
    };
    let header = SnapshotHeader {
        schema: SCHEMA_VERSION,
        generation: meta.saved_at_ms,
        format: SNAPSHOT_FORMAT,
    };
    let tmp = tmp_path(dir, POSTINGS_FILE);
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .serialize_into(&mut writer, &header)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        index.write_postings(&mut writer)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(POSTINGS_FILE))?;
    Ok(())
}

/// Загружает сохранённый инвертированный индекс через mmap (None — если нет/повреждён
/// или он относится к другому поколению документов).
pub fn load_index(dir: &Path) -> Option<crate::search::Index> {
    let meta = load_meta(dir)?;
    if meta.schema != SCHEMA_VERSION {
        return None;
    }
    let file = File::open(dir.join(POSTINGS_FILE)).ok()?;
    // SAFETY: файл открыт только на чтение; при изменении/усечении декодирование
    // вернёт ошибку и мы откатимся к пересборке из документов.
    let mmap = unsafe { memmap2::Mmap::map(&file).ok()? };
    let mut cursor = std::io::Cursor::new(&mmap[..]);
    let header: SnapshotHeader = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_BIN_BYTES)
        .deserialize_from(&mut cursor)
        .ok()?;
    if header.schema != SCHEMA_VERSION
        || header.format != SNAPSHOT_FORMAT
        || header.generation == 0
        || header.generation != meta.saved_at_ms
    {
        return None;
    }
    let docs = match load_outcome(dir) {
        LoadOutcome::Loaded(docs) => docs,
        _ => return None,
    };
    if docs.len() != meta.documents {
        return None;
    }
    crate::search::Index::read_postings(docs, &mut cursor, MAX_BIN_BYTES)
}

/// Читает `meta.json` (если есть и валиден).
fn load_meta(dir: &Path) -> Option<MetaFile> {
    let bytes = fs::read(dir.join(META_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Поколение индекса из `meta.json` (для проверки свежести снимка/сервера).
pub fn generation(dir: &Path) -> Option<i64> {
    load_meta(dir).map(|m| m.saved_at_ms)
}

/// Удаляет снимок индекса (вызывается при изменении документов).
pub fn invalidate_index(dir: &Path) {
    let _ = fs::remove_file(dir.join(POSTINGS_FILE));
}

/// Пользовательские настройки (папки для индексирования).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    /// Каталоги, которые индексируются (`poiskovik-cli index` без аргументов, GUI).
    #[serde(default)]
    pub roots: Vec<String>,
    /// Обновлять индекс автоматически при простое машины (GUI). По умолчанию — да.
    #[serde(default = "default_true")]
    pub auto_index: bool,
    /// Тёмная тема интерфейса (GUI).
    #[serde(default)]
    pub dark_theme: bool,
    /// Расширенный синтаксис запроса: `И/ИЛИ/НЕ`, кавычки, операторы (GUI/веб).
    #[serde(default = "default_true")]
    pub advanced_query: bool,
    /// Не давать системе уходить в спящий режим, пока идёт индексация (GUI).
    #[serde(default = "default_true")]
    pub prevent_sleep: bool,
    /// Запускать приложение при входе в Windows (GUI/CLI autostart).
    #[serde(default = "default_true")]
    pub autostart: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            auto_index: true,
            dark_theme: false,
            advanced_query: true,
            prevent_sleep: true,
            autostart: true,
        }
    }
}

/// Время изменения `settings.json` (`None` — файла нет). Для кэша настроек в веб-сервере.
pub fn settings_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|m| m.modified().ok())
}

/// Читает настройки; при отсутствии/повреждении — пустые.
pub fn load_settings(dir: &Path) -> Settings {
    let Ok(bytes) = fs::read(dir.join(SETTINGS_FILE)) else {
        return Settings::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Сохраняет настройки атомарно.
pub fn save_settings(dir: &Path, settings: &Settings) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, SETTINGS_FILE);
    let payload = serde_json::to_vec_pretty(settings)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, payload)?;
    fs::rename(&tmp, dir.join(SETTINGS_FILE))?;
    Ok(())
}

/// Каталоги для индексации: настройки → legacy `roots.json`.
pub fn indexing_roots(dir: &Path) -> Vec<String> {
    let settings = load_settings(dir);
    if !settings.roots.is_empty() {
        return dedupe_roots(&settings.roots);
    }
    dedupe_roots(&load_roots(dir))
}

/// Корни локальных дисков (фиксированных и съёмных) без сетевых и CD-приводов.
#[cfg(windows)]
fn local_drive_roots() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDriveStringsW};
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

    let mut buf: Vec<u16> = vec![0; 256];
    let len = loop {
        // SAFETY: buf — валидный буфер; API пишет NUL-разделённые строки.
        let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
        if len == 0 {
            return Vec::new();
        }
        let len = len as usize;
        if len < buf.len() {
            break len;
        }
        buf.resize(len + 1, 0);
    };
    let mut roots = Vec::new();
    for raw in buf[..len].split(|&c| c == 0) {
        if raw.is_empty() {
            continue;
        }
        let name = String::from_utf16_lossy(raw);
        let mut wide: Vec<u16> = raw.to_vec();
        wide.push(0);
        // SAFETY: wide — NUL-терминированная строка вида `C:\`.
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if (kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE) && Path::new(&name).is_dir() {
            roots.push(name);
        }
    }
    roots
}

/// Нормализует корень сканирования: убирает пробелы/кавычки и лишние хвостовые
/// разделители, заменяет `/` на `\` в Windows, а `C:` и `C:\` приводит к `C:\`.
pub fn normalize_root_path(path: &str) -> String {
    let mut s = path.trim().trim_matches('"').trim().to_string();
    if s.is_empty() || s.contains("://") {
        return s;
    }
    #[cfg(windows)]
    {
        let replaced = s.replace('/', "\\");
        let unc = replaced.starts_with("\\\\");
        let mut collapsed = String::with_capacity(replaced.len());
        let mut prev_sep = false;
        for (idx, ch) in replaced.chars().enumerate() {
            if ch == '\\' {
                if prev_sep && !(unc && idx < 2) {
                    continue;
                }
                prev_sep = true;
            } else {
                prev_sep = false;
            }
            collapsed.push(ch);
        }
        s = collapsed;
        while s.len() > 1 && s.ends_with('\\') && !(s.len() == 3 && s.as_bytes()[1] == b':') {
            s.pop();
        }
        let b = s.as_bytes();
        if s.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            s.push('\\');
        }
    }
    #[cfg(not(windows))]
    {
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
    }
    s
}

/// Ключ сравнения корней: нормализованный путь в нижнем регистре в Windows.
pub fn root_key(path: &str) -> String {
    let norm = normalize_root_path(path);
    if cfg!(windows) {
        norm.to_lowercase()
    } else {
        norm
    }
}

/// Убирает пустые и точные дубликаты корней (с учётом регистра, `/` и `\`,
/// хвостовых разделителей и `C:`/`C:\`), сохраняя порядок первого вхождения.
/// Вложенные корни не схлопываются: это делает обход (`crawl`).
pub fn dedupe_roots(roots: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(roots.len());
    for root in roots {
        let norm = normalize_root_path(root);
        if norm.is_empty() {
            continue;
        }
        let key = if cfg!(windows) {
            norm.to_lowercase()
        } else {
            norm.clone()
        };
        if seen.insert(key) {
            out.push(norm);
        }
    }
    out
}

/// `parent` совпадает с `child` или является его родительским каталогом.
pub fn root_covers(parent: &str, child: &str) -> bool {
    let p = root_key(parent);
    let c = root_key(child);
    if p.is_empty() || c.is_empty() {
        return false;
    }
    if p == c {
        return true;
    }
    if !c.starts_with(&p) {
        return false;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    if p.ends_with(sep) {
        c.len() > p.len()
    } else {
        c[p.len()..].starts_with(sep)
    }
}

/// Корни по умолчанию для первой настройки: все локальные диски (без сетевых
/// и CD-приводов) и отдельно папка пользователя.
///
/// Системные каталоги Windows (`Windows`, `Program Files`, `ProgramData` и т. п.)
/// пропускаются сканером (`DEFAULT_SKIP_DIRS` + скрытые системные объекты).
/// Папка пользователя вложена в системный диск и при обходе схлопывается
/// (`crawl::dedupe_nested_roots`), чтобы не сканировать дважды, но в списке
/// настроек показывается отдельным пунктом.
pub fn default_index_roots() -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();

    #[cfg(windows)]
    {
        roots.extend(local_drive_roots());
        // Если перечисление дисков недоступно — хотя бы системный диск.
        if roots.is_empty() {
            if let Some(drive) = std::env::var_os("SystemDrive") {
                let mut root = drive
                    .to_string_lossy()
                    .trim_end_matches(['\\', '/'])
                    .to_string();
                root.push('\\');
                if Path::new(&root).is_dir() {
                    roots.push(root);
                }
            } else if Path::new("C:\\").is_dir() {
                roots.push("C:\\".to_string());
            }
        }
    }

    if let Some(home) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
        })
        && home.is_dir()
    {
        roots.push(home.display().to_string());
    }
    dedupe_roots(&roots)
}

/// Документы внешних источников (веб/почта), а не файлового скана.
pub fn is_external_source(path: &str) -> bool {
    path.contains("://")
}

/// Файловый скан заменяет только файловые документы: импортированные веб-страницы,
/// почта и закладки сохраняются. Идентификаторы перенумеровываются по порядку.
pub fn merge_scanned(scanned: Vec<Document>, previous: Vec<Document>) -> Vec<Document> {
    let mut merged: Vec<Document> = previous
        .into_iter()
        .filter(|doc| is_external_source(&doc.path))
        .collect();
    merged.extend(scanned);
    for (id, doc) in merged.iter_mut().enumerate() {
        doc.id = id as u64;
    }
    merged
}

/// Промежуточное сохранение незавершённого скана: старые документы не удаляются,
/// найденные в этом проходе заменяют прежние по пути. Удалённые файлы уберёт только
/// полный проход (`merge_scanned`), иначе пауза «съедала» бы весь индекс.
pub fn merge_partial(scanned: Vec<Document>, previous: Vec<Document>) -> Vec<Document> {
    let mut merged = previous;
    let mut positions: std::collections::HashMap<String, usize> = merged
        .iter()
        .enumerate()
        .map(|(i, doc)| (doc.path.clone(), i))
        .collect();
    for doc in scanned {
        match positions.get(&doc.path) {
            Some(&i) => merged[i] = doc,
            None => {
                positions.insert(doc.path.clone(), merged.len());
                merged.push(doc);
            }
        }
    }
    for (id, doc) in merged.iter_mut().enumerate() {
        doc.id = id as u64;
    }
    merged
}

/// Метаданные списка файлов незавершённого скана.
#[derive(Serialize, Deserialize)]
struct ScanListMeta {
    roots: Vec<String>,
    saved_at_ms: i64,
    files: u64,
}

/// Сравнивает корни без учёта регистра и хвостовых разделителей.
fn same_roots(a: &[String], b: &[String]) -> bool {
    fn norm(s: &str) -> String {
        s.trim()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
            .replace('/', "\\")
    }
    a.len() == b.len() && a.iter().map(|s| norm(s)).eq(b.iter().map(|s| norm(s)))
}

/// Запоминает найденные файлы, чтобы прерванный обход не повторялся с нуля.
pub fn save_scan_list(dir: &Path, roots: &[String], files: &[PathBuf]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, SCAN_LIST_FILE);
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        for path in files {
            writer.write_all(path.to_string_lossy().as_bytes())?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
    }
    fs::rename(&tmp, dir.join(SCAN_LIST_FILE))?;
    let meta = ScanListMeta {
        roots: roots.to_vec(),
        saved_at_ms: now_ms(),
        files: files.len() as u64,
    };
    let meta_tmp = tmp_path(dir, SCAN_LIST_META);
    fs::write(
        &meta_tmp,
        serde_json::to_vec(&meta).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
    )?;
    fs::rename(&meta_tmp, dir.join(SCAN_LIST_META))?;
    Ok(())
}

/// Читает список файлов незавершённого скана: только для тех же корней и не старше
/// `max_age_ms`. Устаревший список отбрасывается (дерево могло сильно измениться).
pub fn load_scan_list(dir: &Path, roots: &[String], max_age_ms: i64) -> Option<Vec<PathBuf>> {
    let bytes = fs::read(dir.join(SCAN_LIST_META)).ok()?;
    let meta: ScanListMeta = serde_json::from_slice(&bytes).ok()?;
    if !same_roots(&meta.roots, roots) || now_ms() - meta.saved_at_ms > max_age_ms {
        return None;
    }
    // Построчно: файл списка на миллионах файлов — гигабайты, и читать его
    // целиком в строку (плюс строить Vec) означало бы пик памяти в 2–3× размера.
    let file = fs::File::open(dir.join(SCAN_LIST_FILE)).ok()?;
    let files: Vec<PathBuf> = std::io::BufRead::lines(BufReader::new(file))
        .map_while(|line| line.ok())
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    if files.is_empty() && meta.files > 0 {
        return None;
    }
    Some(files)
}

/// Удаляет список после полностью завершённого скана.
pub fn clear_scan_list(dir: &Path) {
    let _ = fs::remove_file(dir.join(SCAN_LIST_FILE));
    let _ = fs::remove_file(dir.join(SCAN_LIST_META));
}

/// Дописывает документы в журнал незавершённого скана.
///
/// Переписывать весь `index.bin` после каждой порции нельзя: на реальных объёмах
/// он гигабайты, и сохранение занимает больше времени, чем сам разбор.
pub fn append_documents(dir: &Path, documents: &[Document]) -> io::Result<()> {
    if documents.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let payload = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_BIN_BYTES)
        .serialize(documents)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(JOURNAL_FILE))?;
    file.write_all(&(payload.len() as u64).to_le_bytes())?;
    file.write_all(&payload)?;
    file.flush()?;
    Ok(())
}

/// Читает журнал незавершённого скана (обрыв записи в конце не считается ошибкой).
pub fn load_journal(dir: &Path) -> Vec<Document> {
    let Ok(file) = File::open(dir.join(JOURNAL_FILE)) else {
        return Vec::new();
    };
    let mut reader = BufReader::new(file);
    let mut out: Vec<Document> = Vec::new();
    loop {
        let mut len_bytes = [0u8; 8];
        if reader.read_exact(&mut len_bytes).is_err() {
            break;
        }
        let len = u64::from_le_bytes(len_bytes);
        if len == 0 || len > MAX_BIN_BYTES {
            break;
        }
        let mut buf = vec![0u8; len as usize];
        if reader.read_exact(&mut buf).is_err() {
            break;
        }
        match bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .with_limit(MAX_BIN_BYTES)
            .deserialize::<Vec<Document>>(&buf)
        {
            Ok(mut docs) => out.append(&mut docs),
            Err(_) => break,
        }
    }
    out
}

/// Удаляет журнал после полного сохранения индекса.
pub fn clear_journal(dir: &Path) {
    let _ = fs::remove_file(dir.join(JOURNAL_FILE));
}

/// Метаданные документа для потоковой индексации (без содержимого).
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

const DOCS_META_FILE: &str = "docs_meta.bin";
const DOCS_META_LOG: &str = "docs_meta.log";
/// Заголовок версии `docs_meta.bin`; старые файлы без заголовка читаются как
/// legacy-формат (первое u64 — сразу количество записей).
const DOCS_META_MAGIC: [u8; 8] = *b"GDDMETA1";
/// Журнал операций вотчера (upsert/delete в порядке применения). Отдельный от
/// `docs_meta.log` (там исторически только upsert'ы): старые журналы читаются
/// первыми, затем операции применяются по порядку.
const DOCS_META_OPS: &str = "docs_meta.ops";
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
pub fn load_docs_meta(dir: &Path) -> DocInfoMap {
    let mut map: DocInfoMap = std::collections::HashMap::new();
    if let Ok(file) = File::open(dir.join(DOCS_META_FILE)) {
        let mut reader = BufReader::new(file);
        let mut first = [0u8; 8];
        if reader.read_exact(&mut first).is_ok() {
            let count = if first == DOCS_META_MAGIC {
                let mut len_bytes = [0u8; 8];
                if reader.read_exact(&mut len_bytes).is_ok() {
                    u64::from_le_bytes(len_bytes)
                } else {
                    0
                }
            } else {
                u64::from_le_bytes(first)
            };
            map.reserve(count.min(10_000_000) as usize);
            for _ in 0..count {
                match bincode::deserialize_from::<_, DocMeta>(&mut reader) {
                    Ok(meta) => {
                        let info = DocInfo::from_meta(&meta);
                        map.insert(meta.path, info);
                    }
                    Err(_) => break,
                }
            }
        }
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
        writer.write_all(&(map.len() as u64).to_le_bytes())?;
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
            bincode::serialize_into(&mut writer, &record)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(DOCS_META_FILE))?;
    let _ = fs::remove_file(dir.join(DOCS_META_LOG));
    let _ = fs::remove_file(dir.join(DOCS_META_OPS));
    Ok(())
}

/// Считает документы по префиксам путей (корням) потоково по `docs_meta` —
/// без загрузки всего списка путей в память (для счётчиков в настройках).
pub fn count_meta_by_prefix(dir: &Path, prefixes: &[String]) -> Vec<usize> {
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
    if let Ok(file) = File::open(dir.join(DOCS_META_FILE)) {
        let mut reader = BufReader::new(file);
        let mut first = [0u8; 8];
        if reader.read_exact(&mut first).is_ok() {
            let count = if first == DOCS_META_MAGIC {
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
                    Ok(meta) => {
                        if !finals.contains_key(&meta.path) {
                            count_one(&meta.path, &mut counts);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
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

/// Обновляет сводку `meta.json` (документы, время, размер) после коммита.
pub fn update_index_summary(dir: &Path, documents: usize, bytes: u64) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let meta = MetaFile {
        schema: SCHEMA_VERSION,
        version: crate::ENGINE_VERSION.to_string(),
        saved_at_ms: now_ms(),
        documents,
        bytes,
    };
    let meta_tmp = tmp_path(dir, META_FILE);
    {
        let file = File::create(&meta_tmp)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, &meta)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        writer.flush()?;
    }
    fs::rename(&meta_tmp, dir.join(META_FILE))?;
    Ok(())
}

/// Сохраняет список корней последней индексации (legacy; новые коды пишут settings).
pub fn save_roots(dir: &Path, roots: &[String]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, ROOTS_FILE);
    let payload =
        serde_json::to_vec(roots).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, payload)?;
    fs::rename(&tmp, dir.join(ROOTS_FILE))?;
    Ok(())
}

/// Загружает список корней последней индексации (пусто, если нет).
pub fn load_roots(dir: &Path) -> Vec<String> {
    let path = dir.join(ROOTS_FILE);
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Загружает индекс, различая «нет / загружено / повреждено».
/// Основной формат — `index.bin` (bincode); старый `index.json` поддерживается как fallback
/// (в том числе если `index.bin` повреждён или имеет неподдерживаемую схему).
pub fn load_outcome(dir: &Path) -> LoadOutcome {
    let bin = dir.join(INDEX_BIN);
    let mut bin_problem: Option<String> = None;
    if bin.exists() {
        match File::open(&bin) {
            Ok(file) => match decode_bin(BufReader::new(file)) {
                Ok(parsed) => {
                    // Для bincode схема 0 недопустима: позиционный формат без версии
                    // читать вслепую нельзя.
                    if parsed.schema == SCHEMA_VERSION {
                        // Документы незавершённого скана (журнал) добавляются поверх:
                        // так прерванная индексация не теряется, а index.bin не пишется
                        // целиком после каждой порции.
                        let documents = merge_partial(load_journal(dir), parsed.documents);
                        return LoadOutcome::Loaded(documents);
                    }
                    bin_problem = Some(format!(
                        "версия формата индекса {} не поддерживается (ожидается {}). \
                         Переиндексируйте: poiskovik-cli index <каталоги>",
                        parsed.schema, SCHEMA_VERSION
                    ));
                }
                Err(e) => bin_problem = Some(format!("индекс повреждён: {e}")),
            },
            Err(e) => {
                bin_problem = Some(format!("не удалось открыть индекс: {e}"));
            }
        }
    }

    // Legacy: JSON-индекс прежних версий (fallback, если index.bin нет/повреждён).
    let json = dir.join(INDEX_JSON);
    let file = match File::open(&json) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return match bin_problem {
                Some(msg) => LoadOutcome::Corrupt(msg),
                None => LoadOutcome::Missing,
            };
        }
        Err(e) => {
            return LoadOutcome::Corrupt(format!("не удалось открыть индекс: {e}"));
        }
    };
    match serde_json::from_reader::<_, IndexFile>(BufReader::new(file)) {
        Ok(parsed) => {
            // JSON прежних схем читаем: добавленное поле `email` имеет serde-default.
            if parsed.schema != 0 && parsed.schema != 2 && parsed.schema != SCHEMA_VERSION {
                LoadOutcome::Corrupt(format!(
                    "версия формата индекса {} не поддерживается (ожидается {}). \
                     Переиндексируйте: poiskovik-cli index <каталоги>",
                    parsed.schema, SCHEMA_VERSION
                ))
            } else {
                LoadOutcome::Loaded(merge_partial(load_journal(dir), parsed.documents))
            }
        }
        Err(e) => LoadOutcome::Corrupt(match bin_problem {
            Some(problem) => format!("{problem}; legacy JSON тоже не читается: {e}"),
            None => format!("индекс повреждён: {e}"),
        }),
    }
}

/// Загружает документы; отсутствие файла — `NotFound`, повреждение — `InvalidData`.
pub fn load(dir: &Path) -> io::Result<Vec<Document>> {
    match load_outcome(dir) {
        LoadOutcome::Missing => Err(io::Error::new(io::ErrorKind::NotFound, "индекс не найден")),
        LoadOutcome::Loaded(docs) => Ok(docs),
        LoadOutcome::Corrupt(msg) => Err(io::Error::new(io::ErrorKind::InvalidData, msg)),
    }
}

/// Загрузка для мутирующих команд (`index`, импорт, `watch`): отсутствие индекса —
/// пустой список, а **повреждённый индекс — ошибка** (иначе команда молча затрёт данные;
/// P1-1 из `docs/architecture-review-3.md`).
pub fn load_for_update(dir: &Path) -> io::Result<Vec<Document>> {
    match load_outcome(dir) {
        LoadOutcome::Missing => Ok(Vec::new()),
        LoadOutcome::Loaded(docs) => Ok(docs),
        LoadOutcome::Corrupt(msg) => Err(io::Error::new(io::ErrorKind::InvalidData, msg)),
    }
}

/// Межпроцессная блокировка записи индекса (`<индекс>/index.lock`).
///
/// Берётся на время read-modify-write (загрузка → правка → сохранение), чтобы
/// `watch`/`index`/GUI не затирали друг друга (P1-3 из `docs/architecture-review-3.md`).
/// Это ОС-блокировка файла: снимается автоматически при завершении процесса (в том
/// числе аварийном), поэтому «зависших» блокировок после падения нет.
pub struct IndexLock {
    _file: File,
}

impl IndexLock {
    /// Берёт блокировку, не дожидаясь, если индекс уже занят, возвращает `Ok(None)`.
    pub fn try_acquire(dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = self._file.unlock();
    }
}

/// Статистика индекса из лёгкого `meta.json` (без парсинга всего индекса).
///
/// Если `meta.json` отсутствует/повреждён, но файл индекса есть — возвращаем
/// синтетическую статистику (`schema = 0`, `documents = 0`), чтобы `status` мог
/// предупредить, а не говорить «индекса нет».
pub fn stats(dir: &Path) -> io::Result<Option<IndexStats>> {
    let bin = dir.join(INDEX_BIN);
    let json = dir.join(INDEX_JSON);
    let meta_path = dir.join(META_FILE);
    // Потоковый Tantivy-проход пишет docs_meta/tantivy без legacy index.bin — это
    // тоже существующий индекс.
    let index_present = bin.exists()
        || json.exists()
        || dir.join(DOCS_META_FILE).exists()
        || dir.join(DOCS_META_OPS).exists()
        || dir.join("tantivy").join("meta.json").exists();
    let meta = match File::open(&meta_path) {
        Ok(file) => serde_json::from_reader::<_, MetaFile>(BufReader::new(file)).ok(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(meta) = meta {
        return Ok(Some(IndexStats {
            version: meta.version,
            saved_at_ms: meta.saved_at_ms,
            documents: meta.documents,
            bytes: meta.bytes,
            index_present,
            schema: meta.schema,
        }));
    }
    if index_present {
        let bytes = fs::metadata(&bin).map(|m| m.len()).unwrap_or(0);
        return Ok(Some(IndexStats {
            version: "неизвестно".into(),
            saved_at_ms: 0,
            documents: 0,
            bytes,
            index_present: true,
            schema: 0,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Category;

    fn sample() -> Vec<Document> {
        vec![Document {
            id: 0,
            path: "C:\\a\\b.txt".into(),
            file_name: "b.txt".into(),
            category: Category::Text,
            size: 5,
            mtime_ms: 123,
            title: None,
            content: "hello".into(),
            email: None,
        }]
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("poiskovik_store_{tag}_{}", std::process::id()))
    }

    #[test]
    fn bincode_schema_zero_is_rejected_but_json_fallback_works() {
        let dir = temp_dir("schema_zero");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // index.bin со схемой 0 (без версии) — не читаем.
        {
            let file = File::create(dir.join(INDEX_BIN)).unwrap();
            let mut writer = BufWriter::new(file);
            let payload = IndexBinRef {
                schema: 0,
                version: "0",
                saved_at_ms: 0,
                documents: &sample(),
            };
            encode_bin(&mut writer, &payload).unwrap();
            writer.flush().unwrap();
        }
        assert!(matches!(load_outcome(&dir), LoadOutcome::Corrupt(_)));

        // Legacy JSON остаётся запасным вариантом.
        let legacy = IndexFile {
            schema: 2,
            version: "0.0.1".into(),
            saved_at_ms: 1,
            documents: sample(),
        };
        fs::write(dir.join(INDEX_JSON), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(matches!(load_outcome(&dir), LoadOutcome::Loaded(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_reports_missing_or_stale_meta() {
        let dir = temp_dir("stats_meta");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Нет ни индекса, ни meta.
        assert!(stats(&dir).unwrap().is_none());

        // Индекс есть, meta нет — синтетическая статистика с предупреждением (schema 0).
        fs::write(dir.join(INDEX_BIN), b"binary").unwrap();
        let s = stats(&dir).unwrap().unwrap();
        assert!(s.index_present);
        assert_eq!(s.schema, 0);
        assert_eq!(s.documents, 0);

        // Нормальное сохранение — схема текущая.
        save(&dir, &sample()).unwrap();
        let s = stats(&dir).unwrap().unwrap();
        assert_eq!(s.schema, SCHEMA_VERSION);
        assert_eq!(s.documents, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_settings_default_auto_index_on() {
        let dir = temp_dir("settings_legacy");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Старый файл без поля auto_index: автообновление по умолчанию включено.
        fs::write(dir.join(SETTINGS_FILE), br#"{"roots":["C:\\a"]}"#).unwrap();
        let settings = load_settings(&dir);
        assert_eq!(settings.roots, vec!["C:\\a".to_string()]);
        assert!(settings.auto_index);
        assert!(settings.prevent_sleep);
        assert!(settings.autostart, "автозапуск по умолчанию включён");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roots_normalize_dedupe_and_cover_paths() {
        #[cfg(windows)]
        {
            assert_eq!(normalize_root_path(" c:/WORK/ "), "c:\\WORK");
            assert_eq!(normalize_root_path("C:"), "C:\\");
            assert_eq!(normalize_root_path("C:\\"), "C:\\");
            assert_eq!(
                normalize_root_path("\\\\server\\share\\"),
                "\\\\server\\share"
            );
            let roots = vec![
                "C:\\".to_string(),
                "c:/".to_string(),
                "C:\\Users\\me".to_string(),
                "C:\\Work\\".to_string(),
                "c:\\work".to_string(),
            ];
            let deduped = dedupe_roots(&roots);
            assert_eq!(deduped, vec!["C:\\", "C:\\Users\\me", "C:\\Work"]);
            assert!(root_covers("C:\\", "C:\\Users\\me"));
            assert!(root_covers("C:\\Work", "c:/work/sub"));
            assert!(root_covers("C:\\Work", "C:\\Work"), "точное совпадение");
            assert!(!root_covers("C:\\Work", "C:\\Workshop"));
            assert!(!root_covers("C:\\Work", "D:\\Work"));
        }
        #[cfg(not(windows))]
        {
            assert_eq!(normalize_root_path("/data/docs/"), "/data/docs");
            assert_eq!(normalize_root_path("/"), "/");
            let deduped = dedupe_roots(&["/data/docs".into(), "/data/docs/".into()]);
            assert_eq!(deduped, vec!["/data/docs"]);
            assert!(root_covers("/data", "/data/docs"));
            assert!(root_covers("/", "/data"));
            assert!(!root_covers("/data", "/database"));
        }
    }

    #[test]
    fn default_roots_point_to_existing_directories() {
        let roots = default_index_roots();
        assert!(!roots.is_empty(), "должны быть корни по умолчанию");
        let mut unique = roots.clone();
        unique.sort();
        let count = unique.len();
        unique.dedup();
        assert_eq!(
            unique.len(),
            count,
            "корни по умолчанию не должны повторяться"
        );
        for root in &roots {
            assert!(
                Path::new(root).is_dir(),
                "корень по умолчанию должен существовать: {root}"
            );
        }
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        if let Some(home) = home {
            let home = home.display().to_string();
            assert!(
                roots.iter().any(|r| r.eq_ignore_ascii_case(&home)),
                "папка пользователя {home} должна быть в корнях отдельно"
            );
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
            const DRIVE_REMOVABLE: u32 = 2;
            const DRIVE_FIXED: u32 = 3;
            let drives = local_drive_roots();
            assert!(
                !drives.is_empty(),
                "должен найтись хотя бы один локальный диск"
            );
            for drive in &drives {
                assert!(
                    roots.iter().any(|r| r.eq_ignore_ascii_case(drive)),
                    "локальный диск {drive} должен предлагаться по умолчанию"
                );
            }
            for root in &roots {
                if root.len() == 3 && root.ends_with(":\\") {
                    let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
                    // SAFETY: wide — валидная NUL-терминированная строка.
                    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
                    assert!(
                        kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE,
                        "сетевые/CD-приводы не должны попадать в корни: {root} (тип {kind})"
                    );
                }
            }
        }
    }

    fn doc(path: &str, content: &str) -> Document {
        Document {
            id: 0,
            path: path.into(),
            file_name: path.rsplit(['\\', '/']).next().unwrap_or(path).into(),
            category: Category::Text,
            size: content.len() as u64,
            mtime_ms: 1,
            title: None,
            content: content.into(),
            email: None,
        }
    }

    #[test]
    fn partial_scan_does_not_drop_unscanned_documents() {
        let previous = vec![
            doc("C:\\a.txt", "старый"),
            doc("C:\\b.txt", "не сканировался"),
        ];
        // Прерванный проход успел разобрать только `a.txt` (изменён).
        let scanned = vec![doc("C:\\a.txt", "новый")];
        let merged = merge_partial(scanned, previous);
        assert_eq!(merged.len(), 2, "документ вне прохода должен остаться");
        let a = merged.iter().find(|d| d.path == "C:\\a.txt").expect("a");
        assert_eq!(a.content, "новый");
        assert_eq!(a.id, 0);
        let b = merged.iter().find(|d| d.path == "C:\\b.txt").expect("b");
        assert_eq!(b.id, 1, "идентификаторы перенумерованы");
    }

    #[test]
    fn full_scan_drops_deleted_documents() {
        let previous = vec![doc("C:\\a.txt", "1"), doc("C:\\gone.txt", "2")];
        let scanned = vec![doc("C:\\a.txt", "1")];
        let merged = merge_scanned(scanned, previous);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].path, "C:\\a.txt");
    }

    #[test]
    fn scan_list_roundtrip_and_root_mismatch() {
        let dir = temp_dir("scan_list");
        let _ = fs::remove_dir_all(&dir);
        let roots = vec!["N:\\Данные".to_string()];
        let files = vec![
            PathBuf::from("N:\\Данные\\a.dwg"),
            PathBuf::from("N:\\Данные\\b.pdf"),
        ];
        save_scan_list(&dir, &roots, &files).unwrap();
        let loaded = load_scan_list(&dir, &["n:\\Данные\\".to_string()], 60_000).expect("список");
        assert_eq!(loaded, files);
        assert!(
            load_scan_list(&dir, &["N:\\Другое".to_string()], 60_000).is_none(),
            "другие корни — список не подходит"
        );
        assert!(
            load_scan_list(&dir, &roots, -1).is_none(),
            "устаревший список отбрасывается"
        );
        clear_scan_list(&dir);
        assert!(load_scan_list(&dir, &roots, 60_000).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn journal_is_applied_over_index_and_cleared_by_save() {
        let dir = temp_dir("journal");
        let _ = fs::remove_dir_all(&dir);
        save(&dir, &[doc("C:\\a.txt", "старый"), doc("C:\\b.txt", "b")]).unwrap();
        // Незавершённый проход: новинка и изменённый файл.
        append_documents(
            &dir,
            &[doc("C:\\c.txt", "новый"), doc("C:\\a.txt", "обновлён")],
        )
        .unwrap();
        match load_outcome(&dir) {
            LoadOutcome::Loaded(docs) => {
                assert_eq!(docs.len(), 3, "журнал добавляет новые документы");
                let a = docs.iter().find(|d| d.path == "C:\\a.txt").expect("a");
                assert_eq!(a.content, "обновлён");
            }
            other => panic!("индекс должен читаться: {other:?}"),
        }
        // Полное сохранение поглощает журнал.
        save(&dir, &[doc("C:\\a.txt", "обновлён")]).unwrap();
        assert!(load_journal(&dir).is_empty(), "журнал очищен после save");
        let loaded = match load_outcome(&dir) {
            LoadOutcome::Loaded(docs) => docs,
            other => panic!("индекс должен читаться: {other:?}"),
        };
        assert_eq!(loaded.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_journal_tail_is_ignored() {
        let dir = temp_dir("journal_trunc");
        let _ = fs::remove_dir_all(&dir);
        save(&dir, &[doc("C:\\a.txt", "a")]).unwrap();
        append_documents(&dir, &[doc("C:\\b.txt", "b")]).unwrap();
        // Обрыв записи: дописываем половину следующей порции.
        let path = dir.join("scan_journal.bin");
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(&[9, 0, 0, 0, 0, 0, 0, 0, 1, 2]);
        fs::write(&path, bytes).unwrap();
        let docs = match load_outcome(&dir) {
            LoadOutcome::Loaded(docs) => docs,
            other => panic!("индекс должен читаться: {other:?}"),
        };
        assert_eq!(docs.len(), 2, "целые записи читаются, обрыв игнорируется");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn docs_meta_roundtrip_with_log() {
        use super::{DocInfo, DocMeta, append_docs_meta, load_docs_meta, save_docs_meta};
        let dir = temp_dir("docs_meta");
        let _ = fs::remove_dir_all(&dir);
        let meta = |path: &str, mtime: i64, size: u64| DocMeta {
            path: path.into(),
            file_name: "f.txt".into(),
            title: String::new(),
            category: "file".into(),
            size,
            mtime_ms: mtime,
            hash: 7,
        };
        let info = |mtime: i64, size: u64| DocInfo {
            file_name: "f.txt".into(),
            title: String::new(),
            category: "file".into(),
            size,
            mtime_ms: mtime,
            hash: 7,
        };
        let mut map = std::collections::HashMap::new();
        map.insert("C:\\a".to_string(), info(1, 10));
        map.insert("C:\\b".to_string(), info(2, 20));
        save_docs_meta(&dir, &map).unwrap();
        // Журнал: изменённый `a` и новый `c`.
        append_docs_meta(&dir, &[meta("C:\\a", 5, 50), meta("C:\\c", 3, 30)]).unwrap();
        let loaded = load_docs_meta(&dir);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded["C:\\a"].mtime_ms, 5);
        assert_eq!(loaded["C:\\b"].size, 20);
        assert_eq!(loaded["C:\\c"].size, 30);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_docs_meta_without_magic_is_readable() {
        use super::{DocMeta, load_docs_meta};
        let dir = temp_dir("docs_meta_legacy");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        {
            let file = fs::File::create(dir.join("docs_meta.bin")).unwrap();
            let mut writer = std::io::BufWriter::new(file);
            use std::io::Write as _;
            writer.write_all(&1u64.to_le_bytes()).unwrap();
            let old = DocMeta {
                path: "C:\\legacy\\old.txt".into(),
                file_name: "old.txt".into(),
                title: String::new(),
                category: "file".into(),
                size: 5,
                mtime_ms: 11,
                hash: 7,
            };
            bincode::serialize_into(&mut writer, &old).unwrap();
            writer.flush().unwrap();
        }
        let loaded = load_docs_meta(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded["C:\\legacy\\old.txt"].mtime_ms, 11);
        // После нового сохранения появляется magic, файл читается так же.
        super::save_docs_meta(&dir, &loaded).unwrap();
        let bytes = fs::read(dir.join("docs_meta.bin")).unwrap();
        assert_eq!(&bytes[..8], &super::DOCS_META_MAGIC);
        assert_eq!(load_docs_meta(&dir).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_ops_log_preserves_order_and_prefix_counts() {
        use super::{
            DocInfo, MetaOp, append_docs_meta, append_meta_ops, count_meta_by_prefix,
            load_docs_meta, save_docs_meta,
        };
        let dir = temp_dir("meta_ops");
        let _ = fs::remove_dir_all(&dir);
        let info = |mtime: i64| DocInfo {
            file_name: "f.txt".into(),
            title: String::new(),
            category: "file".into(),
            size: 1,
            mtime_ms: mtime,
            hash: 1,
        };
        let meta = |path: &str, mtime: i64| DocMeta {
            path: path.into(),
            file_name: "f.txt".into(),
            title: String::new(),
            category: "file".into(),
            size: 1,
            mtime_ms: mtime,
            hash: 1,
        };
        let mut map = std::collections::HashMap::new();
        map.insert("N:\\work\\a.txt".to_string(), info(1));
        map.insert("N:\\work\\b.txt".to_string(), info(1));
        save_docs_meta(&dir, &map).unwrap();
        // Старый журнал: upsert c.
        append_docs_meta(&dir, &[meta("N:\\work\\c.txt", 1)]).unwrap();
        // Новый журнал операций: удалить a, обновить b, добавить d.
        append_meta_ops(
            &dir,
            &[
                MetaOp::Delete(vec!["N:\\work\\a.txt".into()]),
                MetaOp::Upsert(vec![meta("N:\\work\\b.txt", 2), meta("N:\\work\\d.txt", 3)]),
            ],
        )
        .unwrap();
        // Удалить и снова добавить c — последняя операция должна победить.
        append_meta_ops(
            &dir,
            &[
                MetaOp::Delete(vec!["N:\\work\\c.txt".into()]),
                MetaOp::Upsert(vec![meta("N:\\work\\c.txt", 4)]),
            ],
        )
        .unwrap();
        let loaded = load_docs_meta(&dir);
        assert!(!loaded.contains_key("N:\\work\\a.txt"));
        assert_eq!(loaded["N:\\work\\b.txt"].mtime_ms, 2);
        assert_eq!(loaded["N:\\work\\c.txt"].mtime_ms, 4);
        assert_eq!(loaded["N:\\work\\d.txt"].mtime_ms, 3);
        assert_eq!(
            count_meta_by_prefix(&dir, &["N:\\work".to_string()]),
            vec![3],
            "счётчик учитывает операции удаления/добавления"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn containers_roundtrip_with_log() {
        use super::{ContainerInfo, append_containers, load_containers, save_containers};
        let dir = temp_dir("containers");
        let _ = fs::remove_dir_all(&dir);
        let mut map = std::collections::HashMap::new();
        map.insert(
            "C:\\a\\arch.zip".to_string(),
            ContainerInfo {
                mtime_ms: 10,
                size: 100,
            },
        );
        map.insert(
            "C:\\a\\mail.mbox".to_string(),
            ContainerInfo {
                mtime_ms: 20,
                size: 200,
            },
        );
        save_containers(&dir, &map).unwrap();
        append_containers(
            &dir,
            &[(
                "C:\\a\\new.zip".to_string(),
                ContainerInfo {
                    mtime_ms: 30,
                    size: 300,
                },
            )],
        )
        .unwrap();
        let loaded = load_containers(&dir);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded["C:\\a\\arch.zip"].mtime_ms, 10);
        assert_eq!(loaded["C:\\a\\new.zip"].size, 300);
        // Повторное сохранение компилирует базу и удаляет журнал.
        save_containers(&dir, &loaded).unwrap();
        assert!(!dir.join("docs_containers.log").exists());
        assert_eq!(load_containers(&dir), loaded);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_prefix_counts_match_paths() {
        use super::{DocInfo, count_meta_by_prefix, save_docs_meta};
        let dir = temp_dir("meta_prefix");
        let _ = fs::remove_dir_all(&dir);
        let info = || DocInfo {
            file_name: "f.txt".into(),
            title: String::new(),
            category: "file".into(),
            size: 1,
            mtime_ms: 1,
            hash: 0,
        };
        let mut map = std::collections::HashMap::new();
        for path in [
            "N:\\work\\a\\1.txt",
            "N:\\work\\b\\2.txt",
            "N:\\other\\3.txt",
        ] {
            map.insert(path.to_string(), info());
        }
        save_docs_meta(&dir, &map).unwrap();
        let counts = count_meta_by_prefix(
            &dir,
            &[
                "N:\\work".to_string(),
                "N:\\other".to_string(),
                "C:\\none".to_string(),
            ],
        );
        assert_eq!(counts, vec![2, 1, 0]);
        // Регистр и прямые слэши нормализуются.
        assert_eq!(
            count_meta_by_prefix(&dir, &["n:/WORK/".to_string()]),
            vec![2]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_roundtrip_and_roots_precedence() {
        let dir = temp_dir("settings");
        let _ = fs::remove_dir_all(&dir);
        let settings = Settings {
            roots: vec!["C:\\a".into(), "C:\\b".into()],
            auto_index: true,
            dark_theme: false,
            advanced_query: true,
            prevent_sleep: true,
            autostart: true,
        };
        save_settings(&dir, &settings).unwrap();
        assert_eq!(load_settings(&dir), settings);

        // Настройки имеют приоритет над legacy `roots.json`.
        save_roots(&dir, &["C:\\legacy".to_string()]).unwrap();
        assert_eq!(indexing_roots(&dir), settings.roots);

        // Без настроек используется legacy-список.
        let legacy = temp_dir("settings_legacy");
        let _ = fs::remove_dir_all(&legacy);
        save_roots(&legacy, &["C:\\legacy".to_string()]).unwrap();
        assert_eq!(indexing_roots(&legacy), vec!["C:\\legacy".to_string()]);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&legacy);
    }

    #[test]
    fn concurrent_saves_do_not_corrupt_index() {
        let dir = temp_dir("concurrent");
        let _ = fs::remove_dir_all(&dir);
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let docs: Vec<Document> = (0..50)
                        .map(|k| Document {
                            id: k,
                            path: format!("C:\\t\\{i}\\f{k}.txt"),
                            file_name: format!("f{k}.txt"),
                            category: Category::Text,
                            size: 3,
                            mtime_ms: 0,
                            title: None,
                            content: format!("writer {i} doc {k}"),
                            email: None,
                        })
                        .collect();
                    save(&dir, &docs).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        match load_outcome(&dir) {
            LoadOutcome::Loaded(docs) => assert_eq!(docs.len(), 50, "индекс должен быть целым"),
            other => panic!("индекс повреждён после параллельных сохранений: {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = temp_dir("roundtrip");
        let docs = sample();
        save(&dir, &docs).unwrap();
        let loaded = load(&dir).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].path, docs[0].path);
        assert_eq!(loaded[0].content, "hello");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_stats_without_parsing_index() {
        let dir = temp_dir("meta");
        save(&dir, &sample()).unwrap();
        assert!(dir.join(META_FILE).exists());
        let s = stats(&dir).unwrap().unwrap();
        assert_eq!(s.documents, 1);
        assert!(s.bytes > 0);
        assert!(s.index_present);
        // Если index.bin удалить, meta остаётся, но признак index_present сбрасывается.
        fs::remove_file(dir.join(INDEX_BIN)).unwrap();
        let s = stats(&dir).unwrap().unwrap();
        assert!(
            !s.index_present,
            "stats должен замечать отсутствие index.bin"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_index_is_reported() {
        let dir = temp_dir("missing");
        assert!(matches!(load_outcome(&dir), LoadOutcome::Missing));
        assert!(load(&dir).is_err());
        assert!(stats(&dir).unwrap().is_none());
    }

    #[test]
    fn index_lock_is_exclusive() {
        let dir = temp_dir("lock");
        let first = IndexLock::try_acquire(&dir)
            .unwrap()
            .expect("первый замок должен взяться");
        assert!(
            IndexLock::try_acquire(&dir).unwrap().is_none(),
            "второй замок не должен взяться, пока первый жив"
        );
        drop(first);
        assert!(
            IndexLock::try_acquire(&dir).unwrap().is_some(),
            "после освобождения замок снова берётся"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_index_is_detected() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(INDEX_BIN), b"\xFF\xFF\xFF\xFF not bincode").unwrap();
        match load_outcome(&dir) {
            LoadOutcome::Corrupt(msg) => assert!(msg.contains("поврежд")),
            other => panic!("ожидалось Corrupt, получено {other:?}"),
        }
        // load_for_update не паникует; повреждённый индекс — ошибка, а не пустой список.
        assert!(load_for_update(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_json_index_is_read() {
        let dir = temp_dir("legacy");
        fs::create_dir_all(&dir).unwrap();
        let json = r#"{"schema":2,"version":"0.1.0","saved_at_ms":1,"documents":[{"id":0,"path":"C:\\a\\b.txt","file_name":"b.txt","category":"Text","size":5,"mtime_ms":1,"title":null,"content":"hello"}]}"#;
        fs::write(dir.join(INDEX_JSON), json).unwrap();
        match load_outcome(&dir) {
            LoadOutcome::Loaded(docs) => assert_eq!(docs.len(), 1),
            other => panic!("ожидалось Loaded из legacy JSON, получено {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_leaves_no_tmp() {
        let dir = temp_dir("atomic");
        save(&dir, &sample()).unwrap();
        assert!(dir.join(INDEX_BIN).exists());
        assert!(dir.join(META_FILE).exists());
        assert!(!dir.join(format!("{INDEX_BIN}.tmp")).exists());
        assert!(!dir.join(format!("{META_FILE}.tmp")).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn incompatible_schema_is_rejected() {
        use std::io::Write;
        let dir = temp_dir("schema");
        fs::create_dir_all(&dir).unwrap();
        let docs = sample();
        let payload = IndexBinRef {
            schema: 99,
            version: "x",
            saved_at_ms: 0,
            documents: &docs,
        };
        {
            let file = File::create(dir.join(INDEX_BIN)).unwrap();
            let mut writer = BufWriter::new(file);
            encode_bin(&mut writer, &payload).unwrap();
            writer.flush().unwrap();
        }
        match load_outcome(&dir) {
            LoadOutcome::Corrupt(msg) => assert!(msg.contains("не поддерживается"), "{msg}"),
            other => panic!("ожидалось Corrupt, получено {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roots_roundtrip() {
        let dir = temp_dir("roots");
        let roots = vec!["C:\\work".to_string(), "C:\\docs".to_string()];
        save_roots(&dir, &roots).unwrap();
        assert_eq!(load_roots(&dir), roots);
        assert!(load_roots(&temp_dir("no_roots")).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_snapshot_roundtrip_and_invalidation() {
        use crate::core::{Category, Document};
        use crate::search::Index;

        let dir = temp_dir("snapshot");
        let docs = vec![Document {
            id: 0,
            path: "C:\\a\\b.txt".into(),
            file_name: "b.txt".into(),
            category: Category::Text,
            size: 5,
            mtime_ms: 1,
            title: None,
            content: "hello zebra".into(),
            email: None,
        }];
        let index = Index::build(docs.clone());
        save(&dir, &docs).unwrap();
        save_index(&dir, &index).unwrap();
        assert!(dir.join(POSTINGS_FILE).exists());
        let loaded = load_index(&dir).expect("снимок индекса");
        assert_eq!(loaded.len(), 1);

        // Документы не должны дублироваться в снимке: там только постинги.
        let bytes = fs::read(dir.join(POSTINGS_FILE)).unwrap();
        let needle = b"hello zebra";
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "текст документа попал в postings.bin"
        );

        // Подмена поколения в meta.json — снимок должен быть отвергнут.
        let meta_path = dir.join(META_FILE);
        let mut meta: serde_json::Value =
            serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        meta["saved_at_ms"] = serde_json::json!(12345);
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        assert!(load_index(&dir).is_none(), "снимок другого поколения");

        // Изменение документов инвалидирует снимок.
        save(&dir, &docs).unwrap();
        assert!(!dir.join(POSTINGS_FILE).exists());
        assert!(load_index(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
