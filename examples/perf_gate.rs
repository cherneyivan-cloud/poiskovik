//! Детерминированный перфоманс-гейт для CI: синтетическое локальное дерево,
//! проверка обхода, полного потокового прохода, повторного прохода без изменений
//! и инкрементального обновления одного файла.
//!
//! ```text
//! cargo run --release --example perf_gate
//! ```
//! Коды возврата: 0 — все проверки прошли; 1 — регрессия/ошибка.

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use poiskovik::indexer::crawl::{CrawlOptions, collect_files_controlled};
use poiskovik::indexer::incremental::{ApplyOutcome, IncrementalWorker};
use poiskovik::indexer::{self, ScanProgress};

fn env_secs(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(default)
}

fn fail(msg: &str) -> ! {
    eprintln!("PERF GATE FAIL: {msg}");
    std::process::exit(1);
}

fn main() {
    let base = std::env::temp_dir().join(format!("poiskovik_perf_gate_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).expect("corpus dir");

    // 100 каталогов × 20 небольших txt = 2000 файлов.
    let mut expected_files = 0usize;
    let words = "alpha beta gamma delta search rust local desktop query index project".split(' ');
    let mut file_counter = 0usize;
    for a in 0..10 {
        for b in 0..10 {
            let dir = corpus.join(format!("p{a:02}")).join(format!("m{b:02}"));
            std::fs::create_dir_all(&dir).expect("subdir");
            for k in 0..20 {
                let mut text = String::new();
                for (w_i, w) in words.clone().enumerate() {
                    text.push_str(w);
                    text.push(' ');
                    if (w_i + a + b + k) % 10 == 0 {
                        text.push_str("marker ");
                    }
                }
                text.push_str(&format!("file{file_counter}\n"));
                let path = dir.join(format!("f{k:02}.txt"));
                std::fs::write(&path, text).expect("write csv");
                file_counter += 1;
                expected_files += 1;
            }
        }
    }

    let roots = vec![corpus.to_string_lossy().into_owned()];

    // 1. Обход: production-очередь находит все файлы; параллельный режим не
    // должен быть медленнее последовательного более чем в 1.5 раза (без учёта
    // таймера запуска потоков/шума — допуск +50 мс).
    let crawl_opts = CrawlOptions::default();
    unsafe { std::env::set_var("GDESKTOP_CRAWL_THREADS", "1") };
    let t = Instant::now();
    let (seq_files, _, _) = collect_files_controlled(
        std::slice::from_ref(&corpus),
        &crawl_opts,
        usize::MAX,
        None,
        None,
    );
    let seq_secs = t.elapsed().as_secs_f64();
    unsafe { std::env::remove_var("GDESKTOP_CRAWL_THREADS") };
    let t = Instant::now();
    let (par_files, _, _) = collect_files_controlled(
        std::slice::from_ref(&corpus),
        &crawl_opts,
        usize::MAX,
        None,
        None,
    );
    let par_secs = t.elapsed().as_secs_f64();
    if seq_files.len() != expected_files || par_files.len() != expected_files {
        fail(&format!(
            "crawl files: expected={expected_files} seq={} par={}",
            seq_files.len(),
            par_files.len()
        ));
    }
    if seq_files != par_files {
        fail("crawl file sets differ between sequential and parallel");
    }
    let crawl_max = env_secs("GDESKTOP_PERF_CRAWL_MAX_SECS", 15.0);
    if par_secs > crawl_max {
        fail(&format!(
            "parallel crawl too slow: {par_secs:.3}s > {crawl_max:.1}s"
        ));
    }
    if par_secs > seq_secs * 1.5 + 0.05 {
        fail(&format!(
            "parallel crawl regression: par={par_secs:.3}s seq={seq_secs:.3}s"
        ));
    }
    println!("crawl: files={expected_files} seq={seq_secs:.3}s par={par_secs:.3}s");

    // 2. Полный потоковый проход.
    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let t = Instant::now();
    let full = indexer::streaming::index_folders_streaming(&index, &roots, &progress, &cancel)
        .expect("streaming full");
    let full_secs = t.elapsed().as_secs_f64();
    if full.documents != expected_files {
        fail(&format!(
            "full documents: expected={expected_files} got={}",
            full.documents
        ));
    }
    let index_max = env_secs("GDESKTOP_PERF_INDEX_MAX_SECS", 30.0);
    if full_secs > index_max {
        fail(&format!(
            "full index too slow: {full_secs:.3}s > {index_max:.1}s"
        ));
    }
    println!("full_index: docs={} time={full_secs:.3}s", full.documents);

    // 3. Повторный проход без изменений: все файлы переиспользованы.
    let progress = ScanProgress::default();
    let t = Instant::now();
    let repeat = indexer::streaming::index_folders_streaming(&index, &roots, &progress, &cancel)
        .expect("streaming repeat");
    let repeat_secs = t.elapsed().as_secs_f64();
    if repeat.reused != expected_files as u64 || repeat.documents != expected_files {
        fail(&format!(
            "repeat: reused={} documents={} expected={expected_files}",
            repeat.reused, repeat.documents
        ));
    }
    let repeat_max = env_secs("GDESKTOP_PERF_REPEAT_MAX_SECS", 15.0);
    if repeat_secs > repeat_max {
        fail(&format!(
            "repeat pass too slow: {repeat_secs:.3}s > {repeat_max:.1}s"
        ));
    }
    println!("repeat: reused={} time={repeat_secs:.3}s", repeat.reused);

    // 4. Инкрементальное обновление одного файла через вотчер-воркер.
    let changed = corpus.join("p00").join("m00").join("f00.txt");
    std::fs::write(&changed, "perf gate updated marker").expect("modify file");
    let mut worker = IncrementalWorker::new(index.clone(), roots.clone());
    let t = Instant::now();
    let outcome = worker
        .apply(std::slice::from_ref(&changed), None)
        .expect("incremental apply");
    let inc_secs = t.elapsed().as_secs_f64();
    match outcome {
        ApplyOutcome::Applied(sum) => {
            if sum.updated_docs != 1 || sum.removed != 0 || sum.errors != 0 {
                fail(&format!("incremental summary: {sum:?}"));
            }
        }
        ApplyOutcome::Busy => fail("incremental apply unexpectedly busy"),
    }
    let inc_max = env_secs("GDESKTOP_PERF_INCREMENTAL_MAX_SECS", 10.0);
    if inc_secs > inc_max {
        fail(&format!(
            "incremental update too slow: {inc_secs:.3}s > {inc_max:.1}s"
        ));
    }
    println!("incremental: time={inc_secs:.3}s");

    let _ = std::fs::remove_dir_all(&base);
    println!("PERF GATE OK");
}
