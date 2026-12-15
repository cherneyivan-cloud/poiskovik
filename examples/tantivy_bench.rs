//! Бенчмарк P2-5: строит Tantivy-индекс из существующего `index.bin` и меряет поиск.
//!
//! Запуск:
//! ```text
//! cargo run --release --example tantivy_bench -- "%LOCALAPPDATA%\poiskovik\index" [limit]
//! ```
//! `limit` — сколько документов взять (0/пусто — все). Индекс пишется во временный каталог
//! `%TEMP%\poiskovik_tantivy_bench`, исходный индекс не меняется.

use std::path::PathBuf;
use std::time::Instant;

use poiskovik::search::SearchOptions;
use poiskovik::search::tantivy_engine::{self, TantivyEngine};
use poiskovik::storage;

fn dir_size(path: &std::path::Path) -> u64 {
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            total += dir_size(&entry.path());
        } else {
            total += meta.len();
        }
    }
    total
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let src = PathBuf::from(args.next().ok_or("укажите каталог индекса")?);
    let limit: usize = args
        .next()
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(usize::MAX);

    let mut documents = match storage::load_outcome(&src) {
        storage::LoadOutcome::Loaded(docs) => docs,
        storage::LoadOutcome::Missing => return Err("index.bin не найден".into()),
        storage::LoadOutcome::Corrupt(e) => return Err(e.into()),
    };
    documents.truncate(limit);
    let docs = documents.len();
    let content_bytes: usize = documents.iter().map(|d| d.content.len()).sum();
    println!(
        "Документов: {docs}, текста: {:.1} МБ",
        content_bytes as f64 / (1024.0 * 1024.0)
    );

    let bench = std::env::temp_dir().join("poiskovik_tantivy_bench");
    let _ = std::fs::remove_dir_all(&bench);
    std::fs::create_dir_all(&bench)?;

    let started = Instant::now();
    tantivy_engine::update(&bench, &documents, true).map_err(|e| e.to_string())?;
    let index_secs = started.elapsed().as_secs_f64();
    let size = dir_size(&bench.join("tantivy"));
    println!(
        "Индексация: {index_secs:.2} с ({:.0} док/с), индекс: {:.1} МБ",
        docs as f64 / index_secs.max(0.001),
        size as f64 / (1024.0 * 1024.0)
    );

    let engine = TantivyEngine::open(&bench).ok_or("не удалось открыть Tantivy")?;
    let queries = [
        "график",
        "проект",
        "11236",
        "РД",
        "отчёт",
        "смета",
        "gadmarc",
    ];
    for q in queries {
        let mut times = Vec::new();
        let mut hits = 0;
        for _ in 0..20 {
            let started = Instant::now();
            let (found, _) = engine.search_with_total(
                q,
                &SearchOptions {
                    limit: 10,
                    ..Default::default()
                },
            );
            times.push(started.elapsed().as_micros());
            hits = found.len();
        }
        times.sort_unstable();
        let p95 = times[times.len() * 95 / 100];
        let avg = times.iter().sum::<u128>() / times.len() as u128;
        println!("{q:>10}: avg {avg:>6} мкс, p95 {p95:>6} мкс, найдено {hits}");
    }
    Ok(())
}
