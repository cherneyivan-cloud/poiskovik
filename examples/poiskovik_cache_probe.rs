//! Замер поисковой выдачи и латентности на реальном/временном индексе для
//! ворот снижения кеша (`docs/cache-reduction-plan.md`): открытие индекса,
//! холодный/тёплый прогон по классам запросов, p50/p95/p99, RSS, hit-set и
//! сниппеты в JSON для сравнения baseline/candidate.
//!
//! ```text
//! cargo run --release --example poiskovik_cache_probe -- <index-dir> \
//!   --queries queries.json --out result.json [--iterations 15] [--limit 10]
//! ```

use std::path::PathBuf;
use std::time::Instant;

use poiskovik::search::SearchOptions;
use serde_json::{Value, json};

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn percentile_us(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir_arg) = args.iter().find(|a| !a.starts_with("--")).cloned() else {
        eprintln!(
            "usage: poiskovik_cache_probe <index-dir> --queries <json> --out <json> [--iterations N] [--limit N]"
        );
        std::process::exit(2);
    };
    let dir = PathBuf::from(dir_arg);
    let queries_path = arg_value(&args, "--queries").expect("--queries <json>");
    let out_path = arg_value(&args, "--out").expect("--out <json>");
    let iterations: usize = arg_value(&args, "--iterations")
        .and_then(|v| v.parse().ok())
        .unwrap_or(15);
    let limit: usize = arg_value(&args, "--limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let queries: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&queries_path).expect("read queries"))
            .expect("queries json");

    let t_open = Instant::now();
    let engine = poiskovik::storage::load_engine(&dir).expect("engine не открылся");
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
    let rss_after_open_mb = poiskovik::mem::working_set_mb();
    let advanced = poiskovik::storage::load_settings(&dir).advanced_query;
    let opts = SearchOptions {
        limit,
        advanced,
        ..SearchOptions::default()
    };

    // Холодный проход: первый вызов после открытия (LRU/сайдкары ещё не прогреты).
    let mut results = Vec::new();
    let mut cold_us = Vec::new();
    let mut warm_rows: Vec<Vec<Value>> = Vec::new();
    for q in &queries {
        let class = q["class"].as_str().unwrap_or("term").to_string();
        let query = q["query"].as_str().unwrap_or("").to_string();
        let t = Instant::now();
        let (hits, total) = engine.search_with_total(&query, &opts);
        let elapsed = t.elapsed().as_micros() as u64;
        cold_us.push(elapsed);
        let rows: Vec<Value> = hits.iter().map(hit_row).collect();
        warm_rows.push(rows.clone());
        results.push(json!({
            "class": class,
            "query": query,
            "cold_us": elapsed,
            "cold_hits": hits.len(),
            "total": total,
            "rows": rows,
        }));
    }
    let rss_after_cold_mb = poiskovik::mem::working_set_mb();

    // Прогрев и измерения тёплого кэша.
    for (i, res) in results.iter_mut().enumerate() {
        let query = res["query"].as_str().unwrap_or("").to_string();
        for _ in 0..2 {
            let _ = engine.search_with_total(&query, &opts);
        }
        let mut timings = Vec::with_capacity(iterations);
        let mut last_rows = warm_rows[i].clone();
        let mut last_total = 0usize;
        for _ in 0..iterations {
            let t = Instant::now();
            let (hits, total) = engine.search_with_total(&query, &opts);
            timings.push(t.elapsed().as_micros() as u64);
            last_total = total;
            last_rows = hits.iter().map(hit_row).collect();
        }
        let mut sorted = timings.clone();
        sorted.sort_unstable();
        res["warm_p50_us"] = json!(percentile_us(&sorted, 50.0));
        res["warm_p95_us"] = json!(percentile_us(&sorted, 95.0));
        res["warm_p99_us"] = json!(percentile_us(&sorted, 99.0));
        res["warm_min_us"] = json!(sorted.first().copied().unwrap_or(0));
        res["warm_max_us"] = json!(sorted.last().copied().unwrap_or(0));
        res["warm_total"] = json!(last_total);
        res["warm_rows"] = json!(last_rows);
        res.as_object_mut().expect("object").remove("rows");
    }
    let rss_after_warm_mb = poiskovik::mem::working_set_mb();

    // Дополнительная сверка метаданных/внешнего content store после замеров
    // (на тайминги и пиковый RSS тёплого прогона не влияет).
    let meta = poiskovik::storage::load_docs_meta(&dir);
    let mut unique_hashes: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for info in meta.values() {
        if info.hash != 0 {
            unique_hashes.insert(info.hash);
        }
    }
    let content_store_entries = if dir.join("docs_content.idx").exists() {
        Some(poiskovik::storage::ContentStore::load(&dir).len())
    } else {
        None
    };

    let report = json!({
        "index_dir": dir.display().to_string(),
        "documents": engine.len(),
        "docs_meta": meta.len(),
        "unique_nonempty_hashes": unique_hashes.len(),
        "content_store_entries": content_store_entries,
        "open_ms": open_ms,
        "rss_after_open_mb": rss_after_open_mb,
        "rss_after_cold_mb": rss_after_cold_mb,
        "rss_after_warm_mb": rss_after_warm_mb,
        "iterations": iterations,
        "limit": limit,
        "advanced": advanced,
        "queries": results,
    });
    std::fs::write(&out_path, serde_json::to_vec_pretty(&report).expect("json"))
        .expect("write out");
    println!(
        "probe: docs={} open={open_ms:.1}ms rss_open={:?}MB rss_warm={:?}MB -> {}",
        engine.len(),
        rss_after_open_mb,
        rss_after_warm_mb,
        out_path
    );
    for q in report["queries"].as_array().unwrap() {
        println!(
            "{:<10} {:<34} cold={:>7}us p50={:>7} p95={:>7} p99={:>7} hits={} total={}",
            q["class"].as_str().unwrap_or(""),
            q["query"].as_str().unwrap_or(""),
            q["cold_us"].as_u64().unwrap_or(0),
            q["warm_p50_us"].as_u64().unwrap_or(0),
            q["warm_p95_us"].as_u64().unwrap_or(0),
            q["warm_p99_us"].as_u64().unwrap_or(0),
            q["warm_rows"].as_array().map(Vec::len).unwrap_or(0),
            q["warm_total"].as_u64().unwrap_or(0),
        );
    }
}

fn hit_row(h: &poiskovik::search::SearchHit) -> Value {
    json!({
        "path": h.path,
        "title": h.title,
        "category": h.category.as_xml_str(),
        "snippet": h.snippet,
        "snippet_plain": h.snippet_plain,
        "snippet_highlight": h.snippet_highlight,
        "copies": h.copies,
        "duplicate_paths": h.duplicate_paths,
        "versions": h.versions,
        "thread": h.thread,
    })
}
