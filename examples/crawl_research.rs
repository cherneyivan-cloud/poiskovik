//! Исследование скорости обхода папок: текущий `collect_files_controlled` против
//! параллельной очереди каталогов (work-stealing) и Win32 `FindFirstFileExW`
//! (`FindExInfoBasic`/`FIND_FIRST_EX_LARGE_FETCH`).
//!
//! ```text
//! cargo run --release --example crawl_research -- <root> <variant> [threads]
//! variant: baseline | queue_std | seq_ffi | queue_ffi | queue_ffi_basic | queue_ffi_std
//! ```

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use poiskovik::indexer::DEFAULT_SKIP_DIRS;
use poiskovik::indexer::crawl::{CrawlOptions, collect_files_controlled};

fn is_skipped(name: &str, skip: &[String]) -> bool {
    skip.iter().any(|s| s.eq_ignore_ascii_case(name))
}

#[derive(Clone, Copy)]
enum FfiMode {
    BasicLarge,
    Basic,
    Standard,
}

fn read_dir_std(dir: &Path, skip: &[String]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (files, dirs);
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            let name_ok = entry
                .file_name()
                .to_str()
                .map(|n| !is_skipped(n, skip))
                .unwrap_or(false);
            if name_ok {
                dirs.push(entry.path());
            }
        } else if ft.is_file() {
            files.push(entry.path());
        }
    }
    (files, dirs)
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    #[repr(C)]
    struct FileTime {
        lo: u32,
        hi: u32,
    }

    #[repr(C)]
    struct Win32FindDataW {
        attrs: u32,
        creation: FileTime,
        access: FileTime,
        write: FileTime,
        size_high: u32,
        size_low: u32,
        reserved0: u32,
        reserved1: u32,
        file_name: [u16; 260],
        alt_name: [u16; 14],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FindFirstFileExW(
            file_name: *const u16,
            info_level: i32,
            find_data: *mut Win32FindDataW,
            search_op: i32,
            search_filter: *const std::ffi::c_void,
            flags: u32,
        ) -> *mut std::ffi::c_void;
        fn FindNextFileW(handle: *mut std::ffi::c_void, find_data: *mut Win32FindDataW) -> i32;
        fn FindClose(handle: *mut std::ffi::c_void) -> i32;
    }

    const INVALID_HANDLE_VALUE: isize = -1;
    const ATTR_DIRECTORY: u32 = 0x10;
    const ATTR_REPARSE_POINT: u32 = 0x400;
    const FIND_FIRST_EX_LARGE_FETCH: u32 = 0x2;

    pub fn read_dir_ffi(
        dir: &Path,
        skip: &[String],
        mode: FfiMode,
        strip_reparse: bool,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        let mut pattern: Vec<u16> = dir.as_os_str().encode_wide().collect();
        if !pattern
            .last()
            .is_some_and(|c| *c == b'\\' as u16 || *c == b'/' as u16)
        {
            pattern.push(b'\\' as u16);
        }
        pattern.push(b'*' as u16);
        pattern.push(0);
        let (info_level, flags) = match mode {
            FfiMode::BasicLarge => (1, FIND_FIRST_EX_LARGE_FETCH),
            FfiMode::Basic => (1, 0),
            FfiMode::Standard => (0, 0),
        };
        let mut data: Win32FindDataW = unsafe { std::mem::zeroed() };
        let handle = unsafe {
            FindFirstFileExW(
                pattern.as_ptr(),
                info_level,
                &mut data,
                0,
                std::ptr::null(),
                flags,
            )
        };
        if handle as isize == INVALID_HANDLE_VALUE {
            return (files, dirs);
        }
        loop {
            let len = data
                .file_name
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(data.file_name.len());
            if len > 0 {
                let name = OsString::from_wide(&data.file_name[..len]);
                if name != "." && name != ".." {
                    let path = dir.join(&name);
                    let attrs = data.attrs;
                    let reparse = (attrs & ATTR_REPARSE_POINT) != 0;
                    if (attrs & ATTR_DIRECTORY) != 0 {
                        let skip_ok = name.to_str().map(|n| !is_skipped(n, skip)).unwrap_or(false);
                        if skip_ok && !(strip_reparse && reparse) {
                            dirs.push(path);
                        }
                    } else if !(strip_reparse && reparse) {
                        files.push(path);
                    }
                }
            }
            let more = unsafe { FindNextFileW(handle, &mut data) };
            if more == 0 {
                break;
            }
        }
        unsafe {
            FindClose(handle);
        }
        (files, dirs)
    }
}

enum Reader {
    Std,
    Ffi(FfiMode),
}

struct QState {
    queue: VecDeque<PathBuf>,
    active: usize,
}

fn queue_parallel(root: &Path, skip: &[String], threads: usize, reader: Reader) -> Vec<PathBuf> {
    let state = Mutex::new(QState {
        queue: VecDeque::from([root.to_path_buf()]),
        active: 0,
    });
    let cv = Condvar::new();
    let done = Mutex::new(Vec::<PathBuf>::new());
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            let state = &state;
            let cv = &cv;
            let done = &done;
            let reader = &reader;
            scope.spawn(move || {
                let mut local: Vec<PathBuf> = Vec::new();
                loop {
                    let dir = {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(d) = st.queue.pop_back() {
                                st.active += 1;
                                break Some(d);
                            }
                            if st.active == 0 {
                                break None;
                            }
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(dir) = dir else { break };
                    let (files, dirs) = match reader {
                        Reader::Std => read_dir_std(&dir, skip),
                        #[cfg(windows)]
                        Reader::Ffi(mode) => win::read_dir_ffi(&dir, skip, *mode, true),
                        #[cfg(not(windows))]
                        Reader::Ffi(_) => read_dir_std(&dir, skip),
                    };
                    local.extend(files);
                    {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        for d in dirs {
                            st.queue.push_back(d);
                        }
                        st.active = st.active.saturating_sub(1);
                        cv.notify_all();
                    }
                }
                if !local.is_empty() {
                    done.lock().unwrap_or_else(|e| e.into_inner()).extend(local);
                }
            });
        }
    });
    let mut files = done.into_inner().unwrap_or_else(|e| e.into_inner());
    files.sort();
    files
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("нужен корень"));
    let variant = args.next().unwrap_or_else(|| "baseline".to_string());
    let threads: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(8);
    let skip: Vec<String> = DEFAULT_SKIP_DIRS.iter().map(|s| s.to_string()).collect();
    let opts = CrawlOptions {
        skip_dirs: skip.clone(),
    };
    let t = Instant::now();
    let (files, reader_name) = match variant.as_str() {
        "baseline" => {
            let (f, _, _) = collect_files_controlled(
                std::slice::from_ref(&root),
                &opts,
                usize::MAX,
                None,
                None,
            );
            (f, "baseline".to_string())
        }
        "queue_std" => (
            queue_parallel(&root, &skip, threads, Reader::Std),
            format!("queue_std/{threads}"),
        ),
        "seq_ffi" => (
            queue_parallel(&root, &skip, 1, Reader::Ffi(FfiMode::BasicLarge)),
            "seq_ffi".to_string(),
        ),
        "queue_ffi" => (
            queue_parallel(&root, &skip, threads, Reader::Ffi(FfiMode::BasicLarge)),
            format!("queue_ffi/{threads}"),
        ),
        "queue_ffi_basic" => (
            queue_parallel(&root, &skip, threads, Reader::Ffi(FfiMode::Basic)),
            format!("queue_ffi_basic/{threads}"),
        ),
        "queue_ffi_std" => (
            queue_parallel(&root, &skip, threads, Reader::Ffi(FfiMode::Standard)),
            format!("queue_ffi_std/{threads}"),
        ),
        other => panic!("неизвестный вариант: {other}"),
    };
    let secs = t.elapsed().as_secs_f64();
    println!(
        "{reader_name} files={} time={:.3}s rate={:.0} f/s",
        files.len(),
        secs,
        files.len() as f64 / secs.max(0.001)
    );
}
