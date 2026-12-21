//! Сравнение ранжирования нашего движка с эталоном, снятым из Google Desktop
//! (COM Query API, `tools/gds-oracle.ps1`).
//!
//! Запуск:
//! ```text
//! cargo run --release --example compare_oracle -- \
//!   --root <каталог> --oracle tests/golden/gds_relevance.jsonl [--top 10] [--recency]
//! ```
//!
//! Сравнение идёт на **общем множестве** документов (пересечение путей из эталона и
//! нашего индекса), поэтому разный охват индексов не мешает. Метрики:
//! - `top` — совпадение верхушки (первые N общего множества);
//! - `tau` — τ Кендалла (согласованность попарного порядка в общем множестве).

use std::collections::HashMap;
use std::path::PathBuf;

use poiskovik::indexer::{ScanConfig, scan};
use poiskovik::search::{Index, Ranking, SearchHit, SearchOptions};
use serde_json::Value;

fn normalize(p: &str) -> String {
    p.replace('/', "\\").to_lowercase()
}

fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(root) = arg_value(&args, "--root") else {
        eprintln!("нужен --root <каталог>");
        std::process::exit(2);
    };
    let Some(oracle_path) = arg_value(&args, "--oracle") else {
        eprintln!("нужен --oracle <файл.jsonl>");
        std::process::exit(2);
    };
    let top: usize = arg_value(&args, "--top")
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let ranking = if args.iter().any(|a| a == "--recency") {
        Ranking::Recency
    } else {
        Ranking::Relevance
    };

    // Наш индекс по тому же каталогу.
    let report = scan(&ScanConfig::with_defaults(vec![PathBuf::from(&root)]));
    let index = Index::build(report.documents);
    println!("Наш индекс: {} документов\n", index.len());

    let oracle_text = std::fs::read_to_string(&oracle_path).expect("чтение эталона");
    let oracle_text = oracle_text.trim_start_matches('\u{feff}');
    let mut taus = Vec::new();
    let mut overlaps = Vec::new();

    for line in oracle_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let case: Value = serde_json::from_str(line).expect("корректный JSONL эталона");
        let query = case["query"].as_str().unwrap_or("");
        let oracle_order: Vec<String> = case["results"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|r| r["uri"].as_str())
                    .map(normalize)
                    .collect()
            })
            .unwrap_or_default();

        let our_hits = index.search(
            query,
            &SearchOptions {
                ranking,
                limit: 1000,
                // Сравниваем с эталоном по путям: копии не схлопываем.
                dedupe_copies: false,
                group_versions: false,
                group_threads: false,
                advanced: false,
                dir_filter: None,
                outlook_only: false,
            },
        );
        let our_order: Vec<String> = our_hits
            .iter()
            .map(|h: &SearchHit| normalize(&h.path))
            .collect();

        report_case(
            query,
            &oracle_order,
            &our_order,
            top,
            &mut taus,
            &mut overlaps,
        );
    }

    if taus.is_empty() {
        println!("Нет сопоставимых запросов.");
        return;
    }
    let mean_tau = taus.iter().sum::<f64>() / taus.len() as f64;
    let mean_overlap = overlaps.iter().sum::<f64>() / overlaps.len() as f64;
    println!("\n=== Итог ===");
    println!("запросов:            {}", taus.len());
    println!("средний τ Кендалла:  {mean_tau:.3}");
    println!("средний top-{top} overlap: {mean_overlap:.3}");
    let verdict = if mean_tau >= 0.7 {
        "хорошо согласовано"
    } else if mean_tau >= 0.4 {
        "частично согласовано"
    } else {
        "слабо согласовано — калибровать веса"
    };
    println!("вердикт: {verdict}");
}

fn report_case(
    query: &str,
    oracle_order: &[String],
    our_order: &[String],
    top: usize,
    taus: &mut Vec<f64>,
    overlaps: &mut Vec<f64>,
) {
    let our_rank: HashMap<&str, usize> = our_order
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();
    let common: Vec<&String> = oracle_order
        .iter()
        .filter(|p| our_rank.contains_key(p.as_str()))
        .collect();

    println!(
        "запрос '{query}': эталон {}, наш {}, общих {}",
        oracle_order.len(),
        our_order.len(),
        common.len()
    );
    if common.len() < 2 {
        println!("  недостаточно общих документов для сравнения порядка");
        return;
    }

    let overlap = top_overlap(oracle_order, our_order, &our_rank, top);
    let tau = kendall_tau(&common, &our_rank);
    overlaps.push(overlap);
    taus.push(tau);
    println!("  top-{top} overlap: {overlap:.3}, τ: {tau:.3}");
}

/// Доля совпадения первых `top` общего множества.
fn top_overlap(
    oracle_order: &[String],
    our_order: &[String],
    our_rank: &HashMap<&str, usize>,
    top: usize,
) -> f64 {
    let o: Vec<&String> = oracle_order
        .iter()
        .filter(|p| our_rank.contains_key(p.as_str()))
        .take(top)
        .collect();
    let m: Vec<&String> = our_order
        .iter()
        .filter(|p| oracle_order.contains(p))
        .take(top)
        .collect();
    if o.is_empty() {
        return 0.0;
    }
    let hits = o.iter().filter(|p| m.contains(p)).count();
    hits as f64 / o.len() as f64
}

/// τ Кендалла по общему множеству: сравниваем попарный порядок эталона и наш.
fn kendall_tau(common_in_oracle_order: &[&String], our_rank: &HashMap<&str, usize>) -> f64 {
    let n = common_in_oracle_order.len();
    let mut concordant = 0i64;
    let mut discordant = 0i64;
    for i in 0..n {
        for j in (i + 1)..n {
            let oi = i;
            let oj = j;
            let mi = our_rank[common_in_oracle_order[i].as_str()];
            let mj = our_rank[common_in_oracle_order[j].as_str()];
            let oracle_says_i_first = oi < oj; // всегда истина
            let our_says_i_first = mi < mj;
            if oracle_says_i_first == our_says_i_first {
                concordant += 1;
            } else {
                discordant += 1;
            }
        }
    }
    let total = concordant + discordant;
    if total == 0 {
        1.0
    } else {
        (concordant - discordant) as f64 / total as f64
    }
}
