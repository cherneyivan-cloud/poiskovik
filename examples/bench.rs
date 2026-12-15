//! Простой бенчмарк: генерирует синтетический корпус, измеряет сканирование,
//! сборку индекса и скорость запросов.
//!
//! Запуск: `cargo run --release --example bench -- 3000`
//! (аргумент — число файлов, по умолчанию 3000).

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use poiskovik::indexer::{ScanConfig, scan};
use poiskovik::search::{Index, SearchOptions};

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(3000);
    let dir: PathBuf = std::env::temp_dir().join(format!("poiskovik_bench_{}", std::process::id()));

    fs::create_dir_all(&dir).expect("создать каталог бенча");
    let words = [
        "alpha", "beta", "gamma", "delta", "search", "rust", "local", "desktop", "query", "index",
    ];

    println!("Генерация {n} файлов в {}…", dir.display());
    let t = Instant::now();
    for i in 0..n {
        let mut content = String::new();
        for k in 0..40 {
            content.push_str(words[(i + k) % words.len()]);
            content.push(' ');
        }
        if i % 10 == 0 {
            content.push_str("needle ");
        }
        fs::write(dir.join(format!("doc_{i:05}.txt")), content).expect("записать файл");
    }
    println!("  генерация:        {:?}", t.elapsed());

    let config = ScanConfig::with_defaults(vec![dir.clone()]);

    let t = Instant::now();
    let report = scan(&config);
    println!(
        "  сканирование:     {:?} ({} документов)",
        t.elapsed(),
        report.documents.len()
    );

    let t = Instant::now();
    let index = Index::build(report.documents);
    println!("  сборка индекса:   {:?}", t.elapsed());

    let queries = [
        "needle",
        "alpha",
        "rust index",
        "needle alpha",
        "\"alpha beta\"",
    ];
    let t = Instant::now();
    let mut total = 0usize;
    for q in queries {
        let qt = Instant::now();
        let hits = index.search(
            q,
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        total += hits.len();
        println!(
            "    {q:<20} {:?} ({} результатов)",
            qt.elapsed(),
            hits.len()
        );
    }
    let elapsed = t.elapsed();
    println!(
        "  {} запросов:      {:?} (сумма результатов {total})",
        queries.len(),
        elapsed
    );
    println!("  на запрос (сред.): {:?}", elapsed / queries.len() as u32);

    let _ = fs::remove_dir_all(&dir);
}
