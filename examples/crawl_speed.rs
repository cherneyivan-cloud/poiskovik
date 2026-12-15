//! Скорость обхода каталога: сколько файлов в секунду находит `crawl`.
//!
//! ```text
//! cargo run --release --example crawl_speed -- "N:\\1 Текущие объекты" 60
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use poiskovik::indexer::crawl::{CrawlOptions, collect_files_controlled};

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let secs: u64 = args
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
        .max(1);

    let cancel = Arc::new(AtomicBool::new(false));
    let found = Arc::new(AtomicU64::new(0));
    let started = Instant::now();

    {
        let cancel = Arc::clone(&cancel);
        let found = Arc::clone(&found);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            cancel.store(true, Ordering::Relaxed);
            eprintln!(
                "остановлено через {:?}: найдено {} файлов ({:.0}/с)",
                started.elapsed(),
                found.load(Ordering::Relaxed),
                found.load(Ordering::Relaxed) as f64 / started.elapsed().as_secs_f64()
            );
        });
    }

    let bump_found = Arc::clone(&found);
    let bump = move || {
        bump_found.fetch_add(1, Ordering::Relaxed);
    };
    let opts = CrawlOptions::default();
    let (files, truncated, cancelled) =
        collect_files_controlled(&[root], &opts, usize::MAX, Some(&bump), Some(&cancel));
    let elapsed = started.elapsed();
    println!(
        "файлов: {} (передано в памяти: {}), лимит: {}, отменено: {}, время: {:?}, {:.0} файлов/с",
        found.load(Ordering::Relaxed),
        files.len(),
        truncated,
        cancelled,
        elapsed,
        found.load(Ordering::Relaxed) as f64 / elapsed.as_secs_f64()
    );
}
