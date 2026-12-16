//! Замер стоимости проверки дубликатов корней при обходе файлов.
//!
//! ```text
//! cargo run --release --example dedupe_bench
//! ```
//! Создаёт синтетическое дерево (100 каталогов × 20 файлов = 2000 файлов)
//! и замеряет `collect_files_controlled` для одиночного корня, дубликатов
//! (точный, в другом регистре, через `/`) и вложенных корней.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use poiskovik::indexer::crawl::{CrawlOptions, collect_files_controlled};

fn measure(label: &str, roots: &[String], expected: usize) {
    let roots: Vec<std::path::PathBuf> = roots.iter().map(std::path::PathBuf::from).collect();
    let nr = roots.len();
    let opts = CrawlOptions::default();
    let mut best = f64::MAX;
    let mut files_len = 0usize;
    let mut discovered = 0usize;
    for _ in 0..3 {
        let count = AtomicUsize::new(0);
        let bump = || {
            count.fetch_add(1, Ordering::Relaxed);
        };
        let t = Instant::now();
        let (files, _, _) = collect_files_controlled(&roots, &opts, usize::MAX, Some(&bump), None);
        let secs = t.elapsed().as_secs_f64();
        best = best.min(secs);
        files_len = files.len();
        discovered = count.load(Ordering::Relaxed);
    }
    println!(
        "{label:<14} roots={nr:<2} files={files_len:<5} (expected {expected}) discovered={discovered:<5} best={best:.4}s"
    );
}

fn main() {
    let base = std::env::temp_dir().join(format!("poiskovik_dedupe_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("corpus");
    for a in 0..10 {
        for b in 0..10 {
            let dir = root.join(format!("p{a:02}")).join(format!("m{b:02}"));
            std::fs::create_dir_all(&dir).unwrap();
            for k in 0..20 {
                std::fs::write(
                    dir.join(format!("f{k:02}.txt")),
                    format!("alpha beta gamma file {a} {b} {k}\n"),
                )
                .unwrap();
            }
        }
    }
    let expected = 10 * 10 * 20;
    let r = root.to_string_lossy().into_owned();
    let p00 = root.join("p00");
    let m00 = p00.join("m00");
    let r_p00 = p00.to_string_lossy().into_owned();
    let r_m00 = m00.to_string_lossy().into_owned();

    measure("single", std::slice::from_ref(&r), expected);
    measure("exact_dup", &[r.clone(), r.clone()], expected);
    #[cfg(windows)]
    {
        let upper = r.to_uppercase();
        measure("case_dup", &[r.clone(), upper], expected);
        let slashes = r.replace('\\', "/");
        measure("slash_dup", &[r.clone(), slashes], expected);
        let trailing = format!("{r}\\");
        measure("trailing_dup", &[r.clone(), trailing], expected);
    }
    measure("nested", &[r.clone(), r_p00, r_m00], expected);

    // Стоимость самой проверки дубликатов корней (обычно корней единицы).
    let mut sample = vec![
        r.clone(),
        r.clone(),
        format!("{r}\\"),
        format!("{r}/p00/"),
        format!("{r}/p00/m00"),
    ];
    #[cfg(windows)]
    sample.push(r.to_uppercase());
    let iterations = 100_000u32;
    let mut total_kept = 0usize;
    let t = Instant::now();
    for _ in 0..iterations {
        total_kept += poiskovik::storage::dedupe_roots(&sample).len();
    }
    let ns_per_call = t.elapsed().as_secs_f64() * 1e9 / f64::from(iterations);
    println!(
        "dedupe_roots   roots={} -> kept={} time={ns_per_call:.0} ns/call",
        sample.len(),
        total_kept / iterations as usize
    );

    // Справочно: во что обошёлся бы отдельный проход-проверка дубликатов
    // по всему списку файлов (1 млн путей) — поэтому проверка сделана на
    // уровне корней, а не на каждом файле.
    let n = 1_000_000usize;
    let mut paths: Vec<std::path::PathBuf> = (0..n)
        .map(|i| std::path::PathBuf::from(format!("C:\\data\\dir{:04}\\file{i:07}.txt", i % 1000)))
        .collect();
    paths.sort();
    let t = Instant::now();
    let sorted = !paths.windows(2).any(|w| w[0] > w[1]);
    let check_ms = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    if !sorted {
        paths.sort_unstable();
    }
    let kept = paths.len();
    paths.dedup();
    let dedup_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!("naive_files    paths={n} kept={kept} check={check_ms:.2} ms dedup={dedup_ms:.2} ms");

    let _ = std::fs::remove_dir_all(&base);
}
