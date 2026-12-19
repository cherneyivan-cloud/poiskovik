//! Инкрементальное применение изменений файлов (для GUI-вотчера `notify`).
//!
//! В отличие от полного прохода (`index_folders_streaming`) не обходит корни и не
//! переписывает `docs_meta.bin` целиком: изменённые файлы разбираются через
//! `stream_file`, обновляются точечно в Tantivy, а операции upsert/delete
//! дописываются в `docs_meta.ops` (с автоматическим компактированием при росте).
//! `IncrementalWorker` держит метаданные в памяти между батчами вотчера.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::indexer::classify::{self, Kind};
use crate::indexer::{self, ContentBudget, HeavyLimiter, ScanConfig, StreamFile};
use crate::search::tantivy_engine::{self, StreamWriter};
use crate::storage::{self, ContainerInfo, ContainerMap, DocInfo, DocInfoMap, DocMeta};

/// Итог применения одного батча изменений.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChangeSummary {
    /// Файлов переразобразно (включая контейнеры).
    pub updated_files: usize,
    /// Документов добавлено/обновлено (zip/mbox раскрываются в несколько).
    pub updated_docs: usize,
    /// Документов удалено (файлы, каталоги, устаревшие записи архивов).
    pub removed: usize,
    /// Ошибок чтения/разбора (старая версия документа сохраняется).
    pub errors: usize,
}

/// Результат вызова [`apply_changes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied(ChangeSummary),
    /// Индекс занят другим проходом (`IndexLock`): батч пропущен, его покроет
    /// полный скан/периодическая сверка.
    Busy,
}

fn norm_path(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// Относится ли путь документа к удалённому файлу/каталогу `target`.
fn matches_removed(candidate: &str, target: &str) -> bool {
    let c = norm_path(candidate);
    let t = norm_path(target.trim_end_matches(['\\', '/']));
    if c == t {
        return true;
    }
    if c.starts_with(&format!("{t}!")) || c.starts_with(&format!("{t}#")) {
        return true;
    }
    for sep in ['\\', '/'] {
        let mut prefix = String::with_capacity(t.len() + 1);
        prefix.push_str(&t);
        prefix.push(sep);
        if c.starts_with(&prefix) {
            return true;
        }
    }
    false
}

/// Внутренний документ контейнера (`container!entry` / `container#N`)?
fn is_container_child(candidate: &str, container: &str) -> bool {
    let c = norm_path(candidate);
    let normalized = norm_path(container);
    c.starts_with(&format!("{normalized}!")) || c.starts_with(&format!("{normalized}#"))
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

/// Кэш состояния вотчера: метаданные/контейнеры и поколение индекса, для
/// которого они актуальны. Позволяет не читать весь `docs_meta.bin` на каждый
/// батч событий (на 223k док. это ~338 мс).
struct CachedState {
    meta: DocInfoMap,
    containers: ContainerMap,
    generation: Option<i64>,
}

/// Долгоживущий обработчик изменений для вотчера GUI.
pub struct IncrementalWorker {
    dir: PathBuf,
    roots: Vec<String>,
    disabled_roots: Vec<String>,
    cached: Option<CachedState>,
}

impl IncrementalWorker {
    pub fn new(dir: PathBuf, roots: Vec<String>) -> Self {
        Self::new_with_disabled(dir, roots, Vec::new())
    }

    /// Вотчер с выключенными из обновления корнями: события внутри них
    /// игнорируются, в том числе при обходе родительского каталога.
    pub fn new_with_disabled(
        dir: PathBuf,
        roots: Vec<String>,
        disabled_roots: Vec<String>,
    ) -> Self {
        Self {
            dir,
            roots,
            disabled_roots,
            cached: None,
        }
    }

    /// Применяет батч изменённых путей (см. [`apply_changes`]), переиспользуя
    /// загруженные метаданные между вызовами, пока не сменилось поколение индекса.
    pub fn apply(
        &mut self,
        changed: &[PathBuf],
        cancel: Option<&AtomicBool>,
    ) -> Result<ApplyOutcome, String> {
        apply_impl(
            &self.dir,
            &self.roots,
            &self.disabled_roots,
            changed,
            cancel,
            &mut self.cached,
        )
    }
}

/// Применяет изменения путей `changed` к существующему индексу (одноразовый
/// вызов без кэша состояния между батчами).
///
/// Для каждого пути:
/// - существующий файл — `stream_file`; при изменении/появлении обновляет
///   документы и `docs_meta`, для архива/`.mbox` удаляет устаревшие внутренние
///   документы и обновляет сайдкар контейнеров;
/// - существующий каталог — обходит его файлы (с теми же исключениями);
/// - отсутствующий путь — удаляет документы пути/архива/каталога из `docs_meta`
///   и Tantivy.
///
/// Ошибка чтения/разбора одного файла не прерывает батч и не стирает старую
/// версию документа.
pub fn apply_changes(
    dir: &Path,
    roots: &[String],
    changed: &[PathBuf],
    cancel: Option<&AtomicBool>,
) -> Result<ApplyOutcome, String> {
    let mut cached = None;
    apply_impl(dir, roots, &[], changed, cancel, &mut cached)
}

fn apply_impl(
    dir: &Path,
    roots: &[String],
    disabled_roots: &[String],
    changed: &[PathBuf],
    cancel: Option<&AtomicBool>,
    cached: &mut Option<CachedState>,
) -> Result<ApplyOutcome, String> {
    if changed.is_empty() {
        return Ok(ApplyOutcome::Applied(ChangeSummary::default()));
    }
    let is_preserved = |path: &str| storage::path_is_preserved(path, roots, disabled_roots);
    let lock = storage::IndexLock::try_acquire(dir).map_err(|e| e.to_string())?;
    let Some(_lock) = lock else {
        return Ok(ApplyOutcome::Busy);
    };

    let config = ScanConfig::with_defaults(roots.iter().map(PathBuf::from).collect::<Vec<_>>());
    // Переиспользуем кэш, только если поколение индекса не менялось извне.
    let current_generation = storage::generation(dir);
    let mut meta: DocInfoMap;
    let mut containers: ContainerMap;
    match cached.take() {
        Some(state) if state.generation == current_generation => {
            meta = state.meta;
            containers = state.containers;
        }
        _ => {
            meta = storage::load_docs_meta(dir);
            containers = storage::load_containers(dir);
        }
    }
    let mut writer = StreamWriter::open_or_create(dir).map_err(|e| format!("Tantivy: {e}"))?;
    let mut dedup = tantivy_engine::DedupState::from_meta(&meta);
    let budget = ContentBudget::new(indexer::default_content_budget());
    let limiter = HeavyLimiter::new_default();

    let mut pending_meta: Vec<DocMeta> = Vec::new();
    let mut pending_containers: Vec<(String, ContainerInfo)> = Vec::new();
    let mut batch: Vec<(crate::core::Document, u64)> = Vec::new();
    let mut delete_keys: Vec<String> = Vec::new();
    let mut deleted_meta: Vec<String> = Vec::new();
    let mut containers_changed = false;
    let mut updated_files: Vec<PathBuf> = Vec::new();
    let mut errors = 0usize;
    let mut next_id: u64 = meta.len() as u64;

    // Раскрываем каталоги в списки файлов.
    let mut files_to_process: Vec<PathBuf> = Vec::new();
    let mut paths_to_remove: Vec<String> = Vec::new();
    let crawl_opts = indexer::crawl::CrawlOptions {
        skip_dirs: config.skip_dirs.clone(),
    };
    for raw in changed {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if is_preserved(&raw.to_string_lossy()) {
            continue;
        }
        match std::fs::metadata(raw) {
            Ok(m) if m.is_dir() => {
                let (files, _, _) = indexer::crawl::collect_files_controlled(
                    std::slice::from_ref(raw),
                    &crawl_opts,
                    usize::MAX,
                    None,
                    cancel,
                );
                files_to_process.extend(files);
            }
            Ok(m) if m.is_file() => files_to_process.push(raw.clone()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                paths_to_remove.push(raw.to_string_lossy().into_owned());
            }
            Err(e) => {
                eprintln!("watch: ошибка доступа {}: {e}", raw.display());
                errors += 1;
            }
        }
    }
    files_to_process.sort();
    files_to_process.dedup();
    files_to_process.retain(|p| !is_preserved(&p.to_string_lossy()));

    let mut removed_meta_keys: Vec<String> = Vec::new();
    for target in &paths_to_remove {
        let keys: Vec<String> = meta
            .keys()
            .filter(|k| matches_removed(k, target) && !is_preserved(k))
            .cloned()
            .collect();
        for k in keys {
            if !removed_meta_keys.contains(&k) {
                removed_meta_keys.push(k);
            }
        }
        let old_containers: Vec<String> = containers
            .keys()
            .filter(|k| matches_removed(k, target) && !is_preserved(k))
            .cloned()
            .collect();
        for k in old_containers {
            containers.remove(&k);
            containers_changed = true;
        }
    }
    if !removed_meta_keys.is_empty() {
        let promoted =
            tantivy_engine::dedup_promote_removed(&removed_meta_keys, &meta, &mut dedup, dir);
        batch.extend(promoted);
        for k in removed_meta_keys {
            if meta.remove(&k).is_some() {
                deleted_meta.push(k.clone());
                delete_keys.push(k);
            }
        }
    }

    for path in files_to_process {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        let path_str = path.to_string_lossy().into_owned();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Временные/служебные файлы Office и прочие пропускаемые расширения.
        if name.starts_with("~$") {
            continue;
        }
        let kind = classify::classify(&name, &config.skip_extensions);
        if kind == Kind::Skip {
            continue;
        }
        match indexer::stream_file(
            &path,
            next_id,
            &config.skip_extensions,
            &meta,
            &containers,
            &budget,
            Some(&limiter),
        ) {
            Ok(StreamFile::Unchanged(_)) => {}
            Ok(StreamFile::Parsed { docs, container }) => {
                if let Some(info) = container {
                    let ckey = path_str.clone();
                    // Устаревшие внутренние документы изменившегося архива/почты.
                    let old_inner: Vec<String> = meta
                        .keys()
                        .filter(|k| is_container_child(k, &ckey))
                        .cloned()
                        .collect();
                    let new_paths: HashSet<String> =
                        docs.iter().map(|d| norm_path(&d.path)).collect();
                    let inner_removed: Vec<String> = old_inner
                        .into_iter()
                        .filter(|k| !new_paths.contains(&norm_path(k)))
                        .collect();
                    if !inner_removed.is_empty() {
                        let promoted = tantivy_engine::dedup_promote_removed(
                            &inner_removed,
                            &meta,
                            &mut dedup,
                            dir,
                        );
                        batch.extend(promoted);
                        for k in inner_removed {
                            if meta.remove(&k).is_some() {
                                deleted_meta.push(k.clone());
                                delete_keys.push(k);
                            }
                        }
                    }
                    containers.insert(ckey.clone(), info);
                    pending_containers.push((ckey, info));
                    containers_changed = true;
                }
                let mut parsed_docs = 0usize;
                for mut doc in docs {
                    doc.id = next_id;
                    next_id += 1;
                    let hash = tantivy_engine::document_hash(&doc);
                    let meta_entry = DocMeta::from_document(&doc, hash);
                    let new_info = DocInfo::from_document(&doc, hash);
                    let path_key = doc.path.clone();
                    let prepared =
                        tantivy_engine::dedup_prepare_document(doc, hash, &meta, &mut dedup, dir);
                    meta.insert(path_key, new_info);
                    pending_meta.push(meta_entry);
                    batch.extend(prepared);
                    parsed_docs += 1;
                }
                if parsed_docs > 0 {
                    updated_files.push(path.clone());
                }
            }
            Err(e) => {
                eprintln!("watch: ошибка разбора {path_str}: {e}");
                errors += 1;
            }
        }
    }

    let updated_docs = batch.len();
    if !batch.is_empty() {
        writer
            .upsert_owned(&mut batch)
            .map_err(|e| format!("Tantivy: {e}"))?;
    }
    if !delete_keys.is_empty() {
        writer
            .delete_keys(&delete_keys)
            .map_err(|e| format!("Tantivy: {e}"))?;
    }
    let touched = !batch.is_empty() || !delete_keys.is_empty();
    if touched {
        writer.commit().map_err(|e| format!("Tantivy: {e}"))?;
    }
    drop(writer);

    // Метаданные: операции upsert/delete в порядке применения (дозапись в
    // docs_meta.ops, с компактированием при росте), без полной перезаписи
    // docs_meta.bin на каждое удаление.
    let mut ops: Vec<storage::MetaOp> = Vec::new();
    if !deleted_meta.is_empty() {
        ops.push(storage::MetaOp::Delete(deleted_meta));
    }
    if !pending_meta.is_empty() {
        ops.push(storage::MetaOp::Upsert(pending_meta));
    }
    if !ops.is_empty() {
        storage::append_meta_ops(dir, &ops).map_err(|e| e.to_string())?;
        storage::compact_meta_if_needed(dir, &meta).map_err(|e| e.to_string())?;
    }
    if containers_changed {
        if !pending_containers.is_empty() {
            storage::append_containers(dir, &pending_containers).map_err(|e| e.to_string())?;
        }
        storage::save_containers(dir, &containers).map_err(|e| e.to_string())?;
    }
    if touched {
        storage::save_dups(dir, &meta).map_err(|e| format!("docs_dups: {e}"))?;
        let _ = storage::update_index_summary(dir, meta.len(), dir_size(&dir.join("tantivy")));
    }
    *cached = Some(CachedState {
        meta,
        containers,
        generation: storage::generation(dir),
    });

    Ok(ApplyOutcome::Applied(ChangeSummary {
        updated_files: updated_files.len(),
        updated_docs,
        removed: delete_keys.len(),
        errors,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "poiskovik_incremental_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_zip(path: &Path, entries: &[(&str, &str)]) {
        use std::io::Write as _;
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
        for (name, text) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn apply_updates_adds_deletes_and_keeps_zip_inner_docs() {
        let root = temp_dir("root");
        let index_dir = temp_dir("index");
        let roots = vec![root.to_string_lossy().into_owned()];
        let txt = root.join("a.txt");
        std::fs::write(&txt, "первый маркер").unwrap();
        let zip_path = root.join("arch.zip");
        make_zip(&zip_path, &[("inner.txt", "уникальныйзипмаркер")]);

        // Первый батч: txt + zip.
        let out =
            apply_changes(&index_dir, &roots, &[txt.clone(), zip_path.clone()], None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидался Applied")
        };
        assert_eq!(sum.updated_files, 2);
        assert_eq!(sum.updated_docs, 2);
        assert!(sum.errors == 0, "ошибки: {sum:?}");
        let meta = storage::load_docs_meta(&index_dir);
        assert_eq!(meta.len(), 2, "txt + внутренний документ zip");
        let inner_key = format!("{}!inner.txt", zip_path.to_string_lossy());
        assert!(meta.contains_key(&inner_key));
        let containers = storage::load_containers(&index_dir);
        assert!(containers.contains_key(&zip_path.to_string_lossy().into_owned()));

        // Повтор без изменений: ничего не переразбирается, zip-документ на месте.
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&zip_path), None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидался Applied")
        };
        assert_eq!(sum.updated_docs, 0, "неизменённый архив не переразбирается");
        let meta = storage::load_docs_meta(&index_dir);
        assert_eq!(meta.len(), 2);

        // Изменение txt.
        std::fs::write(&txt, "второй маркер").unwrap();
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&txt), None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидался Applied")
        };
        assert_eq!(sum.updated_files, 1);
        assert_eq!(sum.updated_docs, 1);

        // Изменение архива: старая запись inner.txt не должна дублироваться, новая — появиться.
        make_zip(
            &zip_path,
            &[
                ("inner.txt", "обновлённый маркер"),
                ("second.txt", "второй"),
            ],
        );
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&zip_path), None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидался Applied")
        };
        assert_eq!(sum.updated_docs, 2);
        let meta = storage::load_docs_meta(&index_dir);
        assert_eq!(meta.len(), 3, "txt + 2 документа архива");
        let second_key = format!("{}!second.txt", zip_path.to_string_lossy());
        assert!(meta.contains_key(&second_key));

        // Удаление txt и всего каталога с архивом.
        std::fs::remove_file(&txt).unwrap();
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&txt), None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидался Applied")
        };
        assert_eq!(sum.removed, 1);
        assert!(storage::load_docs_meta(&index_dir).len() == 2);
        let engine = tantivy_engine::TantivyEngine::open(&index_dir).expect("движок");
        assert!(
            engine
                .search("второй маркер", &crate::search::SearchOptions::default())
                .is_empty(),
            "удалённый txt не должен находиться поиском"
        );
        assert_eq!(
            engine
                .search(
                    "обновлённый маркер",
                    &crate::search::SearchOptions::default()
                )
                .len(),
            1,
            "документы архива остаются"
        );

        std::fs::remove_file(&zip_path).unwrap();
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&zip_path), None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидался Applied")
        };
        assert_eq!(sum.removed, 2);
        let meta = storage::load_docs_meta(&index_dir);
        assert!(meta.is_empty(), "после удаления архива документов нет");
        let containers = storage::load_containers(&index_dir);
        assert!(containers.is_empty());
        let engine = tantivy_engine::TantivyEngine::open(&index_dir).expect("движок");
        assert!(
            engine
                .search(
                    "обновлённый маркер",
                    &crate::search::SearchOptions::default()
                )
                .is_empty(),
            "удалённый архив не должен находиться поиском"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&index_dir);
    }

    #[test]
    fn incremental_worker_ignores_disabled_nested_root() {
        let parent = temp_dir("nested_parent");
        let child = parent.join("child");
        let index_dir = temp_dir("nested_index");
        std::fs::create_dir_all(&child).unwrap();
        let parent_file = parent.join("root.txt");
        let child_file = child.join("child.txt");
        std::fs::write(&parent_file, "родительский текст").unwrap();
        std::fs::write(&child_file, "дочерний текст").unwrap();
        let child_s = child_file.to_string_lossy().into_owned();
        // Начальное состояние: оба файла в индексе (без выключенных корней).
        let out = apply_changes(
            &index_dir,
            &[parent.to_string_lossy().into_owned()],
            &[parent_file.clone(), child_file.clone()],
            None,
        )
        .unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидалось Applied");
        };
        assert_eq!(sum.updated_docs, 2);
        let old_child_hash = storage::load_docs_meta(&index_dir)
            .get(&child_s)
            .unwrap()
            .hash;

        // Меняем оба файла, но дочерний корень выключен.
        std::fs::write(&parent_file, "родительский текст обновлён").unwrap();
        std::fs::write(&child_file, "дочерний текст обновлён").unwrap();
        let mut worker = IncrementalWorker::new_with_disabled(
            index_dir.clone(),
            vec![parent.to_string_lossy().into_owned()],
            vec![child.to_string_lossy().into_owned()],
        );
        let out = worker
            .apply(&[parent_file.clone(), child_file.clone()], None)
            .unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидалось Applied");
        };
        assert_eq!(sum.updated_files, 1);
        let meta = storage::load_docs_meta(&index_dir);
        assert_eq!(
            meta.get(&child_s).unwrap().hash,
            old_child_hash,
            "выключенный вложенный корень не обновляется"
        );
        assert_eq!(meta.len(), 2);

        // Удаление выключенного файла не убирает его из индекса.
        std::fs::remove_file(&child_file).unwrap();
        let out = worker.apply(&[child_file], None).unwrap();
        let ApplyOutcome::Applied(sum) = out else {
            panic!("ожидалось Applied");
        };
        assert_eq!(sum.removed, 0);
        assert!(storage::load_docs_meta(&index_dir).contains_key(&child_s));
        let _ = std::fs::remove_dir_all(&parent);
        let _ = std::fs::remove_dir_all(&index_dir);
    }

    #[test]
    fn v3_incremental_duplicate_update_and_delete_promotes_canonical() {
        let root = temp_dir("v3root");
        let index_dir = temp_dir("v3index");
        let roots = vec![root.to_string_lossy().into_owned()];
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, "v3olddupmakr общий контент").unwrap();
        std::fs::write(&b, "v3olddupmakr общий контент").unwrap();

        let out = apply_changes(&index_dir, &roots, &[a.clone(), b.clone()], None).unwrap();
        assert!(matches!(out, ApplyOutcome::Applied(_)));
        let dups = storage::load_dups(&index_dir);
        assert_eq!(dups.len(), 1, "группа дубликатов в сайдкаре");
        let engine = tantivy_engine::TantivyEngine::open(&index_dir).expect("индекс");
        let hits = engine.search("v3olddupmakr", &crate::search::SearchOptions::default());
        assert_eq!(hits.len(), 1);
        assert!(hits[0].copies >= 2, "обе копии сгруппированы: {hits:?}");
        drop(engine);

        // Меняем канонический a.txt: b.txt должен стать новым каноном
        // старой группы с прежним content из индекса (без перечитывания b.txt).
        std::fs::write(&a, "v3newdupmakr новый контент").unwrap();
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&a), None).unwrap();
        assert!(matches!(out, ApplyOutcome::Applied(_)));
        let engine = tantivy_engine::TantivyEngine::open(&index_dir).expect("индекс");
        let old_hits = engine.search("v3olddupmakr", &crate::search::SearchOptions::default());
        assert!(
            old_hits.iter().any(|h| h.path.ends_with("b.txt")),
            "старый контент остался у b.txt: {old_hits:?}"
        );
        assert!(
            !old_hits.iter().any(|h| h.path.ends_with("a.txt")),
            "a.txt больше не содержит старый контент"
        );
        let new_hits = engine.search("v3newdupmakr", &crate::search::SearchOptions::default());
        assert!(new_hits.iter().any(|h| h.path.ends_with("a.txt")));
        assert!(!new_hits.iter().any(|h| h.path.ends_with("b.txt")));
        drop(engine);

        // Удаляем b.txt (канон старой группы): старый контент исчезает.
        std::fs::remove_file(&b).unwrap();
        let out = apply_changes(&index_dir, &roots, std::slice::from_ref(&b), None).unwrap();
        assert!(matches!(out, ApplyOutcome::Applied(_)));
        let engine = tantivy_engine::TantivyEngine::open(&index_dir).expect("индекс");
        assert!(
            engine
                .search("v3olddupmakr", &crate::search::SearchOptions::default())
                .is_empty()
        );
        assert!(
            engine
                .search("v3newdupmakr", &crate::search::SearchOptions::default())
                .iter()
                .any(|h| h.path.ends_with("a.txt"))
        );
        assert!(storage::load_dups(&index_dir).is_empty());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&index_dir);
    }
}
