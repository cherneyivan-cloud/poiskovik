//! Скорость чтения файлов с сетевого диска при разной параллельности.
//!
//! ```text
//! cargo run --release --example read_speed -- "N:\\путь" 2000 8
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use poiskovik::indexer::crawl::{CrawlOptions, collect_files_limited};

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let sample: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(2000);
    let threads: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(8);

    let (files, _) = collect_files_limited(&[root], &CrawlOptions::default(), sample);
    let files: Vec<PathBuf> = files.into_iter().take(sample).collect();
    let total = files.len();
    if total == 0 {
        println!("нет файлов");
        return;
    }

    let next = Arc::new(AtomicUsize::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let errors = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..threads {
        let files = files.clone();
        let next = Arc::clone(&next);
        let bytes = Arc::clone(&bytes);
        let errors = Arc::clone(&errors);
        handles.push(std::thread::spawn(move || {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(path) = files.get(i) else { break };
                match std::fs::read(path) {
                    Ok(data) => {
                        bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                    }
                    Err(_) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                };
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    let elapsed = started.elapsed();
    let bytes = bytes.load(Ordering::Relaxed);
    println!(
        "потоков: {threads:2} · файлов: {total} · {:.0} файлов/с · {:.1} МБ/с · ошибок: {} · {:.2?}",
        total as f64 / elapsed.as_secs_f64(),
        bytes as f64 / elapsed.as_secs_f64() / (1024.0 * 1024.0),
        errors.load(Ordering::Relaxed),
        elapsed
    );
}
