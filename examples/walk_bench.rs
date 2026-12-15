//! Скорость параллельного обхода каталога (walkdir в несколько потоков).
//!
//! ```text
//! cargo run --release --example walk_bench -- "N:\\путь" 4 30
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use walkdir::WalkDir;

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let threads: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(4);
    let secs: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(30);

    // Работа — верхние подкаталоги корня (грубая модель: каждый поток берёт свой).
    let mut units: Vec<PathBuf> = std::fs::read_dir(&root)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    units.sort();
    if units.is_empty() {
        units.push(root.clone());
    }
    let units = Arc::new(units);
    let next = Arc::new(AtomicUsize::new(0));
    let found = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();

    {
        let stop = Arc::clone(&stop);
        let found = Arc::clone(&found);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            stop.store(true, Ordering::Relaxed);
            let n = found.load(Ordering::Relaxed);
            eprintln!(
                "остановлено через {:?}: найдено {n} ({:.0}/с)",
                started.elapsed(),
                n as f64 / started.elapsed().as_secs_f64()
            );
        });
    }

    let mut handles = Vec::new();
    for _ in 0..threads {
        let units = Arc::clone(&units);
        let next = Arc::clone(&next);
        let found = Arc::clone(&found);
        let stop = Arc::clone(&stop);
        handles.push(std::thread::spawn(move || {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(unit) = units.get(i) else { break };
                for entry in WalkDir::new(unit).follow_links(false) {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(entry) = entry
                        && entry.file_type().is_file()
                    {
                        found.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    let elapsed = started.elapsed();
    let n = found.load(Ordering::Relaxed);
    println!(
        "потоков: {threads:2} · найдено {n} · {:.0} файлов/с · {:.2?}",
        n as f64 / elapsed.as_secs_f64(),
        elapsed
    );
}
