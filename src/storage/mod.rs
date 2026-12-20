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
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};

use bincode::Options;

use crate::core::Document;

mod settings;
pub use settings::*;

mod meta;
#[cfg(test)]
use meta::DOCS_META_MAGIC;
pub use meta::*;
use meta::{DOCS_META_FILE, DOCS_META_OPS};
mod content;
pub use content::*;

const INDEX_BIN: &str = "index.bin";
const INDEX_JSON: &str = "index.json";
const META_FILE: &str = "meta.json";
const POSTINGS_FILE: &str = "postings.bin";
/// Список файлов незавершённого скана: при следующем запуске не нужно обходить дерево.
const SCAN_LIST_FILE: &str = "scan_candidates.txt";
const SCAN_LIST_META: &str = "scan_candidates.json";
/// Сжатый бинарный список кандидатов с magic/контрольной суммой (V1).
const SCAN_LIST_BIN: &str = "scan_candidates.bin";
const SCAN_LIST_MAGIC: [u8; 8] = *b"GDSCAN02";
/// Состояние курсора незавершённого потокового скана (resume без прохода
/// списка с начала). Удаляется при полном завершении вместе со списком.
const SCAN_PROGRESS_FILE: &str = "poiskovik-scan-progress.json";
pub const SCAN_PROGRESS_VERSION: u32 = 1;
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
#[derive(Debug, Clone)]
pub struct OptimizeReport {
    pub backup_dir: PathBuf,
    pub backed_up: Vec<(String, u64)>,
    pub removed_legacy: Vec<String>,
    pub docs_meta_docs: usize,
    pub migrated_scan_files: usize,
    pub total_before: u64,
    pub total_after: u64,
    pub tantivy_gc: bool,
}

/// Переводит старый текстовый `scan_candidates.txt/json` в сжатый GDSCAN02,
/// сохраняя кэш обхода. При повреждённом/пустом файле возвращает None —
/// старые файлы тогда просто уйдут в бэкап и будет выполнен свежий обход.
fn migrate_legacy_scan_list(dir: &Path) -> Option<usize> {
    let bytes = fs::read(dir.join(SCAN_LIST_META)).ok()?;
    let meta: ScanListMeta = serde_json::from_slice(&bytes).ok()?;
    let file = fs::File::open(dir.join(SCAN_LIST_FILE)).ok()?;
    let files: Vec<PathBuf> = std::io::BufRead::lines(BufReader::new(file))
        .map_while(|line| line.ok())
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    if files.is_empty() && meta.files > 0 {
        return None;
    }
    save_scan_list(dir, &meta.roots, &files).ok()?;
    Some(files.len())
}

/// Считает суммарный размер файлов в каталоге (без рекурсии в `tantivy`).
fn dir_total_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                total += dir_total_bytes(&path);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

/// Отчёт лёгкой компактизации метаданных без пересборки content store.
#[derive(Debug, Clone)]
pub struct CompactMetaReport {
    pub documents: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub backup_dir: PathBuf,
}

/// Компактизирует `docs_meta.log/.ops` и `docs_containers.log` в бинарные
/// GDDMETA2-файлы с бэкапом изменяемых файлов, не трогая content store и
/// сохранённый курсор незавершённого скана. Требует остановленного писателя.
pub fn compact_meta(dir: &Path, backup_dir: &Path) -> Result<CompactMetaReport, String> {
    if backup_dir == dir || backup_dir.starts_with(dir) {
        return Err("каталог бэкапа должен быть вне каталога индекса".to_string());
    }
    if !dir.join("tantivy").join("meta.json").exists() {
        return Err("Tantivy-индекс не найден".to_string());
    }
    let _lock = IndexLock::try_acquire(dir)
        .map_err(|e| format!("не удалось проверить блокировку индекса: {e}"))?
        .ok_or("индекс занят другим процессом (GUI/watch) — остановите его")?;
    if crate::search::tantivy_engine::TantivyEngine::open(dir).is_none() {
        return Err("Tantivy-индекс не открывается — компактизация отменена".to_string());
    }
    fs::create_dir_all(backup_dir).map_err(|e| format!("бэкап-каталог: {e}"))?;
    for name in [
        "docs_meta.bin",
        "docs_meta.log",
        "docs_meta.ops",
        "docs_dups.bin",
        "docs_containers.bin",
        "docs_containers.log",
        "scan_candidates.bin",
        "poiskovik-scan-progress.json",
    ] {
        let src = dir.join(name);
        if src.exists() {
            fs::copy(&src, backup_dir.join(name)).map_err(|e| format!("бэкап {name}: {e}"))?;
        }
    }
    let bytes_before = dir_total_bytes(dir);
    let meta = load_docs_meta(dir);
    let containers = load_containers(dir);
    save_docs_meta(dir, &meta).map_err(|e| format!("docs_meta: {e}"))?;
    save_containers(dir, &containers).map_err(|e| format!("docs_containers: {e}"))?;
    let tantivy_bytes = dir_total_bytes(&dir.join("tantivy"));
    update_index_summary(dir, meta.len(), tantivy_bytes).map_err(|e| format!("meta.json: {e}"))?;
    if crate::search::tantivy_engine::TantivyEngine::open(dir).is_none() {
        return Err("индекс не открылся после компактизации".to_string());
    }
    let bytes_after = dir_total_bytes(dir);
    Ok(CompactMetaReport {
        documents: meta.len(),
        bytes_before,
        bytes_after,
        backup_dir: backup_dir.to_path_buf(),
    })
}

/// Этап V1: с бэкапом убрать легаси-файлы, перепаковать `docs_meta` в
/// сжатый GDDMETA2 и выполнить GC Tantivy. Требует остановленного писателя
/// (проверяет `IndexLock`) и открывающегося Tantivy-индекса.
pub fn optimize_cache(dir: &Path, backup_dir: &Path) -> Result<OptimizeReport, String> {
    if backup_dir == dir || backup_dir.starts_with(dir) {
        return Err("каталог бэкапа должен быть вне каталога индекса".to_string());
    }
    let _lock = IndexLock::try_acquire(dir)
        .map_err(|e| format!("не удалось проверить блокировку индекса: {e}"))?
        .ok_or("индекс занят другим процессом (GUI/watch) — остановите его")?;
    if crate::search::tantivy_engine::TantivyEngine::open(dir).is_none() {
        return Err("Tantivy-индекс не открывается — очистка отменена".to_string());
    }
    let report_before = dir_total_bytes(dir);
    fs::create_dir_all(backup_dir).map_err(|e| format!("бэкап-каталог: {e}"))?;

    // 1) Копируем всё, что будет изменено/удалено, ДО любых изменений.
    const TO_BACKUP: &[&str] = &[
        "docs_meta.bin",
        "docs_meta.log",
        "docs_meta.ops",
        "index.bin",
        "index.json",
        "scan_candidates.txt",
        "scan_candidates.json",
        "scan_journal.bin",
        "tantivy_manifest.bin",
        "tantivy_manifest.json",
        "tantivy_hashes.bin",
    ];
    let mut backed_up = Vec::new();
    for name in TO_BACKUP {
        let src = dir.join(name);
        if !src.exists() {
            continue;
        }
        let dst = backup_dir.join(name);
        let size = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        fs::copy(&src, &dst).map_err(|e| format!("бэкап {name}: {e}"))?;
        backed_up.push(((*name).to_string(), size));
    }

    // 2) Кэш обхода из старого текстового формата — в сжатый GDSCAN02
    // (копии старых файлов уже лежат в бэкапе).
    let migrated_scan_files = migrate_legacy_scan_list(dir).unwrap_or(0);

    // 3) Загружаем актуальные метаданные и сохраняем в сжатом GDDMETA2.
    let docs_meta_docs = compact_docs_meta(dir).map_err(|e| format!("docs_meta: {e}"))?;
    if dir.join(CONTENT_IDX_FILE).exists() {
        let meta = load_docs_meta(dir);
        let mut keep: Vec<u64> = meta
            .values()
            .filter(|i| i.hash != 0)
            .map(|i| i.hash)
            .collect();
        keep.sort_unstable();
        keep.dedup();
        compact_content_store_from_store(dir, &keep).map_err(|e| format!("content store: {e}"))?;
    }

    // 3) Убираем легаси-файлы из активного каталога (копии уже в бэкапе).
    let mut removed_legacy = Vec::new();
    for name in [
        "index.bin",
        "index.json",
        "scan_candidates.txt",
        "scan_candidates.json",
        "scan_journal.bin",
        "tantivy_manifest.bin",
        "tantivy_manifest.json",
        "tantivy_hashes.bin",
        "docs_meta.log",
        "docs_meta.ops",
    ] {
        let path = dir.join(name);
        if path.exists() && fs::remove_file(&path).is_ok() {
            removed_legacy.push(name.to_string());
        }
    }

    // 4) GC осиротевших сегментов Tantivy (без merge/переиндексации).
    crate::search::tantivy_engine::TantivyEngine::garbage_collect(dir)?;

    // Проверяем, что индекс всё ещё открывается после операций.
    if crate::search::tantivy_engine::TantivyEngine::open(dir).is_none() {
        return Err("индекс не открылся после очистки".to_string());
    }
    let total_after = dir_total_bytes(dir);
    Ok(OptimizeReport {
        backup_dir: backup_dir.to_path_buf(),
        backed_up,
        removed_legacy,
        docs_meta_docs,
        migrated_scan_files,
        total_before: report_before,
        total_after,
        tantivy_gc: true,
    })
}

/// Отчёт сборки кандидата схемы v2 (V2).
#[derive(Debug, Clone)]
pub struct V2BuildReport {
    pub documents: usize,
    pub source_documents: u64,
    pub resumed_from: u64,
    pub segments_before: usize,
    pub segments_after: usize,
    pub batches: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

fn ensure_distinct_paths(a: &Path, b: &Path, what: &str) -> Result<(), String> {
    if a == b || a.starts_with(b) || b.starts_with(a) {
        return Err(format!(
            "{what}: каталоги должны быть раздельными ({})",
            a.display()
        ));
    }
    Ok(())
}

/// Этап V2: собирает кандидат индекса в схеме v2 в `next` из старого
/// Tantivy docstore + `docs_meta` (исходные файлы не читаются). Текущий индекс
/// не изменяется; писатель должен быть остановлен (проверяется `IndexLock`).
pub fn build_v2_candidate(current: &Path, next: &Path) -> Result<V2BuildReport, String> {
    build_candidate_ex(
        current,
        next,
        "v2",
        false,
        crate::search::tantivy_engine::DocstoreConfig::default(),
    )
}

/// Этап V3: кандидат с дедупликацией контента (канон + metadata-only копии,
/// сайдкар `docs_dups.bin`) из старого docstore + `docs_meta`.
pub fn build_v3_candidate(current: &Path, next: &Path) -> Result<V2BuildReport, String> {
    build_candidate_ex(
        current,
        next,
        "v3",
        true,
        crate::search::tantivy_engine::DocstoreConfig::default(),
    )
}

/// Этап V4: кандидат V3 (дедуп) с zstd-сжатием docstore (A/B против LZ4).
pub fn build_v4_candidate(
    current: &Path,
    next: &Path,
    zstd_level: i32,
    block_size: usize,
) -> Result<V2BuildReport, String> {
    if !(1..=19).contains(&zstd_level) {
        return Err("zstd level должен быть в диапазоне 1..19".to_string());
    }
    if !(4096..=1_048_576).contains(&block_size) {
        return Err("docstore block_size должен быть в диапазоне 4096..1048576".to_string());
    }
    let cfg = crate::search::tantivy_engine::DocstoreConfig::zstd(zstd_level, block_size);
    build_candidate_ex(current, next, "v4", true, cfg)
}

/// Этап V5: кандидат с дедупликацией и внешним content-addressed store
/// (`docs_content.dat/.idx`, zstd), docstore Tantivy без stored `content`.
pub fn build_v5_candidate(
    current: &Path,
    next: &Path,
    zstd_level: i32,
    block_size: usize,
) -> Result<V2BuildReport, String> {
    if !(1..=19).contains(&zstd_level) {
        return Err("zstd level должен быть в диапазоне 1..19".to_string());
    }
    if !(4096..=1_048_576).contains(&block_size) {
        return Err("docstore block_size должен быть в диапазоне 4096..1048576".to_string());
    }
    let cfg = crate::search::tantivy_engine::DocstoreConfig::zstd(zstd_level, block_size);
    build_candidate_ex(current, next, "v5", true, cfg)
}

fn build_candidate_ex(
    current: &Path,
    next: &Path,
    stage: &str,
    dedup: bool,
    docstore: crate::search::tantivy_engine::DocstoreConfig,
) -> Result<V2BuildReport, String> {
    ensure_distinct_paths(current, next, "кандидат v2/v3/v4")?;
    if !current.join("tantivy").join("meta.json").exists() {
        return Err("текущий Tantivy-индекс не найден".to_string());
    }
    let _cur_lock = IndexLock::try_acquire(current)
        .map_err(|e| format!("блокировка текущего индекса: {e}"))?
        .ok_or("текущий индекс занят другим процессом (GUI/watch) — остановите его")?;
    let _next_lock = IndexLock::try_acquire(next)
        .map_err(|e| format!("блокировка каталога кандидата: {e}"))?
        .ok_or("каталог кандидата занят другим процессом")?;
    let bytes_before = dir_total_bytes(current);
    let mut meta = load_docs_meta(current);
    let rebuild = if stage == "v5" {
        crate::search::tantivy_engine::rebuild_v5_index(current, next, &mut meta, docstore)?
    } else if stage == "v4" {
        crate::search::tantivy_engine::rebuild_v4_index(current, next, &mut meta, docstore)?
    } else if dedup {
        crate::search::tantivy_engine::rebuild_v3_index(current, next, &mut meta)?
    } else {
        crate::search::tantivy_engine::rebuild_v2_index(current, next, &mut meta)?
    };

    // Метаданные кандидата: актуальная карта (после prune по docstore),
    // сжатый формат GDDMETA2 и служебные настройки/контейнеры.
    save_docs_meta(next, &meta).map_err(|e| format!("docs_meta кандидата: {e}"))?;
    for name in [
        "docs_containers.bin",
        "docs_containers.log",
        "settings.json",
        "roots.json",
        "scan_candidates.bin",
        "poiskovik-scan-progress.json",
        "scan_journal.bin",
        "dwg_skipped.log",
        "pdf_skipped.log",
    ] {
        let src = current.join(name);
        if src.exists() {
            fs::copy(&src, next.join(name)).map_err(|e| format!("копирование {name}: {e}"))?;
        }
    }
    let tantivy_bytes = dir_total_bytes(&next.join("tantivy"));
    update_index_summary(next, meta.len(), tantivy_bytes)
        .map_err(|e| format!("meta.json кандидата: {e}"))?;
    let _ = fs::remove_file(next.join("poiskovik-v2.checkpoint"));
    let _ = fs::remove_file(next.join(LOCK_FILE));
    if crate::search::tantivy_engine::TantivyEngine::open(next).is_none() {
        return Err(format!("кандидат {stage} не открывается после сборки"));
    }
    let meta_after = load_docs_meta(next).len();
    if meta_after != rebuild.documents {
        return Err(format!(
            "кандидат {stage}: docs_meta {meta_after}, документов в Tantivy {}",
            rebuild.documents
        ));
    }
    let dups = crate::storage::load_dups(next);
    if dedup && !dups.is_empty() {
        let grouped: usize = dups.values().map(Vec::len).sum();
        if grouped > meta_after {
            return Err(format!(
                "кандидат {stage}: групп дубликатов {grouped} больше документов {meta_after}"
            ));
        }
    }
    if stage == "v5" && !next.join(crate::storage::CONTENT_IDX_FILE).exists() {
        return Err("кандидат v5: не создан индекс content store".to_string());
    }
    let bytes_after = dir_total_bytes(next);
    Ok(V2BuildReport {
        documents: rebuild.documents,
        source_documents: rebuild.source_documents,
        resumed_from: rebuild.resumed_from,
        segments_before: rebuild.segments_before,
        segments_after: rebuild.segments_after,
        batches: rebuild.batches,
        bytes_before,
        bytes_after,
    })
}

/// Атомарно переключает `current -> backup`, `next -> current`; при ошибке
/// возвращает исходный каталог на место. Требует остановленного писателя.
pub fn promote_v2_candidate(current: &Path, next: &Path, backup: &Path) -> Result<(), String> {
    ensure_distinct_paths(current, next, "переключение v2")?;
    ensure_distinct_paths(current, backup, "бэкап v2")?;
    ensure_distinct_paths(next, backup, "бэкап v2")?;
    if !current.exists() {
        return Err("текущий индекс не найден".to_string());
    }
    if !next.exists() {
        return Err("каталог кандидата не найден".to_string());
    }
    if backup.exists() {
        return Err(format!(
            "каталог бэкапа уже существует: {}",
            backup.display()
        ));
    }
    // Проверяем, что никто не держит блокировку текущего/нового индекса, и
    // сразу отпускаем файлы перед rename каталогов (Windows).
    for (dir, what) in [(current, "текущий"), (next, "кандидат")] {
        let held =
            IndexLock::try_acquire(dir).map_err(|e| format!("блокировка {what} индекса: {e}"))?;
        if held.is_none() {
            return Err(format!("{what} индекс занят другим процессом"));
        }
    }
    if crate::search::tantivy_engine::TantivyEngine::open(next).is_none() {
        return Err("кандидат v2 не открывается — переключение отменено".to_string());
    }
    if let Some(parent) = backup.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("каталог бэкапа: {e}"))?;
    }
    fs::rename(current, backup).map_err(|e| format!("current -> backup: {e}"))?;
    if let Err(e) = fs::rename(next, current) {
        let _ = fs::rename(backup, current);
        return Err(format!("next -> current: {e}"));
    }
    if crate::search::tantivy_engine::TantivyEngine::open(current).is_none() {
        let _ = fs::rename(current, next);
        let _ = fs::rename(backup, current);
        return Err("новый индекс не открывается после переключения — выполнен откат".to_string());
    }
    Ok(())
}

/// Откат V2: `current -> failed`, `backup -> current`. `failed` сохраняет
/// неудачный кандидат/новый индекс для разбора, не удаляя его.
pub fn rollback_v2_candidate(current: &Path, backup: &Path, failed: &Path) -> Result<(), String> {
    ensure_distinct_paths(current, backup, "откат v2")?;
    ensure_distinct_paths(current, failed, "откат v2")?;
    ensure_distinct_paths(backup, failed, "откат v2")?;
    if !backup.exists() {
        return Err("бэкап v2 не найден".to_string());
    }
    if failed.exists() {
        return Err(format!(
            "каталог failed уже существует: {}",
            failed.display()
        ));
    }
    if current.exists() {
        fs::rename(current, failed).map_err(|e| format!("current -> failed: {e}"))?;
    }
    if let Err(e) = fs::rename(backup, current) {
        if failed.exists() {
            let _ = fs::rename(failed, current);
        }
        return Err(format!("backup -> current: {e}"));
    }
    if crate::search::tantivy_engine::TantivyEngine::open(current).is_none() {
        return Err("после отката индекс не открывается".to_string());
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct ScanListMeta {
    roots: Vec<String>,
    saved_at_ms: i64,
    files: u64,
}

/// Список файлов незавершённого скана вместе с его идентификатором
/// (время сохранения + checksum содержимого). По идентификатору проверяется
/// актуальность сохранённого курсора прогресса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanListInfo {
    pub files: Vec<PathBuf>,
    pub saved_at_ms: i64,
    pub checksum: u64,
}

/// Состояние курсора потокового скана. Обновляется после commit/flush;
/// при совпадении roots/saved_at/checksum/files_count скан продолжается с
/// `cursor`, не перепроверяя уже пройденный префикс списка.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanProgressState {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub roots: Vec<String>,
    #[serde(default)]
    pub saved_at_ms: i64,
    #[serde(default)]
    pub checksum: u64,
    #[serde(default)]
    pub files_count: u64,
    #[serde(default)]
    pub cursor: u64,
    #[serde(default)]
    pub processed_files: u64,
    #[serde(default)]
    pub reused: u64,
    #[serde(default)]
    pub appended: u64,
    #[serde(default)]
    pub errors: u64,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Читает сохранённый курсор незавершённого скана (None при отсутствии/повреждении).
pub fn load_scan_progress(dir: &Path) -> Option<ScanProgressState> {
    let bytes = fs::read(dir.join(SCAN_PROGRESS_FILE)).ok()?;
    let state: ScanProgressState = serde_json::from_slice(&bytes).ok()?;
    (state.version == SCAN_PROGRESS_VERSION).then_some(state)
}

/// Атомарно сохраняет курсор незавершённого скана.
pub fn save_scan_progress(dir: &Path, state: &ScanProgressState) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, SCAN_PROGRESS_FILE);
    let payload =
        serde_json::to_vec(state).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        writer.write_all(&payload)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(SCAN_PROGRESS_FILE))?;
    Ok(())
}

/// Удаляет курсор незавершённого скана.
pub fn clear_scan_progress(dir: &Path) {
    let _ = fs::remove_file(dir.join(SCAN_PROGRESS_FILE));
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

/// FNV-1a 64 для контрольной суммы потоковых служебных форматов.
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Запоминает найденные файлы в сжатом формате GDSCAN02 (zlib + checksum).
///
/// Формат: magic, saved_at_ms, roots, files_count, checksum, затем поток
/// записей `[u32 len][UTF-8 path]`. Старые текстовые файлы удаляются только
/// после успешной атомарной замены нового файла.
pub fn save_scan_list(dir: &Path, roots: &[String], files: &[PathBuf]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, SCAN_LIST_BIN);
    let saved_at_ms = now_ms();
    {
        let file = File::create(&tmp)?;
        let mut out = BufWriter::new(file);
        out.write_all(&SCAN_LIST_MAGIC)?;
        out.write_all(&saved_at_ms.to_le_bytes())?;
        out.write_all(&(roots.len() as u32).to_le_bytes())?;
        for root in roots {
            let bytes = root.as_bytes();
            let len = u32::try_from(bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "корень слишком длинный")
            })?;
            out.write_all(&len.to_le_bytes())?;
            out.write_all(bytes)?;
        }
        out.write_all(&(files.len() as u64).to_le_bytes())?;
        let checksum_pos = out.stream_position()?;
        out.write_all(&[0u8; 8])?;

        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut encoder = ZlibEncoder::new(out, Compression::default());
        for path in files {
            let text = path.to_string_lossy();
            let bytes = text.as_bytes();
            let len = u32::try_from(bytes.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "путь слишком длинный"))?;
            let len_bytes = len.to_le_bytes();
            hash = fnv1a_update(hash, &len_bytes);
            hash = fnv1a_update(hash, bytes);
            encoder.write_all(&len_bytes)?;
            encoder.write_all(bytes)?;
        }
        let mut out = encoder.finish()?;
        out.flush()?;
        out.seek(SeekFrom::Start(checksum_pos))?;
        out.write_all(&hash.to_le_bytes())?;
        out.flush()?;
        out.get_ref().sync_all()?;
    }
    fs::rename(&tmp, dir.join(SCAN_LIST_BIN))?;
    let _ = fs::remove_file(dir.join(SCAN_LIST_FILE));
    let _ = fs::remove_file(dir.join(SCAN_LIST_META));
    Ok(())
}

/// Читает сжатый список GDSCAN02; повреждение или несовпадение checksum/корней
/// возвращает `None` (будет выполнен свежий обход).
fn load_scan_list_bin_info(dir: &Path, roots: &[String], max_age_ms: i64) -> Option<ScanListInfo> {
    let file = fs::File::open(dir.join(SCAN_LIST_BIN)).ok()?;
    let mut reader = BufReader::new(file);
    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).ok()?;
    if magic != SCAN_LIST_MAGIC {
        return None;
    }
    let mut saved = [0u8; 8];
    reader.read_exact(&mut saved).ok()?;
    let saved_at_ms = i64::from_le_bytes(saved);
    let mut rc = [0u8; 4];
    reader.read_exact(&mut rc).ok()?;
    let roots_count = u32::from_le_bytes(rc) as usize;
    if roots_count > 4096 {
        return None;
    }
    let mut stored_roots = Vec::with_capacity(roots_count);
    for _ in 0..roots_count {
        reader.read_exact(&mut rc).ok()?;
        let len = u32::from_le_bytes(rc) as usize;
        if len == 0 || len > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).ok()?;
        stored_roots.push(String::from_utf8(buf).ok()?);
    }
    if !same_roots(&stored_roots, roots)
        || (max_age_ms != i64::MAX && now_ms() - saved_at_ms > max_age_ms)
    {
        return None;
    }
    let mut count_bytes = [0u8; 8];
    reader.read_exact(&mut count_bytes).ok()?;
    let files_count = u64::from_le_bytes(count_bytes);
    let mut checksum_bytes = [0u8; 8];
    reader.read_exact(&mut checksum_bytes).ok()?;
    let expected_checksum = u64::from_le_bytes(checksum_bytes);

    let mut decoder = ZlibDecoder::new(reader);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut files = Vec::with_capacity(files_count.min(1_000_000) as usize);
    for _ in 0..files_count {
        let mut lb = [0u8; 4];
        decoder.read_exact(&mut lb).ok()?;
        hash = fnv1a_update(hash, &lb);
        let len = u32::from_le_bytes(lb) as usize;
        if len == 0 || len > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u8; len];
        decoder.read_exact(&mut buf).ok()?;
        hash = fnv1a_update(hash, &buf);
        files.push(PathBuf::from(String::from_utf8(buf).ok()?));
    }
    if hash != expected_checksum {
        return None;
    }
    Some(ScanListInfo {
        files,
        saved_at_ms,
        checksum: expected_checksum,
    })
}

/// Старый текстовый список — чтение существующих индексов до миграции.
fn load_scan_list_legacy_info(
    dir: &Path,
    roots: &[String],
    max_age_ms: i64,
) -> Option<ScanListInfo> {
    let bytes = fs::read(dir.join(SCAN_LIST_META)).ok()?;
    let meta: ScanListMeta = serde_json::from_slice(&bytes).ok()?;
    if !same_roots(&meta.roots, roots)
        || (max_age_ms != i64::MAX && now_ms() - meta.saved_at_ms > max_age_ms)
    {
        return None;
    }
    let file = fs::File::open(dir.join(SCAN_LIST_FILE)).ok()?;
    let files: Vec<PathBuf> = std::io::BufRead::lines(BufReader::new(file))
        .map_while(|line| line.ok())
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    if files.is_empty() && meta.files > 0 {
        return None;
    }
    Some(ScanListInfo {
        files,
        saved_at_ms: meta.saved_at_ms,
        checksum: 0,
    })
}

/// Читает список файлов незавершённого скана вместе с идентификатором
/// (новый GDSCAN02, иначе legacy-текст). `max_age_ms == i64::MAX` — без TTL.
pub fn load_scan_list_info(dir: &Path, roots: &[String], max_age_ms: i64) -> Option<ScanListInfo> {
    if dir.join(SCAN_LIST_BIN).exists() {
        load_scan_list_bin_info(dir, roots, max_age_ms)
    } else {
        load_scan_list_legacy_info(dir, roots, max_age_ms)
    }
}

/// Читает список файлов незавершённого скана: новый сжатый GDSCAN02, иначе
/// старый текстовый. Только для тех же корней и не старше `max_age_ms`.
pub fn load_scan_list(dir: &Path, roots: &[String], max_age_ms: i64) -> Option<Vec<PathBuf>> {
    load_scan_list_info(dir, roots, max_age_ms).map(|info| info.files)
}

/// Удаляет список после полностью завершённого скана (все форматы).
pub fn clear_scan_list(dir: &Path) {
    let _ = fs::remove_file(dir.join(SCAN_LIST_BIN));
    let _ = fs::remove_file(dir.join(SCAN_LIST_FILE));
    let _ = fs::remove_file(dir.join(SCAN_LIST_META));
    clear_scan_progress(dir);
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
mod tests;
