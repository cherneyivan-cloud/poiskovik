//! Фоновый вотчер изменений файлов для GUI (`notify` + debounce).

use eframe::egui;

use super::Job;

/// Управление фоновым потоком вотчера: снятие флага останавливает его.
pub(super) struct WatcherHandle {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Запускает поток вотчера для `roots` и возвращает управление им.
pub(super) fn spawn(
    roots: Vec<String>,
    disabled_roots: Vec<String>,
    index_dir: std::path::PathBuf,
    tx: std::sync::mpsc::Sender<Job>,
    egui_ctx: egui::Context,
) -> WatcherHandle {
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = std::sync::Arc::clone(&stop);
    std::thread::spawn(move || {
        watcher_thread(roots, disabled_roots, index_dir, tx, egui_ctx, stop_thread);
    });
    WatcherHandle { stop }
}

fn is_ignored_watch_path(path: &std::path::Path, index_dir: &std::path::Path) -> bool {
    if path.starts_with(index_dir) {
        return true;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.starts_with("~$")
        || name.ends_with(".tmp")
        || name.ends_with(".temp")
        || name.ends_with(".crdownload")
        || name.ends_with(".part")
}

/// Фоновый поток вотчера: `notify` → debounce 400 мс → `IncrementalWorker::apply`
/// → `Job::IndexUpdated` (GUI перечитывает движок и обновляет выдачу).
pub(super) fn watcher_thread(
    roots: Vec<String>,
    disabled_roots: Vec<String>,
    index_dir: std::path::PathBuf,
    tx: std::sync::mpsc::Sender<Job>,
    egui_ctx: egui::Context,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use notify::Watcher as _;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    // Повторно добавленный путь не должен вешать второй watcher на тот же корень.
    let roots = poiskovik::storage::dedupe_roots(&roots);
    let disabled_roots = poiskovik::storage::dedupe_roots(&disabled_roots);

    let (ev_tx, ev_rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = match notify::recommended_watcher(move |res| {
        let _ = ev_tx.send(res);
    }) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("watch: не удалось создать watcher: {e}");
            return;
        }
    };
    for root in &roots {
        if let Err(e) = watcher.watch(std::path::Path::new(root), notify::RecursiveMode::Recursive)
        {
            eprintln!("watch: не удалось следить за {root}: {e}");
        }
    }
    for dir in poiskovik::indexer::pst::outlook_watch_dirs() {
        if let Err(e) = watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
            eprintln!("watch: не удалось следить за {}: {e}", dir.display());
        }
    }
    let mut worker = poiskovik::indexer::incremental::IncrementalWorker::new_with_disabled(
        index_dir.clone(),
        roots.clone(),
        disabled_roots.clone(),
    );
    let debounce = Duration::from_millis(400);
    let mut pending: std::collections::BTreeSet<std::path::PathBuf> =
        std::collections::BTreeSet::new();
    let mut deadline: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let wait = match deadline {
            Some(d) => d
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250)),
            None => Duration::from_millis(250),
        };
        match ev_rx.recv_timeout(wait) {
            Ok(Ok(event)) => {
                let mut added = false;
                for path in event.paths {
                    if is_ignored_watch_path(&path, &index_dir) {
                        continue;
                    }
                    if poiskovik::storage::path_is_preserved(
                        &path.to_string_lossy(),
                        &roots,
                        &disabled_roots,
                    ) {
                        continue;
                    }
                    pending.insert(path);
                    added = true;
                }
                if added {
                    deadline = Some(Instant::now() + debounce);
                }
            }
            Ok(Err(e)) => eprintln!("watch: ошибка watcher: {e}"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    deadline = None;
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let paths: Vec<std::path::PathBuf> =
                        std::mem::take(&mut pending).into_iter().collect();
                    if paths.is_empty() {
                        continue;
                    }
                    match worker.apply(&paths, Some(&stop)) {
                        Ok(poiskovik::indexer::incremental::ApplyOutcome::Applied(sum)) => {
                            if sum.updated_docs > 0 || sum.removed > 0 || sum.errors > 0 {
                                let msg = format!(
                                    "Индекс обновлён: файлов {} · документов {} · удалено {}",
                                    sum.updated_files, sum.updated_docs, sum.removed
                                );
                                let _ = tx.send(Job::IndexUpdated(msg));
                                egui_ctx.request_repaint();
                            }
                        }
                        Ok(poiskovik::indexer::incremental::ApplyOutcome::Busy) => {
                            // Идёт полный проход — он и учтёт изменения.
                        }
                        Err(e) => {
                            let _ = tx.send(Job::Status(format!("Ошибка обновления индекса: {e}")));
                            egui_ctx.request_repaint();
                        }
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}
