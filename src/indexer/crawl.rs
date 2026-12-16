//! Обход дерева каталогов.
//!
//! Защита от циклов — симлинки не разворачиваются (`follow_links(false)`).
//! Исключаемые каталоги — `docs/oracle.md` раздел 2.2 + системные (target, .git).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};

/// Опции обхода.
#[derive(Debug, Clone, Default)]
pub struct CrawlOptions {
    /// Имена каталогов (без пути), которые пропускаются целиком.
    pub skip_dirs: Vec<String>,
}

/// Является ли имя каталога исключаемым (без учёта регистра).
fn is_skipped_dir(name: &str, skip_dirs: &[String]) -> bool {
    skip_dirs.iter().any(|s| s.eq_ignore_ascii_case(name))
}

/// Рекурсивно собирает обычные файлы (без симлинков) из корней в детерминированном порядке.
///
/// Вложенные корни схлопываются: если задан `C:\` и `C:\Users\me`, второй не обходится
/// (он и так внутри первого) — в настройках могут быть оба, лишней работы не будет.
pub fn collect_files(roots: &[PathBuf], opts: &CrawlOptions) -> Vec<PathBuf> {
    collect_files_limited(roots, opts, usize::MAX).0
}

/// Как [`collect_files`], но прекращает обход после `max` файлов.
///
/// Возвращает `(файлы, обход_прерван)`. Ограничение на лету важно для индексации всего
/// диска: список из миллионов путей сам по себе занимает гигабайты.
pub fn collect_files_limited(
    roots: &[PathBuf],
    opts: &CrawlOptions,
    max: usize,
) -> (Vec<PathBuf>, bool) {
    let (files, truncated, _) = collect_files_controlled(roots, opts, max, None, None);
    (files, truncated)
}

/// Обход с дополнительным контролем: счётчик найденных файлов и флаг отмены.
///
/// `discovered` вызывается на каждый найденный файл (прогресс во время долгого обхода
/// сетевой папки), `cancel` проверяется на каждом шаге — обход прекращается сразу.
/// Возвращает `(файлы, обход_прерван_лимитом, отменено)`.
/// Скрытые системные объекты Windows (например, `pagefile.sys`, `System Volume
/// Information`, `$Recycle.Bin`) помечены одновременно Hidden и System.
#[cfg(windows)]
fn is_windows_system_entry(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    entry
        .metadata()
        .map(|meta| {
            let attrs = meta.file_attributes();
            attrs & FILE_ATTRIBUTE_HIDDEN != 0 && attrs & FILE_ATTRIBUTE_SYSTEM != 0
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn is_windows_system_entry(_entry: &std::fs::DirEntry) -> bool {
    false
}

pub fn collect_files_controlled(
    roots: &[PathBuf],
    opts: &CrawlOptions,
    max: usize,
    discovered: Option<&(dyn Fn() + Sync)>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> (Vec<PathBuf>, bool, bool) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let cancelled = || cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
    let roots = dedupe_nested_roots(roots);

    let found = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let truncated = AtomicBool::new(false);
    let collected: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let threads = crawl_thread_count(&roots);

    // Явная разделяемая очередь всех каталогов (без рекурсии и без привязки
    // к верхним подкаталогам): на SMB один поток ждёт round-trip каталога,
    // поэтому рабочие потоки забирают следующие каталоги из общей очереди.
    // Замер: 16–32 потока ускоряют обход сетевых корней в 3,8–5,8×.
    struct QueueState {
        queue: VecDeque<PathBuf>,
        active: usize,
    }
    let state: Mutex<QueueState> = Mutex::new(QueueState {
        queue: roots.into_iter().collect(),
        active: 0,
    });
    let cv = Condvar::new();

    let process_dir = |dir: &Path, local: &mut Vec<PathBuf>, subdirs: &mut Vec<PathBuf>| -> bool {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return true;
        };
        for entry in read_dir.flatten() {
            if stop.load(Ordering::Relaxed) || cancelled() {
                return false;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // follow_links(false): ссылки/точки монтирования не разворачиваем.
            if file_type.is_symlink() || is_windows_system_entry(&entry) {
                continue;
            }
            if file_type.is_dir() {
                let skipped = entry
                    .file_name()
                    .to_str()
                    .map(|name| is_skipped_dir(name, &opts.skip_dirs))
                    .unwrap_or(false);
                if !skipped {
                    subdirs.push(entry.path());
                }
            } else if file_type.is_file() {
                local.push(entry.path());
                if found.fetch_add(1, Ordering::Relaxed) + 1 >= max as u64 {
                    truncated.store(true, Ordering::Relaxed);
                    stop.store(true, Ordering::Relaxed);
                    return false;
                }
                if let Some(bump) = discovered {
                    bump();
                }
            }
        }
        true
    };

    std::thread::scope(|scope| {
        let stop_ref = &stop;
        let cancelled_ref = &cancelled;
        for _ in 0..threads {
            let state = &state;
            let cv = &cv;
            let collected = &collected;
            let process_dir = &process_dir;
            scope.spawn(move || {
                let mut local: Vec<PathBuf> = Vec::new();
                let mut subdirs: Vec<PathBuf> = Vec::new();
                loop {
                    let dir = {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if stop_ref.load(Ordering::Relaxed) || cancelled_ref() {
                                break None;
                            }
                            if let Some(dir) = st.queue.pop_back() {
                                st.active += 1;
                                break Some(dir);
                            }
                            if st.active == 0 {
                                break None;
                            }
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(dir) = dir else { break };
                    let ok = process_dir(&dir, &mut local, &mut subdirs);
                    {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        for sub in subdirs.drain(..) {
                            st.queue.push_back(sub);
                        }
                        st.active = st.active.saturating_sub(1);
                        cv.notify_all();
                    }
                    if !ok {
                        break;
                    }
                }
                if !local.is_empty() {
                    collected
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .extend(local);
                }
            });
        }
    });

    let mut files = collected.into_inner().unwrap_or_else(|e| e.into_inner());
    if cancelled() {
        return (Vec::new(), false, true);
    }
    files.sort();
    files.dedup();
    if files.len() > max {
        files.truncate(max);
        truncated.store(true, Ordering::Relaxed);
    }
    (files, truncated.load(Ordering::Relaxed), false)
}

/// Число потоков обхода: для сетевых/удалённых корней 8–32 (SMB упирается в
/// задержку round-trip каталога), для локальных дисков — умеренно, чтобы
/// не создавать лишнюю нагрузку на планировщик. Переопределяется
/// `GDESKTOP_CRAWL_THREADS`.
fn crawl_thread_count(roots: &[PathBuf]) -> usize {
    if let Some(n) = std::env::var("GDESKTOP_CRAWL_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
    {
        return n.min(128);
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(1);
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        const DRIVE_REMOTE: u32 = 4;
        let remote = roots.iter().any(|root| {
            let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: wide — валидная NUL-терминированная UTF-16 строка на время вызова.
            (unsafe { GetDriveTypeW(wide.as_ptr()) }) == DRIVE_REMOTE
        });
        if remote {
            return (cores * 2).clamp(8, 32);
        }
    }
    cores.min(8)
}

/// Корни сканирования без дубликатов и вложенных путей.
///
/// Нормализует регистр/разделители/хвостовые слэши (на Windows пути
/// сравниваются без учёта регистра) и схлопывает вложенные корни: если
/// сканируется `C:\`, то `C:\Users\me` повторно в обход не попадает.
fn dedupe_nested_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    use crate::storage;

    let normalized: Vec<(PathBuf, String)> = roots
        .iter()
        .filter_map(|root| {
            let norm = storage::normalize_root_path(&root.to_string_lossy());
            if norm.is_empty() {
                return None;
            }
            let key = if cfg!(windows) {
                norm.to_lowercase()
            } else {
                norm.clone()
            };
            Some((PathBuf::from(norm), key))
        })
        .collect();
    let keys: std::collections::HashSet<&str> =
        normalized.iter().map(|(_, key)| key.as_str()).collect();
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(normalized.len());
    for (path, key) in &normalized {
        if !seen.insert(key.as_str()) {
            continue;
        }
        let mut nested = false;
        let bytes = key.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b != sep as u8 {
                continue;
            }
            // Родитель без хвостового разделителя: `c:\docs` для `c:\docs\file`.
            if i > 0 && keys.contains(&key[..i]) {
                nested = true;
                break;
            }
            // Корень с разделителем (`c:\`, `/`) для любого вложенного пути.
            if i + 1 < key.len() && keys.contains(&key[..=i]) {
                nested = true;
                break;
            }
        }
        if !nested {
            out.push(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_dirs_case_insensitive() {
        assert!(is_skipped_dir("AppData", &["appdata".to_string()]));
        assert!(is_skipped_dir("node_modules", &["node_modules".into()]));
        assert!(!is_skipped_dir("src", &["node_modules".into()]));
    }

    #[test]
    fn nested_roots_are_collapsed() {
        let roots = vec![
            PathBuf::from("C:\\"),
            PathBuf::from("C:\\Users\\me"),
            PathBuf::from("D:\\Docs"),
        ];
        let kept = dedupe_nested_roots(&roots);
        assert_eq!(kept, vec![PathBuf::from("C:\\"), PathBuf::from("D:\\Docs")]);
    }

    #[test]
    fn duplicate_and_nested_roots_are_scanned_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let base =
            std::env::temp_dir().join(format!("poiskovik_crawl_dedupe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), "b").unwrap();
        let sub = root.join("sub");
        let r = root.to_string_lossy().into_owned();

        let opts = CrawlOptions::default();
        let (single, _, _) =
            collect_files_controlled(std::slice::from_ref(&root), &opts, usize::MAX, None, None);
        assert_eq!(single.len(), 2);

        let mut roots: Vec<PathBuf> = vec![
            sub.clone(),
            root.clone(),
            PathBuf::from(format!("{r}\\")),
            PathBuf::from(&r),
        ];
        #[cfg(windows)]
        {
            roots.push(PathBuf::from(r.to_uppercase()));
            roots.push(PathBuf::from(r.replace('\\', "/")));
        }
        let found = AtomicUsize::new(0);
        let bump = || {
            found.fetch_add(1, Ordering::Relaxed);
        };
        let (files, _, cancelled) =
            collect_files_controlled(&roots, &opts, usize::MAX, Some(&bump), None);
        assert!(!cancelled);
        assert_eq!(
            found.load(Ordering::Relaxed),
            2,
            "дубликаты и вложенные корни не должны обходиться повторно"
        );
        assert_eq!(
            files, single,
            "набор файлов должен совпасть с одиночным корнем"
        );
        assert!(
            !files
                .iter()
                .any(|p| p.ends_with("b.txt") && p.starts_with(&sub) && !p.starts_with(&root)),
            "вложенный корень не должен давать отдельные пути"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parallel_queue_skips_dirs_and_keeps_root_files() {
        let base =
            std::env::temp_dir().join(format!("poiskovik_crawl_queue_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        for dir in ["", "sub", "sub/deep", "skipme", "sub/skipme"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "a.txt",
            "sub/b.txt",
            "sub/deep/d.txt",
            "skipme/c.txt",
            "sub/skipme/e.txt",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let opts = CrawlOptions {
            skip_dirs: vec!["skipme".to_string()],
        };
        let (files, truncated, cancelled) =
            collect_files_controlled(std::slice::from_ref(&root), &opts, usize::MAX, None, None);
        assert!(!truncated && !cancelled);
        let rel: Vec<String> = files
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(rel, vec!["a.txt", "sub/b.txt", "sub/deep/d.txt"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_files_and_dirs_are_skipped() {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
        };
        fn set_attrs(path: &std::path::Path, attrs: u32) {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: wide — валидная NUL-терминированная строка пути.
            let ok = unsafe { SetFileAttributesW(wide.as_ptr(), attrs) };
            assert_ne!(ok, 0, "SetFileAttributesW для {}", path.display());
        }
        let base = std::env::temp_dir().join(format!(
            "poiskovik_crawl_system_attrs_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let sys_dir = base.join("System Volume Information");
        std::fs::create_dir_all(&sys_dir).unwrap();
        std::fs::write(base.join("a.txt"), "x").unwrap();
        let pagefile = base.join("pagefile.sys");
        std::fs::write(&pagefile, "x").unwrap();
        std::fs::write(sys_dir.join("hidden.txt"), "x").unwrap();
        let sys_attrs = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
        set_attrs(&pagefile, sys_attrs);
        set_attrs(&sys_dir, sys_attrs);
        let (files, _, _) = collect_files_controlled(
            std::slice::from_ref(&base),
            &CrawlOptions::default(),
            usize::MAX,
            None,
            None,
        );
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.txt".to_string()]);
        set_attrs(&pagefile, FILE_ATTRIBUTE_NORMAL);
        set_attrs(&sys_dir, FILE_ATTRIBUTE_NORMAL);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parallel_queue_honours_cancel_max_and_discovered() {
        let base =
            std::env::temp_dir().join(format!("poiskovik_crawl_ctrl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for i in 0..8 {
            std::fs::write(base.join(format!("f{i}.txt")), "x").unwrap();
        }
        let opts = CrawlOptions::default();
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let (files, _, cancelled) = collect_files_controlled(
            std::slice::from_ref(&base),
            &opts,
            usize::MAX,
            None,
            Some(&cancel),
        );
        assert!(cancelled && files.is_empty(), "отмена должна вернуть пусто");

        let count = std::sync::atomic::AtomicUsize::new(0);
        let bump = || {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        };
        let (files, truncated, cancelled) = collect_files_controlled(
            std::slice::from_ref(&base),
            &opts,
            usize::MAX,
            Some(&bump),
            None,
        );
        assert!(!truncated && !cancelled);
        assert_eq!(files.len(), 8);
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 8);

        let (files, truncated, cancelled) =
            collect_files_controlled(std::slice::from_ref(&base), &opts, 3, None, None);
        assert!(truncated && !cancelled);
        assert_eq!(files.len(), 3);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sibling_roots_are_kept() {
        let roots = vec![PathBuf::from("C:\\a"), PathBuf::from("C:\\ab")];
        // `C:\ab` не вложен в `C:\a` — граница компонентов учитывается.
        assert_eq!(dedupe_nested_roots(&roots).len(), 2);
    }
}
