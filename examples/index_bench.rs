//! Бенчмарк пайплайна потоковой индексации (как в GUI `index_folders_streaming`).
//!
//! ```text
//! cargo run --release --example index_bench -- <корпус> <режим> [индекс-каталог]
//! ```
//! Режимы: `full`, `repeat`, `pipeline`, `commit-big`, `nomanifest`,
//! `pipeline+commit`, `incremental <path-файла>`, `manifest-real <каталог-индекса>`.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use rayon::prelude::*;

use poiskovik::indexer::{self, ScanConfig, ScanProgress, StreamFile};
use poiskovik::search::tantivy_engine::{self, StreamWriter};
use poiskovik::storage::{self, ContainerInfo, ContainerMap, DocInfo, DocInfoMap, DocMeta};

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    total += dir_size(&p);
                } else {
                    total += meta.len();
                }
            }
        }
    }
    total
}

struct Config {
    root: PathBuf,
    index_dir: PathBuf,
    pipeline: bool,
    commit_docs: usize,
    commit_secs: u64,
    write_manifest: bool,
}

fn run_full(cfg: &Config, fresh: bool) -> Result<(f64, u64, usize), String> {
    let started = Instant::now();
    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let config = ScanConfig::with_defaults(vec![cfg.root.clone()]);

    let t_crawl = Instant::now();
    let crawl = indexer::crawl_candidates(&config, &progress, Some(&cancel));
    let crawl_ms = t_crawl.elapsed().as_secs_f64() * 1000.0;

    let t_meta = Instant::now();
    let mut meta: DocInfoMap = if fresh {
        HashMap::new()
    } else {
        storage::load_docs_meta(&cfg.index_dir)
    };
    let mut containers: ContainerMap = if fresh {
        HashMap::new()
    } else {
        storage::load_containers(&cfg.index_dir)
    };
    let load_meta_ms = t_meta.elapsed().as_secs_f64() * 1000.0;

    let files = crawl.files;
    let total = files.len();
    let budget = indexer::ContentBudget::new(indexer::default_content_budget());
    let limiter = indexer::HeavyLimiter::new_default();
    if fresh {
        let _ = std::fs::remove_dir_all(&cfg.index_dir);
    }
    std::fs::create_dir_all(&cfg.index_dir).map_err(|e| e.to_string())?;
    let mut index_bytes = dir_size(&cfg.index_dir.join("tantivy"));
    let mut writer =
        StreamWriter::open_or_create(&cfg.index_dir).map_err(|e| format!("Tantivy: {e}"))?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .ok();

    const CHUNK: usize = 512;
    let mut next_id: u64 = 0;
    let mut reused = 0u64;
    let mut errors = 0u64;
    let mut appended = 0u64;
    let mut pending_meta: Vec<DocMeta> = Vec::new();
    let mut pending_containers: Vec<(String, ContainerInfo)> = Vec::new();
    let mut parsed_containers: HashSet<String> = HashSet::new();
    let mut new_inner_keys: HashSet<String> = HashSet::new();
    let mut since_commit = 0usize;
    let mut last_commit = Instant::now();
    let mut upsert_secs = 0f64;
    let mut commit_secs = 0f64;
    let mut parse_secs = 0f64;
    let mut commits = 0usize;

    let flush = |writer: &mut StreamWriter,
                 meta: &mut DocInfoMap,
                 pending: &mut Vec<DocMeta>,
                 containers: &mut ContainerMap,
                 pending_containers: &mut Vec<(String, ContainerInfo)>,
                 since_commit: &mut usize,
                 last_commit: &mut Instant,
                 commit_secs: &mut f64,
                 commits: &mut usize,
                 index_bytes: u64|
     -> Result<(), String> {
        let t = Instant::now();
        writer.commit().map_err(|e| format!("Tantivy: {e}"))?;
        if !pending.is_empty() {
            let batch = std::mem::take(pending);
            storage::append_docs_meta(&cfg.index_dir, &batch).map_err(|e| format!("meta: {e}"))?;
            for m in batch {
                let info = DocInfo::from_meta(&m);
                meta.insert(m.path, info);
            }
        }
        if !pending_containers.is_empty() {
            let batch = std::mem::take(pending_containers);
            storage::append_containers(&cfg.index_dir, &batch)
                .map_err(|e| format!("containers: {e}"))?;
            for (path, info) in batch {
                containers.insert(path, info);
            }
        }
        let _ = storage::update_index_summary(&cfg.index_dir, meta.len(), index_bytes);
        *commit_secs += t.elapsed().as_secs_f64();
        *commits += 1;
        *since_commit = 0;
        *last_commit = Instant::now();
        Ok(())
    };

    if !cfg.pipeline {
        for chunk in files.chunks(CHUNK) {
            let base_id = next_id;
            let tp = Instant::now();
            let parse_chunk =
                |chunk: &[PathBuf], base_id: u64| -> Vec<(PathBuf, io::Result<StreamFile>)> {
                    let meta_ref = &meta;
                    let containers_ref = &containers;
                    let skip = &config.skip_extensions;
                    let budget_ref = &budget;
                    let limiter_ref = &limiter;
                    chunk
                        .par_iter()
                        .enumerate()
                        .map(|(offset, path)| {
                            let result = indexer::stream_file(
                                path,
                                base_id + offset as u64,
                                skip,
                                meta_ref,
                                containers_ref,
                                budget_ref,
                                Some(limiter_ref),
                            );
                            (path.clone(), result)
                        })
                        .collect()
                };
            let results = match &pool {
                Some(p) => p.install(|| parse_chunk(chunk, base_id)),
                None => parse_chunk(chunk, base_id),
            };
            parse_secs += tp.elapsed().as_secs_f64();
            let tu = Instant::now();
            for (path, result) in results {
                match result {
                    Ok(StreamFile::Unchanged(_hash)) => reused += 1,
                    Ok(StreamFile::Parsed { docs, container }) => {
                        if let Some(info) = container {
                            let ckey = path.to_string_lossy().into_owned();
                            parsed_containers.insert(ckey.clone());
                            for d in &docs {
                                new_inner_keys.insert(d.path.clone());
                            }
                            containers.insert(ckey.clone(), info);
                            pending_containers.push((ckey, info));
                        }
                        let mut batch: Vec<(poiskovik::core::Document, u64)> =
                            Vec::with_capacity(docs.len());
                        for mut doc in docs {
                            doc.id = next_id;
                            next_id += 1;
                            let hash = tantivy_engine::document_hash(&doc);
                            pending_meta.push(DocMeta::from_document(&doc, hash));
                            batch.push((doc, hash));
                        }
                        if !batch.is_empty() {
                            writer.upsert(&batch).map_err(|e| format!("Tantivy: {e}"))?;
                            appended += batch.len() as u64;
                            since_commit += batch.len();
                        }
                    }
                    Err(_) => errors += 1,
                }
            }
            upsert_secs += tu.elapsed().as_secs_f64();
            if since_commit >= cfg.commit_docs
                || (since_commit > 0
                    && last_commit.elapsed() >= Duration::from_secs(cfg.commit_secs))
            {
                flush(
                    &mut writer,
                    &mut meta,
                    &mut pending_meta,
                    &mut containers,
                    &mut pending_containers,
                    &mut since_commit,
                    &mut last_commit,
                    &mut commit_secs,
                    &mut commits,
                    index_bytes,
                )?;
            }
        }
    } else {
        // Вариант с перекрытием: producer-поток парсит чанки и шлёт результаты
        // через ограниченный канал, consumer (главный поток) пишет в Tantivy.
        let (tx, rx) = sync_channel::<Vec<(PathBuf, io::Result<StreamFile>)>>(2);
        let files_ref = &files;
        let config_ref = &config;
        // Снимок метаданных для producer-потока (в холодном проходе он пуст).
        let producer_meta = meta.clone();
        let meta_ref = &producer_meta;
        let producer_containers = containers.clone();
        let containers_ref = &producer_containers;
        let budget_ref = &budget;
        let limiter_ref = &limiter;
        let pool_ref = &pool;
        let producer = std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut base_id = 0u64;
                for chunk in files_ref.chunks(CHUNK) {
                    let parse = || -> Vec<(PathBuf, io::Result<StreamFile>)> {
                        chunk
                            .par_iter()
                            .enumerate()
                            .map(|(offset, path)| {
                                let result = indexer::stream_file(
                                    path,
                                    base_id + offset as u64,
                                    &config_ref.skip_extensions,
                                    meta_ref,
                                    containers_ref,
                                    budget_ref,
                                    Some(limiter_ref),
                                );
                                (path.clone(), result)
                            })
                            .collect()
                    };
                    let results = match pool_ref {
                        Some(p) => p.install(parse),
                        None => parse(),
                    };
                    base_id += chunk.len() as u64;
                    if tx.send(results).is_err() {
                        break;
                    }
                }
            });
            while let Ok(results) = rx.recv() {
                let tu = Instant::now();
                for (path, result) in results {
                    match result {
                        Ok(StreamFile::Unchanged(_hash)) => reused += 1,
                        Ok(StreamFile::Parsed { docs, container }) => {
                            if let Some(info) = container {
                                let ckey = path.to_string_lossy().into_owned();
                                parsed_containers.insert(ckey.clone());
                                for d in &docs {
                                    new_inner_keys.insert(d.path.clone());
                                }
                                containers.insert(ckey.clone(), info);
                                pending_containers.push((ckey, info));
                            }
                            let mut batch: Vec<(poiskovik::core::Document, u64)> =
                                Vec::with_capacity(docs.len());
                            for mut doc in docs {
                                doc.id = next_id;
                                next_id += 1;
                                let hash = tantivy_engine::document_hash(&doc);
                                pending_meta.push(DocMeta::from_document(&doc, hash));
                                batch.push((doc, hash));
                            }
                            if !batch.is_empty() {
                                writer.upsert(&batch).map_err(|e| format!("Tantivy: {e}"))?;
                                appended += batch.len() as u64;
                                since_commit += batch.len();
                            }
                        }
                        Err(_) => errors += 1,
                    }
                }
                upsert_secs += tu.elapsed().as_secs_f64();
                if since_commit >= cfg.commit_docs
                    || (since_commit > 0
                        && last_commit.elapsed() >= Duration::from_secs(cfg.commit_secs))
                {
                    flush(
                        &mut writer,
                        &mut meta,
                        &mut pending_meta,
                        &mut containers,
                        &mut pending_containers,
                        &mut since_commit,
                        &mut last_commit,
                        &mut commit_secs,
                        &mut commits,
                        index_bytes,
                    )?;
                }
            }
            Ok::<(), String>(())
        });
        producer?;
    }

    // Удаление пропавших файлов (как в GUI).
    let t_prune = Instant::now();
    let mut meta_paths: Vec<&Path> = meta.keys().map(|s| Path::new(s.as_str())).collect();
    meta_paths.sort_unstable();
    let mut removed_keys: Vec<String> = Vec::new();
    let mut file_index = 0usize;
    for path in &meta_paths {
        while file_index < files.len() && files[file_index].as_path() < *path {
            file_index += 1;
        }
        if file_index < files.len() && files[file_index].as_path() == *path {
            continue;
        }
        let mut keep = false;
        let path_str = path.to_string_lossy().into_owned();
        let mut container: Option<String> = None;
        for (idx, ch) in path_str.char_indices() {
            if ch == '!' || ch == '#' {
                let prefix = &path_str[..idx];
                if containers.contains_key(prefix) {
                    container = Some(prefix.to_string());
                }
            }
        }
        if let Some(container) = container {
            let active = files
                .binary_search_by(|c| c.as_path().cmp(Path::new(&container)))
                .is_ok();
            if active {
                keep = if parsed_containers.contains(&container) {
                    new_inner_keys.contains(&path_str)
                } else {
                    true
                };
            }
        }
        if !keep {
            removed_keys.push(path_str);
        }
    }
    if !removed_keys.is_empty() {
        writer
            .delete_keys(&removed_keys)
            .map_err(|e| format!("Tantivy: {e}"))?;
        for key in &removed_keys {
            meta.remove(key);
        }
    }
    let stale_containers: Vec<String> = containers
        .keys()
        .filter(|c| {
            files
                .binary_search_by(|p| p.as_path().cmp(Path::new(c.as_str())))
                .is_err()
        })
        .cloned()
        .collect();
    for c in stale_containers {
        containers.remove(&c);
    }
    let prune_ms = t_prune.elapsed().as_secs_f64() * 1000.0;
    index_bytes = dir_size(&cfg.index_dir.join("tantivy"));
    flush(
        &mut writer,
        &mut meta,
        &mut pending_meta,
        &mut containers,
        &mut pending_containers,
        &mut since_commit,
        &mut last_commit,
        &mut commit_secs,
        &mut commits,
        index_bytes,
    )?;
    let t_save = Instant::now();
    storage::save_docs_meta(&cfg.index_dir, &meta).map_err(|e| e.to_string())?;
    storage::save_containers(&cfg.index_dir, &containers).map_err(|e| e.to_string())?;
    let save_meta_ms = t_save.elapsed().as_secs_f64() * 1000.0;
    let t_man = Instant::now();
    if cfg.write_manifest {
        tantivy_engine::write_meta_files(&cfg.index_dir, &meta).map_err(|e| e.to_string())?;
    }
    let manifest_ms = t_man.elapsed().as_secs_f64() * 1000.0;
    let total_secs = started.elapsed().as_secs_f64();
    println!(
        "mode={} fresh={} files={} docs_meta={} appended={} reused={} errors={} commits={} total={:.3}s \
         | crawl={:.0}ms load_meta={:.0}ms parse={:.3}s upsert={:.3}s commit={:.3}s prune={:.1}ms save_meta={:.0}ms manifest={:.0}ms",
        if cfg.pipeline { "pipeline" } else { "serial" },
        fresh,
        total,
        meta.len(),
        appended,
        reused,
        errors,
        commits,
        total_secs,
        crawl_ms,
        load_meta_ms,
        parse_secs,
        upsert_secs,
        commit_secs,
        prune_ms,
        save_meta_ms,
        manifest_ms
    );
    Ok((total_secs, index_bytes, appended as usize + reused as usize))
}

/// Обновление одного изменённого файла в существующем индексе (как делает вотчер):
/// реальный `incremental::apply_changes` (load meta/containers, stream_file,
/// StreamWriter upsert/commit, append_docs_meta).
fn run_incremental(root: &Path, index_dir: &Path, file: &Path) -> Result<f64, String> {
    use poiskovik::indexer::incremental::{ApplyOutcome, apply_changes};
    let started = Instant::now();
    let roots = vec![root.to_string_lossy().into_owned()];
    let files = [file.to_path_buf()];
    let outcome = apply_changes(index_dir, &roots, &files, None)?;
    let total = started.elapsed().as_secs_f64();
    match outcome {
        ApplyOutcome::Applied(sum) => println!(
            "incremental file={} total={:.3}s updated_files={} updated_docs={} removed={} errors={}",
            file.display(),
            total,
            sum.updated_files,
            sum.updated_docs,
            sum.removed,
            sum.errors
        ),
        ApplyOutcome::Busy => println!("incremental file={} busy", file.display()),
    }
    Ok(total)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Пример не реализует `--extract-dwg-worker` (это делает poiskovik/poiskovik),
    // поэтому DWG разбираем в процессе — иначе current_exe() = этот пример.
    // SAFETY: однопоточный старт до запуска рабочих потоков.
    unsafe { std::env::set_var("GDESKTOP_DWG_INPROCESS", "1") };
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().ok_or("нужен корень корпуса")?);
    let mode = args.next().unwrap_or_else(|| "full".to_string());
    let arg2 = args.next().unwrap_or_default();

    if mode == "manifest-real" {
        let src = if arg2.is_empty() {
            std::env::var("LOCALAPPDATA")
                .map(|p| PathBuf::from(p).join("poiskovik").join("index"))?
        } else {
            PathBuf::from(arg2)
        };
        let t = Instant::now();
        let meta = storage::load_docs_meta(&src);
        let load_ms = t.elapsed().as_secs_f64() * 1000.0;
        let bench =
            std::env::temp_dir().join(format!("poiskovik_manifest_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bench);
        std::fs::create_dir_all(&bench)?;
        let t = Instant::now();
        tantivy_engine::write_meta_files(&bench, &meta)?;
        let write_ms = t.elapsed().as_secs_f64() * 1000.0;
        let sz = dir_size(&bench);
        println!(
            "manifest-real src={} docs={} load_meta={:.0}ms write_manifest={:.0}ms size={:.1}MB",
            src.display(),
            meta.len(),
            load_ms,
            write_ms,
            sz as f64 / 1048576.0
        );
        let _ = std::fs::remove_dir_all(&bench);
        return Ok(());
    }

    let default_index = std::env::temp_dir().join("poiskovik_index_bench");
    if mode == "incremental" {
        let index_dir = if arg2.is_empty() {
            default_index
        } else {
            PathBuf::from(arg2)
        };
        let file = args.next().ok_or("нужен путь файла для incremental")?;
        run_incremental(&root, &index_dir, Path::new(&file))?;
        return Ok(());
    }

    let index_dir = if arg2.is_empty() {
        default_index
    } else {
        PathBuf::from(arg2)
    };
    let (pipeline, commit_docs, commit_secs, write_manifest, fresh) = match mode.as_str() {
        "full" => (false, 2000usize, 15u64, true, true),
        "repeat" => (false, 2000, 15, true, false),
        "pipeline" => (true, 2000, 15, true, true),
        "commit-big" => (false, 20000, 15, true, true),
        "nomanifest" => (false, 2000, 15, false, true),
        "pipeline+commit" => (true, 20000, 15, false, true),
        other => return Err(format!("неизвестный режим: {other}").into()),
    };
    let cfg = Config {
        root,
        index_dir,
        pipeline,
        commit_docs,
        commit_secs,
        write_manifest,
    };
    run_full(&cfg, fresh)?;
    Ok(())
}
