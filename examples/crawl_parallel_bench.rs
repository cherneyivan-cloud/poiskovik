//! РЎСЂР°РІРЅРµРЅРёРµ С‚РµРєСѓС‰РµРіРѕ РѕР±С…РѕРґР° (`collect_files_controlled`, РїР°СЂР°Р»Р»РµР»СЊРЅРѕСЃС‚СЊ С‚РѕР»СЊРєРѕ РїРѕ
//! РІРµСЂС…РЅРёРј РїРѕРґРєР°С‚Р°Р»РѕРіР°Рј) СЃ РїР°СЂР°Р»Р»РµР»СЊРЅС‹Рј СЂРµРєСѓСЂСЃРёРІРЅС‹Рј РѕР±С…РѕРґРѕРј (rayon, work-stealing).
//!
//! ```text
//! cargo run --release --example crawl_parallel_bench -- "N:\\РїСѓС‚СЊ" [threads]
//! ```

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use rayon::prelude::*;

use poiskovik::indexer::DEFAULT_SKIP_DIRS;
use poiskovik::indexer::crawl::{CrawlOptions, collect_files_controlled};

fn is_skipped(name: &str, skip: &[String]) -> bool {
    skip.iter().any(|s| s.eq_ignore_ascii_case(name))
}

fn walk_rayon(dir: &Path, is_root: bool, skip: &[String], out: &Mutex<Vec<PathBuf>>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    let mut subs = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_file() {
            files.push(entry.path());
        } else if ft.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_root || !is_skipped(&name, skip) {
                subs.push(entry.path());
            }
        }
    }
    if !files.is_empty() {
        out.lock().unwrap_or_else(|e| e.into_inner()).extend(files);
    }
    if !subs.is_empty() {
        subs.par_iter()
            .for_each(|d| walk_rayon(d, false, skip, out));
    }
}

fn collect_parallel(root: &Path, threads: usize, skip: &[String]) -> Vec<PathBuf> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("pool");
    let out = Mutex::new(Vec::new());
    pool.install(|| walk_rayon(root, true, skip, &out));
    let mut files = out.into_inner().unwrap_or_else(|e| e.into_inner());
    files.sort();
    files
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("РЅСѓР¶РµРЅ РєРѕСЂРµРЅСЊ"));
    let mode = args.next().unwrap_or_else(|| "both".to_string());
    let threads: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(8);
    let skip: Vec<String> = DEFAULT_SKIP_DIRS.iter().map(|s| s.to_string()).collect();
    let opts = CrawlOptions {
        skip_dirs: skip.clone(),
    };

    if mode == "baseline" {
        let t = Instant::now();
        let (base, _, _) =
            collect_files_controlled(std::slice::from_ref(&root), &opts, usize::MAX, None, None);
        let s = t.elapsed().as_secs_f64();
        println!(
            "baseline files={} time={:.3}s rate={:.0} f/s",
            base.len(),
            s,
            base.len() as f64 / s.max(0.001)
        );
        return;
    }
    if mode == "parallel" {
        let t = Instant::now();
        let par = collect_parallel(&root, threads, &skip);
        let s = t.elapsed().as_secs_f64();
        println!(
            "parallel files={} time={:.3}s rate={:.0} f/s",
            par.len(),
            s,
            par.len() as f64 / s.max(0.001)
        );
        return;
    }

    // РњРёРєСЂРѕР±РµРЅС‡РјР°СЂРє: СЃРЅР°С‡Р°Р»Р° С‚РµРєСѓС‰РёР№, РїРѕС‚РѕРј РїР°СЂР°Р»Р»РµР»СЊРЅС‹Р№, Р·Р°С‚РµРј РЅР°РѕР±РѕСЂРѕС‚.
    let t = Instant::now();
    let base =
        collect_files_controlled(std::slice::from_ref(&root), &opts, usize::MAX, None, None).0;
    let base_s = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let par = collect_parallel(&root, threads, &skip);
    let par_s = t.elapsed().as_secs_f64();
    let same = base == par;
    println!(
        "root={} files={} same={same} baseline={:.2}s ({:.0} f/s) parallel={:.2}s ({:.0} f/s) speedup={:.2}x",
        root.display(),
        base.len(),
        base_s,
        base.len() as f64 / base_s.max(0.001),
        par_s,
        par.len() as f64 / par_s.max(0.001),
        base_s / par_s.max(0.001)
    );
}
