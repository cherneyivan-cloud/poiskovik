//! Golden-тесты: прогон `tests/golden/corpus_rules.jsonl` против нашего движка.
//!
//! Это аналог `diff` из rust-anything: каждый кейс — спецификация поведения из
//! `docs/oracle.md`; падение означает регресс или неверное правило.

use std::path::PathBuf;

use poiskovik::indexer::{ScanConfig, scan};
use poiskovik::search::{Index, SearchOptions};
use serde_json::Value;

#[test]
fn golden_corpus_rules() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("corpus");
    let report = scan(&ScanConfig::with_defaults(vec![root]));
    let index = Index::build(report.documents);
    let data = include_str!("golden/corpus_rules.jsonl");

    let mut failures: Vec<String> = Vec::new();

    for line in data.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let case: Value = serde_json::from_str(line).expect("корректный JSONL");
        let id = case["id"].as_str().unwrap_or("?");
        let query = case["query"].as_str().unwrap_or("");
        let expect = &case["expect"];

        let opts = SearchOptions {
            limit: 100,
            ..Default::default()
        };
        let hits = index.search(query, &opts);
        let names: Vec<String> = hits.iter().map(|h| h.file_name.clone()).collect();

        if let Some(arr) = expect["find_all"].as_array() {
            for v in arr {
                let f = v.as_str().unwrap_or("");
                if !names.iter().any(|n| n == f) {
                    failures.push(format!(
                        "{id}: ожидался '{f}' в результатах '{query}', получено {names:?}"
                    ));
                }
            }
        }
        if let Some(arr) = expect["exclude"].as_array() {
            for v in arr {
                let f = v.as_str().unwrap_or("");
                if names.iter().any(|n| n == f) {
                    failures.push(format!("{id}: '{f}' не должен присутствовать ('{query}')"));
                }
            }
        }
        if let Some(arr) = expect["top"].as_array() {
            let head: Vec<&String> = names.iter().take(3).collect();
            for v in arr {
                let f = v.as_str().unwrap_or("");
                if !head.iter().any(|n| n.as_str() == f) {
                    failures.push(format!(
                        "{id}: '{f}' должен быть в топ-3 ('{query}'), топ: {head:?}"
                    ));
                }
            }
        }
        if let Some(arr) = expect["before"].as_array() {
            for pair in arr {
                let a = pair[0].as_str().unwrap_or("");
                let b = pair[1].as_str().unwrap_or("");
                let pa = names.iter().position(|n| n == a);
                let pb = names.iter().position(|n| n == b);
                match (pa, pb) {
                    (Some(x), Some(y)) if x < y => {}
                    (Some(_), Some(_)) => {
                        failures.push(format!("{id}: '{a}' должен быть раньше '{b}' ('{query}')"))
                    }
                    _ => failures.push(format!(
                        "{id}: '{a}' или '{b}' отсутствует в результатах ('{query}')"
                    )),
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "golden-кейсы не прошли ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
