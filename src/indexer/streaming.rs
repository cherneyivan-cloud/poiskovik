//! Потоковая индексация в Tantivy с метаданными без текстов (`docs_meta`).
//!
//! Общая реализация для GUI (`index_folders`) и CLI (`poiskovik-cli index` / `watch`):
//! документы пишутся порциями и коммитятся, в памяти — только метаданные;
//! прерывание сохраняет всё уже проиндексированное, а завершённый проход удаляет
//! из индекса пропавшие с диска файлы.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::core::Document;
use crate::indexer::{self, ScanConfig, ScanProgress};
use crate::search::tantivy_engine::{self, StreamWriter};
use crate::storage;

/// Список файлов прерванного скана считаем свежим сутки.
pub const SCAN_LIST_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// После этого объёма `docs_meta.log` журнал сворачивается в GDDMETA2
/// прямо во время длинного скана, не дожидаясь его окончания.
const META_LOG_COMPACT_BYTES: u64 = 64 * 1024 * 1024;
/// Как часто сохранять курсор, когда в текущем батче нет новых документов.
const PROGRESS_SAVE_SECS: u64 = 15;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Итог потокового прохода индексации.
#[derive(Debug, Default, Clone)]
pub struct StreamIndexSummary {
    pub documents: usize,
    pub files_found: u64,
    pub skipped_by_extension: u64,
    pub reused: u64,
    pub errors: u64,
    pub appended: u64,
    pub cancelled: bool,
    pub crawl_cancelled: bool,
    pub total_files: u64,
    pub processed_files: u64,
    pub content_budget_exhausted: bool,
    pub documents_capped: bool,
}

impl StreamIndexSummary {
    /// Сообщение для строки статуса GUI / итога CLI.
    pub fn message(&self) -> String {
        if self.crawl_cancelled {
            return "Индексация остановлена: обход папок не завершён, индекс не изменён"
                .to_string();
        }
        if self.cancelled {
            return format!(
                "Индексация приостановлена: обработано {} из {}, переиспользовано {}, новых {}",
                self.processed_files, self.total_files, self.reused, self.appended
            );
        }
        let mut msg = format!(
            "Индекс: {} документов (готово), переиспользовано {}, новых {}",
            self.documents, self.reused, self.appended
        );
        if self.errors > 0 {
            msg.push_str(&format!(", ошибок чтения {}", self.errors));
        }
        msg
    }
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    total += dir_size(&p);
                } else {
                    total += meta.len();
                }
            }
        }
    }
    total
}

/// Ищет путь активного контейнера (zip/mbox/pst/ost), которому принадлежит
/// внутренний документ `path!entry` / `path#N` / `pst://path#id`. Возвращает
/// самый длинный подходящий префикс (для Outlook — путь к файлу на диске).
fn container_prefix_of(path: &str, containers: &storage::ContainerMap) -> Option<String> {
    if let Some(rest) = path.strip_prefix("pst://")
        && let Some((file_path, _id)) = rest.rsplit_once('#')
        && containers.contains_key(file_path)
    {
        return Some(file_path.to_string());
    }
    let mut found: Option<String> = None;
    for (idx, ch) in path.char_indices() {
        if ch == '!' || ch == '#' {
            let prefix = &path[..idx];
            if containers.contains_key(prefix) {
                found = Some(prefix.to_string());
            }
        }
    }
    found
}

/// Потоковая индексация в Tantivy: документы пишутся порциями и коммитятся,
/// в памяти — только метаданные (`docs_meta`) без текстов. Подходит для
/// миллионов файлов; прерывание сохраняет всё уже проиндексированное.
pub fn index_folders_streaming(
    dir: &Path,
    roots: &[String],
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> Result<StreamIndexSummary, String> {
    index_folders_streaming_preserving(dir, roots, &[], progress, cancel)
}

/// Как [`index_folders_streaming`], но документы из `preserve_roots` не удаляются
/// при завершающем проходе и эти папки не обходятся: используется для
/// выключенных из обновления папок (их индекс остаётся доступным поиску).
pub fn index_folders_streaming_preserving(
    dir: &Path,
    roots: &[String],
    preserve_roots: &[String],
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> Result<StreamIndexSummary, String> {
    index_folders_streaming_impl(dir, roots, preserve_roots, progress, cancel, false)
}

/// Как [`index_folders_streaming_preserving`], но дополнительно автоматически
/// индексирует найденные PST/OST Outlook (стандартные каталоги Outlook).
/// Используется приложением (CLI/GUI); тесты вызывают вариант без автообхода.
pub fn index_folders_streaming_preserving_with_outlook(
    dir: &Path,
    roots: &[String],
    preserve_roots: &[String],
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> Result<StreamIndexSummary, String> {
    index_folders_streaming_impl(dir, roots, preserve_roots, progress, cancel, true)
}

fn index_folders_streaming_impl(
    dir: &Path,
    roots: &[String],
    preserve_roots: &[String],
    progress: &ScanProgress,
    cancel: &AtomicBool,
    include_outlook_sources: bool,
) -> Result<StreamIndexSummary, String> {
    let _lock = storage::IndexLock::try_acquire(dir)
        .map_err(|e| format!("не удалось заблокировать индекс: {e}"))?
        .ok_or("индекс занят другим процессом (index/watch)")?;

    // Повторно предложенные/неканонически записанные корни не должны
    // сканироваться и индексироваться дважды. Выключенные папки исключаем
    // из обхода, но сохраняем уже проиндексированные документы.
    let preserved = storage::dedupe_roots(preserve_roots);
    let normalized_roots = storage::active_roots(roots, &preserved);
    let roots = normalized_roots.as_slice();

    // Метаданные прошлых проходов: миграция из старого манифеста Tantivy
    // (index.bin + манифест → docs_meta.bin) при первом запуске.
    let mut meta = storage::load_docs_meta(dir);
    let mut containers = storage::load_containers(dir);
    if meta.is_empty() {
        let legacy = tantivy_engine::export_legacy_meta(dir);
        if !legacy.is_empty() {
            for m in legacy {
                let path = m.path.clone();
                meta.insert(path, storage::DocInfo::from_meta(&m));
            }
            let _ = storage::save_docs_meta(dir, &meta);
        }
    }
    // Старый журнал с полными текстами (до 0.2.10) больше не нужен.
    let _ = std::fs::remove_file(dir.join("scan_journal.bin"));

    let paths: Vec<std::path::PathBuf> = roots.iter().map(std::path::PathBuf::from).collect();
    let config = ScanConfig::with_defaults(paths);

    let mut crawl_skipped = 0u64;
    let mut crawl_capped = false;
    // Незавершённый скан хранит свой список бессрочно (до полного завершения
    // или смены корней): 24-часовой TTL больше не теряет прогресс.
    let scan_info = match storage::load_scan_list_info(dir, roots, i64::MAX) {
        Some(info) => info,
        None => {
            let crawl = indexer::crawl_candidates(&config, progress, Some(cancel));
            if crawl.cancelled {
                return Ok(StreamIndexSummary {
                    documents: meta.len(),
                    cancelled: true,
                    crawl_cancelled: true,
                    ..StreamIndexSummary::default()
                });
            }
            crawl_skipped = crawl.skipped_by_extension;
            crawl_capped = crawl.documents_capped;
            if let Err(e) = storage::save_scan_list(dir, roots, &crawl.files) {
                eprintln!("не удалось сохранить список файлов скана: {e}");
            }
            let info = storage::load_scan_list_info(dir, roots, i64::MAX);
            storage::ScanListInfo {
                saved_at_ms: info.as_ref().map(|i| i.saved_at_ms).unwrap_or(0),
                checksum: info.as_ref().map(|i| i.checksum).unwrap_or(0),
                files: crawl.files,
            }
        }
    };
    let scan_saved_at_ms = scan_info.saved_at_ms;
    let scan_checksum = scan_info.checksum;
    let mut files = scan_info.files;
    // Если выключенная папка вложена в активный корень (или наоборот, внутри
    // выключенного родителя включён дочерний корень) — не обновляем файлы,
    // которые по самой специфичной настройке относятся к выключенному корню.
    if !preserved.is_empty() {
        files.retain(|p| {
            let text = p.to_string_lossy();
            !storage::path_is_preserved(&text, roots, &preserved)
        });
    }
    let files = files;
    // PST/OST Outlook из стандартных каталогов (AppData исключён из обычного
    // обхода корней). Они обрабатываются отдельно и не меняют курсор/чексум
    // списка основных файлов — прерванный скан продолжается с того же места.
    let outlook_files: Vec<std::path::PathBuf> = if include_outlook_sources {
        let mut found = indexer::pst::outlook_data_files();
        let known: HashSet<String> = files
            .iter()
            .map(|p| p.to_string_lossy().to_lowercase())
            .collect();
        found.retain(|p| {
            let text = p.to_string_lossy().into_owned();
            !known.contains(&text.to_lowercase())
                && !storage::path_is_preserved(&text, roots, &preserved)
        });
        found
    } else {
        Vec::new()
    };
    let total = files.len() as u64;

    // Курсор прошлого запуска валиден только для того же списка и корней.
    let mut start_cursor = 0usize;
    let mut reused = 0u64;
    let mut errors = 0u64;
    let mut appended = 0u64;
    if let Some(p) = storage::load_scan_progress(dir)
        && p.roots == roots
        && scan_saved_at_ms != 0
        && p.saved_at_ms == scan_saved_at_ms
        && p.checksum == scan_checksum
        && p.files_count == total
        && p.cursor <= total
    {
        start_cursor = p.cursor as usize;
        reused = p.reused;
        errors = p.errors;
        appended = p.appended;
        eprintln!(
            "streaming: продолжаю скан с курсора {}/{} файлов (reused={}, appended={})",
            start_cursor, total, reused, appended
        );
    }
    let start_cursor = start_cursor.min(files.len());
    progress.set_total_and_reset(total);
    progress.set_initial_done(start_cursor as u64, reused);

    let budget = indexer::ContentBudget::new(indexer::default_content_budget());
    // Ограничитель одновременного разбора крупных файлов (память).
    let limiter = indexer::HeavyLimiter::new_default();
    let mut index_bytes = dir_size(&dir.join("tantivy"));
    let mut writer = StreamWriter::open_or_create(dir).map_err(|e| format!("Tantivy: {e}"))?;
    let mut dedup = tantivy_engine::DedupState::from_meta(&meta);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .ok();

    // Небольшой чанк: результаты разбора всех файлов чанка временно живут в
    // памяти до записи в Tantivy. На 512 документах с крупными PDF/DOCX это
    // давало многогигабайтные пики RSS; 32 сохраняет параллелизм без пиков.
    const CHUNK: usize = 32;
    // Массовый проход: реже коммитим (20 000 док. или 15 с) — меньше сегментов
    // и накладных расходов Tantivy; пауза/отмена по-прежнему сохраняет всё
    // обработанное. Замер: полная индексация 20k док. −55% времени.
    const COMMIT_DOCS: usize = 20_000;
    const COMMIT_SECS: u64 = 15;

    let mut next_id: u64 = 0;
    let mut pending_meta: Vec<storage::DocMeta> = Vec::new();
    let mut pending_containers: Vec<(String, storage::ContainerInfo)> = Vec::new();
    let mut parsed_containers: HashSet<String> = HashSet::new();
    let mut new_inner_keys: HashSet<String> = HashSet::new();
    let mut since_commit: usize = 0;
    let mut last_commit = Instant::now();
    let mut last_progress = Instant::now();
    let mut cancelled = false;

    let save_progress = |cursor: usize,
                         processed_files: u64,
                         reused: u64,
                         appended: u64,
                         errors: u64,
                         current: Option<String>,
                         state: &str|
     -> Result<(), String> {
        let progress_state = storage::ScanProgressState {
            version: storage::SCAN_PROGRESS_VERSION,
            roots: roots.to_vec(),
            saved_at_ms: scan_saved_at_ms,
            checksum: scan_checksum,
            files_count: total,
            cursor: cursor as u64,
            processed_files,
            reused,
            appended,
            errors,
            current,
            state: state.to_string(),
            updated_at_ms: now_ms(),
        };
        storage::save_scan_progress(dir, &progress_state)
            .map_err(|e| format!("не удалось сохранить курсор скана: {e}"))
    };

    let flush = |writer: &mut StreamWriter,
                 meta: &mut storage::DocInfoMap,
                 pending: &mut Vec<storage::DocMeta>,
                 containers: &mut storage::ContainerMap,
                 pending_containers: &mut Vec<(String, storage::ContainerInfo)>,
                 bytes: u64|
     -> Result<(), String> {
        writer.commit().map_err(|e| format!("Tantivy: {e}"))?;
        if !pending.is_empty() {
            let batch = std::mem::take(pending);
            storage::append_docs_meta(dir, &batch)
                .map_err(|e| format!("не удалось сохранить метаданные: {e}"))?;
            for m in batch {
                let info = storage::DocInfo::from_meta(&m);
                meta.insert(m.path, info);
            }
        }
        if !pending_containers.is_empty() {
            let batch = std::mem::take(pending_containers);
            storage::append_containers(dir, &batch)
                .map_err(|e| format!("не удалось сохранить контейнеры: {e}"))?;
            for (path, info) in batch {
                containers.insert(path, info);
            }
        }
        // Долгий скан может идти часами: не копим сотни мегабайт
        // docs_meta.log до финала, а периодически сворачиваем его в GDDMETA2.
        let meta_log_bytes = std::fs::metadata(dir.join("docs_meta.log"))
            .map(|m| m.len())
            .unwrap_or(0);
        if meta_log_bytes >= META_LOG_COMPACT_BYTES {
            storage::save_docs_meta(dir, meta)
                .map_err(|e| format!("не удалось компактизировать метаданные: {e}"))?;
            storage::save_containers(dir, containers)
                .map_err(|e| format!("не удалось сохранить контейнеры: {e}"))?;
        }
        let _ = storage::update_index_summary(dir, meta.len(), bytes);
        Ok(())
    };

    save_progress(
        start_cursor,
        start_cursor as u64,
        reused,
        appended,
        errors,
        progress.current(),
        "indexing",
    )?;

    // Outlook PST/OST из стандартных каталогов: индексируем до основного
    // прохода, чтобы письма стали доступны поиску сразу (основной скан может
    // идти часами). Курсор основного списка файлов при этом не сдвигается.
    if !outlook_files.is_empty() {
        let skip = &config.skip_extensions;
        for path in &outlook_files {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            progress.set_current(path);
            match indexer::stream_file_controlled(
                path,
                next_id,
                skip,
                &meta,
                &containers,
                &budget,
                Some(&limiter),
                Some(cancel),
            ) {
                Ok(indexer::StreamFile::Unchanged(_)) => {
                    reused += 1;
                    progress.bump_reused();
                }
                Ok(indexer::StreamFile::Parsed { docs, container }) => {
                    if let Some(info) = container {
                        let ckey = path.to_string_lossy().into_owned();
                        parsed_containers.insert(ckey.clone());
                        for d in &docs {
                            new_inner_keys.insert(d.path.clone());
                        }
                        containers.insert(ckey.clone(), info);
                        pending_containers.push((ckey, info));
                    }
                    let mut batch: Vec<(Document, u64)> = Vec::with_capacity(docs.len());
                    for mut doc in docs {
                        doc.id = next_id;
                        next_id += 1;
                        let hash = tantivy_engine::document_hash(&doc);
                        let meta_entry = storage::DocMeta::from_document(&doc, hash);
                        let new_info = storage::DocInfo::from_document(&doc, hash);
                        let path_key = doc.path.clone();
                        let prepared = tantivy_engine::dedup_prepare_document(
                            doc, hash, &meta, &mut dedup, dir,
                        );
                        meta.insert(path_key, new_info);
                        pending_meta.push(meta_entry);
                        batch.extend(prepared);
                    }
                    if !batch.is_empty() {
                        writer
                            .upsert_owned(&mut batch)
                            .map_err(|e| format!("Tantivy: {e}"))?;
                        appended += batch.len() as u64;
                    }
                }
                Err(err) => {
                    errors += 1;
                    eprintln!("streaming: Outlook {} пропущен: {err}", path.display());
                }
            }
        }
        if !pending_meta.is_empty() || !pending_containers.is_empty() {
            flush(
                &mut writer,
                &mut meta,
                &mut pending_meta,
                &mut containers,
                &mut pending_containers,
                index_bytes,
            )?;
        }
        since_commit = 0;
        last_commit = Instant::now();
        last_progress = Instant::now();
        save_progress(
            start_cursor,
            start_cursor as u64,
            reused,
            appended,
            errors,
            progress.current(),
            "indexing",
        )?;
    }

    let mut offset = start_cursor;
    while offset < files.len() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let end = (offset + CHUNK).min(files.len());
        let chunk = &files[offset..end];
        let base_id = next_id;
        let meta_ref = &meta;
        let containers_ref = &containers;
        let skip = &config.skip_extensions;
        let budget_ref = &budget;
        let limiter_ref = &limiter;
        let parse_chunk = || -> Vec<(std::path::PathBuf, std::io::Result<indexer::StreamFile>)> {
            chunk
                .par_iter()
                .enumerate()
                .map(|(offset, path)| {
                    // Чанк (32 файла) обрабатываем целиком, чтобы курсор
                    // сдвигался только за полностью обработанный префикс;
                    // отмена проверяется между чанками.
                    progress.set_current(path);
                    let result = indexer::stream_file_controlled(
                        path,
                        base_id + offset as u64,
                        skip,
                        meta_ref,
                        containers_ref,
                        budget_ref,
                        Some(limiter_ref),
                        Some(cancel),
                    );
                    progress.bump_done();
                    (path.clone(), result)
                })
                .collect()
        };
        let results = match &pool {
            Some(pool) => pool.install(parse_chunk),
            None => parse_chunk(),
        };
        for (path, result) in results {
            match result {
                Ok(indexer::StreamFile::Unchanged(_hash)) => {
                    reused += 1;
                    progress.bump_reused();
                }
                Ok(indexer::StreamFile::Parsed { docs, container }) => {
                    if let Some(info) = container {
                        let ckey = path.to_string_lossy().into_owned();
                        parsed_containers.insert(ckey.clone());
                        for d in &docs {
                            new_inner_keys.insert(d.path.clone());
                        }
                        containers.insert(ckey.clone(), info);
                        pending_containers.push((ckey, info));
                    }
                    let mut batch: Vec<(Document, u64)> = Vec::with_capacity(docs.len());
                    for mut doc in docs {
                        doc.id = next_id;
                        next_id += 1;
                        let hash = tantivy_engine::document_hash(&doc);
                        let meta_entry = storage::DocMeta::from_document(&doc, hash);
                        let new_info = storage::DocInfo::from_document(&doc, hash);
                        let path_key = doc.path.clone();
                        let prepared = tantivy_engine::dedup_prepare_document(
                            doc, hash, &meta, &mut dedup, dir,
                        );
                        meta.insert(path_key, new_info);
                        pending_meta.push(meta_entry);
                        batch.extend(prepared);
                    }
                    if !batch.is_empty() {
                        writer
                            .upsert_owned(&mut batch)
                            .map_err(|e| format!("Tantivy: {e}"))?;
                        appended += batch.len() as u64;
                        since_commit += batch.len();
                    }
                }
                Err(_) => errors += 1,
            }
        }
        offset = end;
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        if since_commit >= COMMIT_DOCS
            || (since_commit > 0 && last_commit.elapsed() >= Duration::from_secs(COMMIT_SECS))
        {
            flush(
                &mut writer,
                &mut meta,
                &mut pending_meta,
                &mut containers,
                &mut pending_containers,
                index_bytes,
            )?;
            since_commit = 0;
            last_commit = Instant::now();
            save_progress(
                offset,
                offset as u64,
                reused,
                appended,
                errors,
                progress.current(),
                "indexing",
            )?;
            last_progress = Instant::now();
        } else if since_commit == 0
            && pending_meta.is_empty()
            && pending_containers.is_empty()
            && last_progress.elapsed() >= Duration::from_secs(PROGRESS_SAVE_SECS)
        {
            // В этом батче только неизменённые/ошибочные файлы — фиксировать
            // курсор безопасно без commit.
            save_progress(
                offset,
                offset as u64,
                reused,
                appended,
                errors,
                progress.current(),
                "indexing",
            )?;
            last_progress = Instant::now();
        }
    }

    if cancelled {
        // Прерывание/пауза: фиксируем всё проиндексированное, сворачиваем
        // метаданные в компактный GDDMETA2 и сохраняем курсор для resume.
        flush(
            &mut writer,
            &mut meta,
            &mut pending_meta,
            &mut containers,
            &mut pending_containers,
            index_bytes,
        )?;
        storage::save_docs_meta(dir, &meta)
            .map_err(|e| format!("не удалось сохранить метаданные: {e}"))?;
        storage::save_containers(dir, &containers)
            .map_err(|e| format!("не удалось сохранить контейнеры: {e}"))?;
        let summary_bytes = dir_size(&dir.join("tantivy"));
        storage::update_index_summary(dir, meta.len(), summary_bytes)
            .map_err(|e| format!("не удалось сохранить сводку: {e}"))?;
        save_progress(
            offset,
            offset as u64,
            reused,
            appended,
            errors,
            progress.current(),
            "paused",
        )?;
        return Ok(StreamIndexSummary {
            documents: meta.len(),
            files_found: total + crawl_skipped,
            skipped_by_extension: crawl_skipped,
            reused,
            errors,
            appended,
            cancelled: true,
            crawl_cancelled: false,
            total_files: total,
            processed_files: offset as u64,
            content_budget_exhausted: budget.remaining() == 0,
            documents_capped: crawl_capped,
        });
    }

    // Полный проход завершён: удаляем из индекса файлы, пропавшие с диска.
    // Ключи meta и список files сортируются одинаково (Path Ord) и сливаются
    // одним линейным проходом — вместо binary_search на каждый из миллионов ключей.
    // Внутренние документы архивов/`.mbox` (`path!entry` / `path#N`) остаются,
    // пока активен их контейнер; если контейнер переразобран в этом проходе —
    // только реально извлечённые сейчас ключи.
    let mut meta_paths: Vec<&Path> = meta.keys().map(|s| Path::new(s.as_str())).collect();
    meta_paths.sort_unstable();
    let mut removed_keys: Vec<String> = Vec::new();
    let mut file_index = 0usize;
    let active_file = |p: &Path| -> bool {
        files
            .binary_search_by(|candidate| candidate.as_path().cmp(p))
            .is_ok()
            || outlook_files.iter().any(|candidate| {
                if cfg!(windows) {
                    candidate
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&p.to_string_lossy())
                } else {
                    candidate.as_path() == p
                }
            })
    };
    for path in &meta_paths {
        while file_index < files.len() && files[file_index].as_path() < *path {
            file_index += 1;
        }
        if file_index < files.len() && files[file_index].as_path() == *path {
            continue;
        }
        let path_text = path.to_string_lossy();
        if storage::path_is_preserved(&path_text, roots, &preserved) {
            continue;
        }
        let mut keep = false;
        if let Some(container) = container_prefix_of(&path_text, &containers)
            && active_file(Path::new(&container))
        {
            keep = if parsed_containers.contains(&container) {
                new_inner_keys.contains(&path.to_string_lossy().into_owned())
            } else {
                true
            };
        }
        if !keep {
            removed_keys.push(path.to_string_lossy().into_owned());
        }
    }
    if !removed_keys.is_empty() {
        // V3: если удаляется канонический документ группы дубликатов,
        // переназначаем канон и возвращаем ему прежний content из индекса.
        let mut promoted =
            tantivy_engine::dedup_promote_removed(&removed_keys, &meta, &mut dedup, dir);
        if !promoted.is_empty() {
            writer
                .upsert_owned(&mut promoted)
                .map_err(|e| format!("Tantivy: {e}"))?;
        }
        writer
            .delete_keys(&removed_keys)
            .map_err(|e| format!("Tantivy: {e}"))?;
        for key in &removed_keys {
            meta.remove(key);
        }
    }
    // Убираем записи контейнеров, которых больше нет среди активных файлов.
    let stale_containers: Vec<String> = containers
        .keys()
        .filter(|c| {
            !storage::path_is_preserved(c, roots, &preserved) && !active_file(Path::new(c.as_str()))
        })
        .cloned()
        .collect();
    for c in stale_containers {
        containers.remove(&c);
    }
    index_bytes = dir_size(&dir.join("tantivy"));
    flush(
        &mut writer,
        &mut meta,
        &mut pending_meta,
        &mut containers,
        &mut pending_containers,
        index_bytes,
    )?;
    storage::save_docs_meta(dir, &meta)
        .map_err(|e| format!("не удалось сохранить метаданные: {e}"))?;
    storage::save_containers(dir, &containers)
        .map_err(|e| format!("не удалось сохранить контейнеры: {e}"))?;
    storage::update_index_summary(dir, meta.len(), index_bytes)
        .map_err(|e| format!("не удалось сохранить сводку: {e}"))?;
    storage::clear_scan_list(dir);

    Ok(StreamIndexSummary {
        documents: meta.len(),
        files_found: total + crawl_skipped,
        skipped_by_extension: crawl_skipped,
        reused,
        errors,
        appended,
        cancelled: false,
        crawl_cancelled: false,
        total_files: total,
        processed_files: progress.done(),
        content_budget_exhausted: budget.remaining() == 0,
        documents_capped: crawl_capped,
    })
}
