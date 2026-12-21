//! Фоновая индексация для GUI: потоковый Tantivy-проход и legacy-ветка.

use poiskovik::core::Document;
use poiskovik::search::Index;
use poiskovik::storage;

/// Список файлов прерванного скана считаем свежим сутки.
const SCAN_LIST_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;

/// Индексирует указанные папки (тестовый путь — без автообхода каталогов Outlook).
#[cfg(test)]
pub(super) fn index_folders(
    dir: &std::path::Path,
    roots: &[String],
    progress: &poiskovik::indexer::ScanProgress,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<String, String> {
    index_folders_preserving_impl(dir, roots, &[], progress, cancel, false)
}

pub(super) fn index_folders_preserving(
    dir: &std::path::Path,
    roots: &[String],
    preserve_roots: &[String],
    progress: &poiskovik::indexer::ScanProgress,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<String, String> {
    index_folders_preserving_impl(dir, roots, preserve_roots, progress, cancel, true)
}

fn index_folders_preserving_impl(
    dir: &std::path::Path,
    roots: &[String],
    preserve_roots: &[String],
    progress: &poiskovik::indexer::ScanProgress,
    cancel: &std::sync::atomic::AtomicBool,
    include_outlook: bool,
) -> Result<String, String> {
    // По умолчанию — потоковая индексация в Tantivy: в памяти только метаданные,
    // без накопления текстов миллионов документов (иначе на 5 млн файлов
    // процесс разрастался до десятков гигабайт и останавливался).
    if poiskovik::search::tantivy_engine::enabled() {
        let summary = if include_outlook {
            poiskovik::indexer::streaming::index_folders_streaming_preserving_with_outlook(
                dir,
                roots,
                preserve_roots,
                progress,
                cancel,
            )?
        } else {
            poiskovik::indexer::streaming::index_folders_streaming_preserving(
                dir,
                roots,
                preserve_roots,
                progress,
                cancel,
            )?
        };
        return Ok(summary.message());
    }
    use poiskovik::indexer::{self, ScanConfig};

    // Межпроцессная блокировка: watch/CLI index не должны писаться параллельно.
    let _lock = storage::IndexLock::try_acquire(dir)
        .map_err(|e| format!("не удалось заблокировать индекс: {e}"))?
        .ok_or("индекс занят другим процессом (index/watch)")?;

    let paths: Vec<std::path::PathBuf> = roots.iter().map(std::path::PathBuf::from).collect();
    let config = ScanConfig::with_defaults(paths);
    let previous = match storage::load_outcome(dir) {
        storage::LoadOutcome::Loaded(docs) => docs,
        storage::LoadOutcome::Missing => Vec::new(),
        storage::LoadOutcome::Corrupt(msg) => {
            return Err(format!("индекс повреждён: {msg}"));
        }
    };

    // Обход дерева — самая долгая часть на сетевом диске. Список прерванного скана
    // сохраняем, чтобы следующий запуск не начинал обход с нуля.
    let mut files = match storage::load_scan_list(dir, roots, SCAN_LIST_MAX_AGE_MS) {
        Some(files) => {
            poiskovik::mem::debug(&format!(
                "gui: список скана из кэша, {} файлов",
                files.len()
            ));
            files
        }
        None => {
            let crawl = indexer::crawl_candidates(&config, progress, Some(cancel));
            if crawl.cancelled {
                return Ok(
                    "Индексация остановлена: обход папок не завершён, индекс не изменён"
                        .to_string(),
                );
            }
            if let Err(e) = storage::save_scan_list(dir, roots, &crawl.files) {
                eprintln!("не удалось сохранить список файлов скана: {e}");
            }
            crawl.files
        }
    };
    // Выключенные корни (в том числе вложенные в активные) не пересканируем.
    if !preserve_roots.is_empty() {
        files.retain(|p| {
            let text = p.to_string_lossy();
            !storage::path_is_preserved(&text, roots, preserve_roots)
        });
    }

    // Разбор: каждый готовый кусок сразу дописываем в журнал. Полный index.bin
    // на каждом шаге переписывать нельзя — на 5 млн файлов это гигабайты, и
    // сохранение начинает занимать больше времени, чем сам разбор.
    let mut appended = 0usize;
    let report = indexer::scan_incremental_list(
        &config,
        files,
        &previous,
        progress,
        Some(cancel),
        &mut |batch| {
            match storage::append_documents(dir, batch) {
                Ok(()) => appended += batch.len(),
                Err(e) => eprintln!("не удалось записать журнал скана: {e}"),
            }
            true
        },
    );

    let reused = report.reused;
    if report.cancelled {
        // Журнал уже на диске: следующий запуск продолжит с этого места,
        // ничего перезаписывать не нужно.
        return Ok(format!(
            "Индексация приостановлена, в журнал добавлено {appended} документов · переиспользовано {reused}"
        ));
    }
    // Выключенные из обновления папки: оставляем их документы из прошлого индекса.
    let preserved: Vec<Document> = if preserve_roots.is_empty() {
        Vec::new()
    } else {
        previous
            .iter()
            .filter(|doc| storage::path_is_preserved(&doc.path, roots, preserve_roots))
            .cloned()
            .collect()
    };
    let mut documents = storage::merge_scanned(report.documents, previous);
    if !preserved.is_empty() {
        let existing: std::collections::HashSet<String> =
            documents.iter().map(|d| d.path.clone()).collect();
        documents.extend(
            preserved
                .into_iter()
                .filter(|d| !existing.contains(&d.path)),
        );
        for (id, doc) in documents.iter_mut().enumerate() {
            doc.id = id as u64;
        }
    }
    poiskovik::mem::debug("gui: после merge");
    storage::save(dir, &documents).map_err(|e| format!("не удалось сохранить индекс: {e}"))?;
    poiskovik::mem::debug("gui: после save(index.bin)");
    let total_docs = documents.len();
    if !poiskovik::search::tantivy_engine::enabled() {
        let snapshot = Index::build(documents);
        poiskovik::mem::debug("gui: после Index::build");
        storage::save_index(dir, &snapshot)
            .map_err(|e| format!("не удалось сохранить снимок: {e}"))?;
        poiskovik::mem::debug("gui: после save_index(postings.bin)");
    }
    // Проход завершён: список файлов больше не нужен, следующий скан обойдёт заново.
    storage::clear_scan_list(dir);
    let mut msg = format!("Индекс: {total_docs} документов (готово), переиспользовано {reused}");
    if report.content_budget_exhausted {
        msg.push_str(&format!(
            " · бюджет текста исчерпан ({} МБ): часть файлов только по имени \
             (GDESKTOP_CONTENT_BUDGET_MB)",
            poiskovik::indexer::default_content_budget() / (1024 * 1024)
        ));
    }
    if report.documents_capped {
        msg.push_str(&format!(
            " · достигнут лимит документов {} (GDESKTOP_MAX_DOCUMENTS)",
            poiskovik::indexer::default_max_documents()
        ));
    }
    Ok(msg)
}
