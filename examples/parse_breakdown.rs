//! Замер времени разбора по расширениям на корпусе (как `stream_file` в GUI).
//!
//! ```text
//! cargo run --release --example parse_breakdown -- <корпус>
//! ```

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rayon::prelude::*;

use poiskovik::indexer;
use poiskovik::storage::DocInfoMap;

fn main() {
    // Пример не реализует `--extract-dwg-worker`; разбираем DWG в процессе.
    // SAFETY: однопоточный старт до запуска рабочих потоков.
    unsafe { std::env::set_var("GDESKTOP_DWG_INPROCESS", "1") };
    let root = PathBuf::from(std::env::args().nth(1).expect("нужен корень"));
    let config = indexer::ScanConfig::with_defaults(vec![root]);
    let progress = indexer::ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let crawl = indexer::crawl_candidates(&config, &progress, Some(&cancel));
    let files = crawl.files;
    let meta = DocInfoMap::new();
    let containers = poiskovik::storage::ContainerMap::new();
    let budget = indexer::ContentBudget::new(indexer::default_content_budget());
    let limiter = indexer::HeavyLimiter::new_default();
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();

    let t = Instant::now();
    let stats: Mutex<HashMap<String, (usize, f64, usize, u64)>> = Mutex::new(HashMap::new());
    pool.install(|| {
        files.par_iter().for_each(|path| {
            let ts = Instant::now();
            let res = indexer::stream_file(
                path,
                0,
                &config.skip_extensions,
                &meta,
                &containers,
                &budget,
                Some(&limiter),
            );
            let secs = ts.elapsed().as_secs_f64();
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let mut map = stats.lock().unwrap_or_else(|e| e.into_inner());
            let entry = map.entry(ext).or_default();
            entry.0 += 1;
            entry.1 += secs;
            match res {
                Ok(indexer::StreamFile::Parsed { docs, .. }) => {
                    entry.2 += docs.len();
                    entry.3 += docs.iter().map(|d| d.content.len() as u64).sum::<u64>();
                }
                Ok(indexer::StreamFile::Unchanged(_)) => {}
                Err(_) => entry.2 += 0,
            }
        });
    });
    let wall = t.elapsed().as_secs_f64();
    let mut rows: Vec<_> = stats
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .into_iter()
        .collect();
    rows.sort_by(|a, b| {
        b.1.1
            .partial_cmp(&a.1.1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    println!("total wall {wall:.3}s, files {}", files.len());
    for (ext, (n, secs, docs, bytes)) in rows {
        println!(
            "{ext:>6}: files={n:>4} total={secs:>7.3}s avg={:>6.1}ms docs={docs} textMB={:.1} (cpu-sum across threads)",
            secs * 1000.0 / n.max(1) as f64,
            bytes as f64 / 1048576.0
        );
    }
}
