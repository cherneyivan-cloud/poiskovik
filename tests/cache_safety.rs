//! Проверки безопасности внедрения этапов снижения размера кеша.
//!
//! Все тесты работают только с временными индексами в `%TEMP%` и не трогают
//! реальный каталог индекса. Они фиксируют контракт, который должны сохранить
//! V1 (чистка/форматы), V2 (merge/схема), V3 (дедупликация контента) и
//! поэтапная миграция с атомарным переключением и откатом.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn cli() -> &'static str {
    env!("CARGO_BIN_EXE_poiskovik-cli")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "poiskovik_cache_safety_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(cli())
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .expect("запуск poiskovik-cli");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn index_dir(index: &Path, corpus: &Path) -> (bool, String, String) {
    let index = index.to_string_lossy().into_owned();
    let corpus = corpus.to_string_lossy().into_owned();
    run(&["--index-dir", &index, "index", &corpus])
}

fn search_json(index: &Path, query: &str) -> Vec<Value> {
    let index = index.to_string_lossy().into_owned();
    let (ok, out, err) = run(&["--index-dir", &index, "search", query, "-n", "20", "--json"]);
    assert!(ok, "поиск '{query}' не выполнился: {err}\n{out}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("некорректный JSON поиска: {e}\n{out}"))
}

fn hit_paths(hits: &[Value]) -> Vec<String> {
    let mut paths = Vec::new();
    for hit in hits {
        if let Some(path) = hit["path"].as_str() {
            paths.push(path.to_string());
        }
        if let Some(dups) = hit["duplicate_paths"].as_array() {
            for dup in dups {
                if let Some(path) = dup.as_str() {
                    paths.push(path.to_string());
                }
            }
        }
    }
    paths
}

fn has_path_suffix(hits: &[Value], suffix: &str) -> bool {
    hit_paths(hits).iter().any(|p| p.ends_with(suffix))
}

fn meta_key(meta: &poiskovik::storage::DocInfoMap, suffix: &str) -> Option<String> {
    meta.keys().find(|k| k.ends_with(suffix)).cloned()
}

fn build_duplicate_corpus(corpus: &Path) {
    let write = |rel: &str, content: &str| {
        let path = corpus.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        "dup_a/zebracopyone.txt",
        "уникальныйдубльмаркер contentcopy",
    );
    write(
        "dup_b/zebracopytwo.txt",
        "уникальныйдубльмаркер contentcopy",
    );
    write(
        "unique/uniquezebra.txt",
        "одиночный контент singletonmarker",
    );
    write("phrase/adjacent.txt", "alphaone betatwo gammaunique");
    write("phrase/gap.txt", "alphaone inserted betatwo gammaunique");
    let pdf_dir = corpus.join("1695.20-ТКР1.1.3");
    std::fs::create_dir_all(&pdf_dir).unwrap();
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/sample.pdf"),
        pdf_dir.join("1695.20-ТКР1.1.3.pdf"),
    )
    .unwrap();
}

#[test]
fn baseline_search_contract_for_cache_migrations() {
    let base = temp_dir("contract");
    let corpus = base.join("corpus");
    let index = base.join("index");
    build_duplicate_corpus(&corpus);
    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "индексация: {err}\n{out}");

    // Точное имя файла с пунктуацией/кириллицей находится (не зависит от дедупа).
    let hits = search_json(&index, "1695.20-ТКР1.1.3.pdf");
    assert!(
        has_path_suffix(&hits, "1695.20-ТКР1.1.3.pdf"),
        "точное имя pdf не найдено: {hits:?}"
    );

    // Дубликаты контента остаются сгруппированными, обе копии доступны.
    let hits = search_json(&index, "contentcopy");
    assert!(!hits.is_empty(), "дубликат по контенту не найден");
    let grouped = hits
        .iter()
        .find(|h| {
            h["copies"].as_u64().unwrap_or(0) >= 2
                && h["duplicate_paths"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
        })
        .expect("группа дубликатов должна содержать copies>=2 и duplicate_paths");
    let paths = hit_paths(std::slice::from_ref(grouped));
    assert!(paths.iter().any(|p| p.ends_with("zebracopyone.txt")));
    assert!(paths.iter().any(|p| p.ends_with("zebracopytwo.txt")));

    // Поиск по имени каждой копии продолжает работать.
    let hits = search_json(&index, "zebracopyone");
    assert!(has_path_suffix(&hits, "zebracopyone.txt"));
    let hits = search_json(&index, "zebracopytwo");
    assert!(has_path_suffix(&hits, "zebracopytwo.txt"));

    // Строгая фраза по content сохраняется (проверка будущей гигиены схемы).
    let hits = search_json(&index, "\"alphaone betatwo\"");
    assert!(has_path_suffix(&hits, "adjacent.txt"));
    assert!(
        !has_path_suffix(&hits, "gap.txt"),
        "фраза не должна матчить документ с вставкой: {hits:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn content_hash_and_duplicate_update_invariants() {
    let base = temp_dir("hash");
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).unwrap();
    let dup1 = corpus.join("zebradupone.txt");
    let dup2 = corpus.join("zebraduptwo.txt");
    std::fs::write(&dup1, "dupcacheoldmarker одинаковый").unwrap();
    std::fs::write(&dup2, "dupcacheoldmarker одинаковый").unwrap();
    std::fs::write(corpus.join("uniqueonly.txt"), "uniquecachemarker").unwrap();
    std::fs::write(corpus.join("empty.txt"), "").unwrap();

    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "индексация: {err}\n{out}");
    let meta = poiskovik::storage::load_docs_meta(&index);
    let key1 = meta_key(&meta, "zebradupone.txt").expect("dup1 в метаданных");
    let key2 = meta_key(&meta, "zebraduptwo.txt").expect("dup2 в метаданных");
    let key_unique = meta_key(&meta, "uniqueonly.txt").expect("unique в метаданных");
    let hash1 = meta[&key1].hash;
    let hash2 = meta[&key2].hash;
    assert_ne!(hash1, 0, "непустой контент имеет ненулевой hash");
    assert_eq!(hash1, hash2, "одинаковый контент -> одинаковый hash");
    assert_ne!(hash1, meta[&key_unique].hash);
    if let Some(empty_key) = meta_key(&meta, "empty.txt") {
        assert_eq!(
            meta[&empty_key].hash, 0,
            "пустой контент не должен попадать в группу дедупа"
        );
    }

    // Изменяем одну копию: hash другой меняется, первая не затронута.
    std::fs::write(&dup2, "dupcachenewmarker новый").unwrap();
    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "повторная индексация: {err}\n{out}");
    let meta = poiskovik::storage::load_docs_meta(&index);
    assert_eq!(
        meta[&key1].hash, hash1,
        "неизменённая копия не переиндексируется"
    );
    let hash2_new = meta[&key2].hash;
    assert_ne!(hash2_new, hash1);
    let hits = search_json(&index, "dupcachenewmarker");
    assert!(has_path_suffix(&hits, "zebraduptwo.txt"));
    assert!(!has_path_suffix(&hits, "zebradupone.txt"));
    let hits = search_json(&index, "dupcacheoldmarker");
    assert!(has_path_suffix(&hits, "zebradupone.txt"));
    assert!(!has_path_suffix(&hits, "zebraduptwo.txt"));

    // Удаление первой копии убирает её из метаданных, вторая остаётся.
    std::fs::remove_file(&dup1).unwrap();
    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "индексация после удаления: {err}\n{out}");
    let meta = poiskovik::storage::load_docs_meta(&index);
    assert!(!meta.contains_key(&key1));
    assert!(meta.contains_key(&key2));
    let hits = search_json(&index, "dupcacheoldmarker");
    assert!(!has_path_suffix(&hits, "zebradupone.txt"));
    let hits = search_json(&index, "dupcachenewmarker");
    assert!(has_path_suffix(&hits, "zebraduptwo.txt"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn staged_migration_lock_isolation_atomic_swap_and_rollback() {
    let base = temp_dir("migration");
    let corpus = base.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("migrationmarker.txt"), "migrationmarker").unwrap();
    let current = base.join("current");
    let next = base.join("next");
    let backup = base.join("backup");

    let (ok, out, err) = index_dir(&current, &corpus);
    assert!(ok, "старый индекс: {err}\n{out}");
    assert!(has_path_suffix(
        &search_json(&current, "migrationmarker"),
        "migrationmarker.txt"
    ));

    // Пока идёт сборка нового каталога, старый индекс остаётся доступен на чтение,
    // а второй писатель в новый каталог не допускается блокировкой.
    let lock = poiskovik::storage::IndexLock::try_acquire(&next)
        .unwrap()
        .expect("захват блокировки нового индекса");
    assert!(
        poiskovik::storage::IndexLock::try_acquire(&next)
            .unwrap()
            .is_none(),
        "параллельный писатель должен получить отказ"
    );
    let (ok, out, err) = index_dir(&next, &corpus);
    assert!(
        !ok,
        "индексация в занятый каталог должна отказать: {out}\n{err}"
    );
    assert!(has_path_suffix(
        &search_json(&current, "migrationmarker"),
        "migrationmarker.txt"
    ));
    drop(lock);

    let (ok, out, err) = index_dir(&next, &corpus);
    assert!(ok, "новый индекс: {err}\n{out}");
    let old_meta: Vec<String> = poiskovik::storage::load_docs_meta(&current)
        .keys()
        .cloned()
        .collect();
    let new_meta: Vec<String> = poiskovik::storage::load_docs_meta(&next)
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        old_meta, new_meta,
        "миграция не должна терять/добавлять пути"
    );
    assert!(has_path_suffix(
        &search_json(&next, "migrationmarker"),
        "migrationmarker.txt"
    ));

    // Атомарное переключение: current -> backup, next -> current.
    std::fs::rename(&current, &backup).unwrap();
    std::fs::rename(&next, &current).unwrap();
    assert!(has_path_suffix(
        &search_json(&current, "migrationmarker"),
        "migrationmarker.txt"
    ));

    // Откат: неудачный current убираем в сторону, backup возвращаем на место.
    let failed = base.join("failed_candidate");
    std::fs::rename(&current, &failed).unwrap();
    std::fs::rename(&backup, &current).unwrap();
    assert!(has_path_suffix(
        &search_json(&current, "migrationmarker"),
        "migrationmarker.txt"
    ));
    assert!(
        failed.exists(),
        "кандидат сохраняется для разбора после отката"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v1_cleanup_of_legacy_service_files_keeps_search_working() {
    let base = temp_dir("cleanup");
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("cleanupmarker.txt"), "cleanupmarker").unwrap();
    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "индексация: {err}\n{out}");

    // V1: удаляем только легаси/служебные файлы, не являющиеся живым Tantivy
    // и актуальными метаданными. Поиск обязан продолжить работать.
    for name in [
        "index.bin",
        "index.json",
        "scan_candidates.txt",
        "scan_candidates.json",
        "tantivy_manifest.bin",
        "tantivy_manifest.json",
        "tantivy_hashes.bin",
    ] {
        let path = index.join(name);
        if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
    assert!(index.join("tantivy").join("meta.json").exists());
    assert!(has_path_suffix(
        &search_json(&index, "cleanupmarker"),
        "cleanupmarker.txt"
    ));
    assert_eq!(
        poiskovik::storage::load_docs_meta(&index).len(),
        1,
        "актуальные docs_meta сохраняются при чистке легаси"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v1_cli_optimize_backs_up_legacy_compresses_meta_and_keeps_search() {
    let base = temp_dir("optimize");
    let corpus = base.join("corpus");
    let index = base.join("index");
    let backup = base.join("backup");
    std::fs::create_dir_all(&corpus).unwrap();
    let file = corpus.join("optimize_note.txt");
    std::fs::write(&file, "optimizecachemarker").unwrap();
    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "индексация: {err}\n{out}");

    // Имитируем легаси-файлы существующего индекса и старый log-журнал.
    std::fs::write(index.join("index.bin"), b"legacy index").unwrap();
    std::fs::write(index.join("tantivy_manifest.bin"), b"legacy manifest").unwrap();
    std::fs::write(index.join("tantivy_hashes.bin"), b"legacy hashes").unwrap();
    let roots = vec![corpus.to_string_lossy().into_owned()];
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let scan_meta = serde_json::json!({
        "roots": roots,
        "saved_at_ms": now_ms,
        "files": 1,
    });
    std::fs::write(
        index.join("scan_candidates.json"),
        serde_json::to_vec(&scan_meta).unwrap(),
    )
    .unwrap();
    std::fs::write(
        index.join("scan_candidates.txt"),
        file.to_string_lossy().as_bytes(),
    )
    .unwrap();
    let before = poiskovik::storage::load_docs_meta(&index);
    let key = before
        .keys()
        .find(|k| k.ends_with("optimize_note.txt"))
        .cloned()
        .expect("путь в docs_meta");
    let info = &before[&key];
    poiskovik::storage::append_docs_meta(
        &index,
        &[poiskovik::storage::DocMeta {
            path: key.clone(),
            file_name: info.file_name.clone(),
            title: info.title.clone(),
            category: info.category.clone(),
            size: info.size,
            mtime_ms: 999_999,
            hash: info.hash,
        }],
    )
    .unwrap();
    assert!(index.join("docs_meta.log").exists());

    let index_s = index.to_string_lossy().into_owned();
    let backup_s = backup.to_string_lossy().into_owned();
    let (ok, out, err) = run(&[
        "--index-dir",
        &index_s,
        "optimize",
        "--backup-dir",
        &backup_s,
    ]);
    assert!(ok, "optimize: {err}\n{out}");
    assert!(out.contains("Оптимизация кеша"), "вывод: {out}");

    // Легаси удалены из активного индекса и сохранены в бэкапе.
    for name in [
        "index.bin",
        "tantivy_manifest.bin",
        "tantivy_hashes.bin",
        "scan_candidates.txt",
        "scan_candidates.json",
        "docs_meta.log",
    ] {
        assert!(
            !index.join(name).exists(),
            "легаси {name} удалён из индекса"
        );
        assert!(
            backup.join(name).exists(),
            "легаси {name} сохранён в бэкапе"
        );
    }
    assert!(backup.join("docs_meta.bin").exists());
    assert!(index.join("scan_candidates.bin").exists());
    let scan_loaded =
        poiskovik::storage::load_scan_list(&index, &roots, 60_000).expect("сжатый список обхода");
    assert_eq!(scan_loaded, vec![file.clone()]);
    assert!(out.contains("scan_candidates.bin"), "вывод: {out}");
    let meta_bytes = std::fs::read(index.join("docs_meta.bin")).unwrap();
    assert_eq!(&meta_bytes[..8], b"GDDMETA2", "docs_meta в сжатом формате");
    let after = poiskovik::storage::load_docs_meta(&index);
    assert_eq!(after.len(), before.len());
    assert_eq!(
        after[&key].mtime_ms, 999_999,
        "актуальные данные из docs_meta.log перенесены в базу"
    );

    // Поиск и метаданные работают после очистки и GC.
    let hits = search_json(&index, "optimizecachemarker");
    assert!(has_path_suffix(&hits, "optimize_note.txt"));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v2_cli_rebuild_preserves_contract_and_supports_promote_rollback() {
    let base = temp_dir("v2");
    let corpus = base.join("corpus");
    let current = base.join("current");
    let next = base.join("next");
    let backup = base.join("backup");
    let failed = base.join("failed");
    build_duplicate_corpus(&corpus);
    let (ok, out, err) = index_dir(&current, &corpus);
    assert!(ok, "индексация: {err}\n{out}");

    let current_s = current.to_string_lossy().into_owned();
    let next_s = next.to_string_lossy().into_owned();
    let backup_s = backup.to_string_lossy().into_owned();
    let failed_s = failed.to_string_lossy().into_owned();

    // Занятый писателем текущий индекс: сборка кандидата отменяется.
    {
        let lock = poiskovik::storage::IndexLock::try_acquire(&current)
            .unwrap()
            .expect("lock");
        let (ok, _, err) = run(&[
            "--index-dir",
            &current_s,
            "prepare-v2",
            "--next-dir",
            &next_s,
        ]);
        assert!(!ok, "prepare-v2 не должен идти при занятом индексе");
        assert!(
            err.contains("занят") || err.contains("останов"),
            "err={err}"
        );
        drop(lock);
    }

    let (ok, out, err) = run(&[
        "--index-dir",
        &current_s,
        "prepare-v2",
        "--next-dir",
        &next_s,
    ]);
    assert!(ok, "prepare-v2: {err}\n{out}");
    assert!(out.contains("Кандидат v2 готов"), "вывод: {out}");
    assert!(out.contains("сегментов"), "вывод: {out}");

    // Контракт поиска на кандидате: фраза, дубликаты, точное имя.
    let hits = search_json(&next, "\"alphaone betatwo\"");
    assert!(has_path_suffix(&hits, "adjacent.txt"));
    assert!(
        !has_path_suffix(&hits, "gap.txt"),
        "фраза на кандидате v2 не должна находить вставку: {hits:?}"
    );
    let hits = search_json(&next, "contentcopy");
    assert!(hits.iter().any(|h| {
        h["copies"].as_u64().unwrap_or(0) >= 2
            && h["duplicate_paths"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
    }));
    let hits = search_json(&next, "1695.20-ТКР1.1.3.pdf");
    assert!(has_path_suffix(&hits, "1695.20-ТКР1.1.3.pdf"));

    let old_keys: Vec<String> = poiskovik::storage::load_docs_meta(&current)
        .keys()
        .cloned()
        .collect();
    let new_keys: Vec<String> = poiskovik::storage::load_docs_meta(&next)
        .keys()
        .cloned()
        .collect();
    assert_eq!(old_keys.len(), new_keys.len(), "число путей в docs_meta");
    assert!(
        old_keys.iter().all(|k| new_keys.contains(k)),
        "пути docs_meta сохранены"
    );
    assert!(next.join("docs_meta.bin").exists());
    assert_eq!(
        &std::fs::read(next.join("docs_meta.bin")).unwrap()[..8],
        b"GDDMETA2"
    );

    // Переключение current -> backup, next -> current.
    let (ok, out, err) = run(&[
        "--index-dir",
        &current_s,
        "promote-v2",
        "--next-dir",
        &next_s,
        "--backup-dir",
        &backup_s,
    ]);
    assert!(ok, "promote-v2: {err}\n{out}");
    assert!(backup.exists(), "бэкап старого индекса создан");
    assert!(!next.exists(), "кандидат переехал в current");
    assert!(has_path_suffix(
        &search_json(&current, "contentcopy"),
        "zebracopyone.txt"
    ));

    // Откат backup -> current, текущий (v2) сохраняется в failed.
    let (ok, out, err) = run(&[
        "--index-dir",
        &current_s,
        "rollback-v2",
        "--backup-dir",
        &backup_s,
        "--failed-dir",
        &failed_s,
    ]);
    assert!(ok, "rollback-v2: {err}\n{out}");
    assert!(failed.exists(), "откатываемый каталог сохранён");
    assert!(!backup.exists(), "бэкап вернулся в current");
    assert!(has_path_suffix(
        &search_json(&current, "contentcopy"),
        "zebracopyone.txt"
    ));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v3_streaming_dedup_stores_content_once_and_promotes_on_delete() {
    let base = temp_dir("v3stream");
    let corpus = base.join("corpus");
    let index = base.join("index");
    let next = base.join("next");
    let dup1 = corpus.join("dup_a").join("zebracopyone.txt");
    let dup2 = corpus.join("dup_b").join("zebracopytwo.txt");
    std::fs::create_dir_all(dup1.parent().unwrap()).unwrap();
    std::fs::create_dir_all(dup2.parent().unwrap()).unwrap();
    std::fs::write(&dup1, "v3streamphrasemarker общий дубликат").unwrap();
    std::fs::write(&dup2, "v3streamphrasemarker общий дубликат").unwrap();
    std::fs::write(corpus.join("uniqueod.txt"), "уникальнv3unique").unwrap();

    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "индексация v3: {err}\n{out}");
    assert!(
        index.join("docs_dups.bin").exists(),
        "сайдкар дубликатов создан"
    );
    let fresh_meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(index.join("tantivy").join("meta.json")).unwrap())
            .unwrap();
    assert_eq!(
        fresh_meta["index_settings"]["docstore_compression"], "zstd(compression_level=1)",
        "V4 включён по умолчанию для новых индексов"
    );
    assert_eq!(fresh_meta["index_settings"]["docstore_blocksize"], 32768);
    let dups = poiskovik::storage::load_dups(&index);
    assert!(
        dups.values().any(|g| g.len() == 2
            && g.iter().any(|p| p.ends_with("zebracopyone.txt"))
            && g.iter().any(|p| p.ends_with("zebracopytwo.txt"))),
        "группа дубликатов в сайдкаре: {dups:?}"
    );

    // В свежем V5-индексе content не хранится в docstore, а лежит во внешнем
    // content store: два уникальных непустых текста (дубль + уникальный файл).
    {
        use tantivy::schema::Value as _;
        let raw = tantivy::Index::open_in_dir(index.join("tantivy")).unwrap();
        let reader = raw.reader().unwrap();
        let searcher = reader.searcher();
        let content_field = raw.schema().get_field("content").unwrap();
        let mut total = 0usize;
        let mut stored_nonempty = 0usize;
        for seg in searcher.segment_readers() {
            let store = seg.get_store_reader(2).unwrap();
            for doc in store.iter::<tantivy::TantivyDocument>(seg.alive_bitset()) {
                let doc = doc.unwrap();
                total += 1;
                if !doc
                    .get_first(content_field)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .is_empty()
                {
                    stored_nonempty += 1;
                }
            }
        }
        assert_eq!(total, 3, "все три документа в индексе");
        assert_eq!(
            stored_nonempty, 0,
            "V5: content не должен храниться в docstore Tantivy"
        );
        assert_eq!(
            poiskovik::storage::ContentStore::load(&index).len(),
            2,
            "content store хранит текст один раз на уникальный hash"
        );
    }

    let hits = search_json(&index, "v3streamphrasemarker");
    let grouped = hits
        .iter()
        .find(|h| h["copies"].as_u64().unwrap_or(0) >= 2)
        .expect("группа дубликатов в выдаче");
    assert!(
        hit_paths(std::slice::from_ref(grouped))
            .iter()
            .any(|p| p.ends_with("zebracopyone.txt")),
        "канон в выдаче: {grouped:?}"
    );
    assert!(
        hit_paths(std::slice::from_ref(grouped))
            .iter()
            .any(|p| p.ends_with("zebracopytwo.txt")),
        "копия в duplicate_paths: {grouped:?}"
    );
    let copy_hits = search_json(&index, "zebracopytwo");
    let copy = copy_hits
        .iter()
        .find(|h| {
            h["path"]
                .as_str()
                .is_some_and(|p| p.ends_with("zebracopytwo.txt"))
        })
        .expect("поиск по имени metadata-only копии");
    assert!(
        !copy["snippet"].as_str().unwrap_or("").is_empty(),
        "сниппет копии не пустой: {copy:?}"
    );

    // Кандидат v3 собирается из дедуп-индекса без потери путей/поиска.
    let index_s = index.to_string_lossy().into_owned();
    let next_s = next.to_string_lossy().into_owned();
    let (ok, out, err) = run(&["--index-dir", &index_s, "prepare-v3", "--next-dir", &next_s]);
    assert!(ok, "prepare-v3: {err}\n{out}");
    assert!(out.contains("Кандидат v3 готов"), "вывод: {out}");
    assert!(next.join("docs_dups.bin").exists());
    assert!(has_path_suffix(
        &search_json(&next, "v3streamphrasemarker"),
        "zebracopyone.txt"
    ));

    // Удаляем канонический dup1: dup2 должен стать каноном старого контента.
    std::fs::remove_file(&dup1).unwrap();
    let (ok, out, err) = index_dir(&index, &corpus);
    assert!(ok, "переиндексация после удаления: {err}\n{out}");
    let hits = search_json(&index, "v3streamphrasemarker");
    assert!(
        has_path_suffix(&hits, "zebracopytwo.txt"),
        "после удаления канона контент найден у копии: {hits:?}"
    );
    assert!(!has_path_suffix(&hits, "zebracopyone.txt"));
    assert!(
        poiskovik::storage::load_dups(&index).is_empty(),
        "у оставшегося одиночного документа нет группы дубликатов"
    );
    let _ = std::fs::remove_dir_all(&base);
}

fn store_dir_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(dir.join("tantivy")) {
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "store") {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

#[test]
fn v4_zstd_candidate_keeps_contract_and_ab_compresses_docstore() {
    let base = temp_dir("v4");
    let corpus = base.join("corpus");
    let lz4 = base.join("lz4");
    let zstd = base.join("zstd");
    std::fs::create_dir_all(&corpus).unwrap();
    let para = "проектная документация дороги alpha adjacent beta projectmarker \
                пояснительная записка смета раздел участок километр мост труба насыпь \
                покрытие разметка освещение водоток геодезия изыскания ";
    for i in 0..40 {
        let mut text = String::new();
        for r in 0..80 {
            text.push_str(para);
            text.push_str(&format!(" file{i:03} block{r:03}\n"));
        }
        std::fs::write(corpus.join(format!("doc_{i:03}.txt")), text).unwrap();
    }
    std::fs::write(corpus.join("dup_a.txt"), "v4dupmarker повторяющийся текст").unwrap();
    std::fs::write(corpus.join("dup_b.txt"), "v4dupmarker повторяющийся текст").unwrap();
    let (ok, out, err) = index_dir(&lz4, &corpus);
    assert!(ok, "LZ4 индексация: {err}\n{out}");

    // Честный A/B: сравниваем с V3-кандидатом LZ4 (тоже merge/dedup),
    // чтобы отделить эффект zstd от эффекта слияния сегментов.
    let lz4_merged = base.join("lz4_merged");
    let lz4_s = lz4.to_string_lossy().into_owned();
    let lz4_merged_s = lz4_merged.to_string_lossy().into_owned();
    let zstd_s = zstd.to_string_lossy().into_owned();
    let (ok, out, err) = run(&[
        "--index-dir",
        &lz4_s,
        "prepare-v3",
        "--next-dir",
        &lz4_merged_s,
    ]);
    assert!(ok, "prepare-v3 (LZ4 baseline): {err}\n{out}");
    let (ok, out, err) = run(&[
        "--index-dir",
        &lz4_merged_s,
        "prepare-v4",
        "--next-dir",
        &zstd_s,
        "--zstd-level",
        "1",
        "--block-size",
        "32768",
    ]);
    assert!(ok, "prepare-v4: {err}\n{out}");
    assert!(out.contains("Кандидат v4 готов"), "вывод: {out}");
    let meta_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(zstd.join("tantivy").join("meta.json")).unwrap())
            .unwrap();
    assert_eq!(
        meta_json["index_settings"]["docstore_compression"],
        "zstd(compression_level=1)"
    );
    assert_eq!(meta_json["index_settings"]["docstore_blocksize"], 32768);

    // Hit-set и сниппеты идентичны LZ4-индексу; дубликаты сгруппированы.
    let search_n = |index: &Path, q: &str| -> Vec<Value> {
        let idx = index.to_string_lossy().into_owned();
        let (ok, out, err) = run(&["--index-dir", &idx, "search", q, "-n", "100", "--json"]);
        assert!(ok, "поиск '{q}' не выполнен: {err}\n{out}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("невалидный JSON поиска: {e}\n{out}"))
    };
    let queries = [
        "projectmarker",
        "\"alpha adjacent\"",
        "v4dupmarker",
        "file017",
        "filetype:txt",
    ];
    for q in queries {
        let left = search_n(&lz4_merged, q);
        let right = search_n(&zstd, q);
        let view = |hits: &[Value]| -> Vec<(String, String, u64)> {
            let mut rows: Vec<(String, String, u64)> = hits
                .iter()
                .map(|h| {
                    (
                        h["path"].as_str().unwrap_or("").to_string(),
                        h["snippet"].as_str().unwrap_or("").to_string(),
                        h["copies"].as_u64().unwrap_or(0),
                    )
                })
                .collect();
            rows.sort();
            rows
        };
        assert_eq!(
            view(&left),
            view(&right),
            "hit-set/snippets для запроса '{q}'"
        );
    }

    // A/B замер p95 по нескольким классам запросов (печать для отчёта).
    use poiskovik::search::SearchOptions;
    use poiskovik::search::tantivy_engine::TantivyEngine;
    let lz4_engine = TantivyEngine::open(&lz4_merged).expect("lz4 engine");
    let zstd_engine = TantivyEngine::open(&zstd).expect("zstd engine");
    let bench_queries = [
        "projectmarker",
        "file017",
        "\"alpha adjacent\"",
        "v4dupmarker",
    ];
    for q in bench_queries {
        let p95 = |engine: &TantivyEngine| -> u128 {
            let mut times = Vec::with_capacity(25);
            for _ in 0..25 {
                let t = std::time::Instant::now();
                let _ = engine.search(
                    q,
                    &SearchOptions {
                        limit: 10,
                        ..Default::default()
                    },
                );
                times.push(t.elapsed().as_micros());
            }
            times.sort_unstable();
            times[times.len() * 95 / 100]
        };
        let l = p95(&lz4_engine);
        let z = p95(&zstd_engine);
        eprintln!("v4 A/B '{q}': lz4 p95={l}us zstd p95={z}us");
    }
    let lz4_store = store_dir_bytes(&lz4_merged);
    let zstd_store = store_dir_bytes(&zstd);
    eprintln!("v4 A/B .store: lz4={lz4_store} zstd={zstd_store}");
    assert!(
        zstd_store <= lz4_store,
        "zstd .store должен быть не больше LZ4: {zstd_store} vs {lz4_store}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v5_external_content_store_migration_promote_and_rollback() {
    use poiskovik::core::{Category, Document};
    let base = temp_dir("v5");
    let source = base.join("stored");
    let next5 = base.join("next5");
    let backup = base.join("backup");
    let failed = base.join("failed");
    let mk = |path: &str, content: &str, size: u64| Document {
        id: 0,
        path: path.to_string(),
        file_name: path.rsplit('\\').next().unwrap_or(path).to_string(),
        category: Category::Text,
        size,
        mtime_ms: 123,
        title: None,
        content: content.to_string(),
        email: None,
    };
    let dup_content = "v5migratemarker общий дублирующийся текст ".repeat(30);
    let phrase_content = "alphaone betatwo gammauniquephraзе ".repeat(20);
    let long_content = "проектная документация дороги мост труба насыпь ".repeat(500);
    let docs = vec![
        mk("C:\\v5\\dup_a.txt", &dup_content, dup_content.len() as u64),
        mk("C:\\v5\\dup_b.txt", &dup_content, dup_content.len() as u64),
        mk(
            "C:\\v5\\phrase.txt",
            &phrase_content,
            phrase_content.len() as u64,
        ),
        mk("C:\\v5\\long.txt", &long_content, long_content.len() as u64),
    ];
    poiskovik::search::tantivy_engine::update(&source, &docs, true).expect("stored-индекс");
    // V2-индекс из update хранит content в docstore.
    let (ok, out, err) = run(&[
        "--index-dir",
        &source.to_string_lossy(),
        "prepare-v5",
        "--next-dir",
        &next5.to_string_lossy(),
        "--zstd-level",
        "1",
        "--block-size",
        "32768",
    ]);
    assert!(ok, "prepare-v5: {err}\n{out}");
    assert!(out.contains("Кандидат v5 готов"), "вывод: {out}");
    assert!(next5.join("docs_content.dat").exists());
    assert!(next5.join("docs_content.idx").exists());
    assert!(next5.join("docs_dups.bin").exists());
    {
        // Читатель держит открытый docs_content.dat; на Windows его нужно
        // закрыть до атомарного переключения next -> current.
        let store = poiskovik::storage::ContentStore::load(&next5);
        assert_eq!(store.len(), 3, "три уникальных непустых content в стор");
    }

    // Сырой docstore кандидата не содержит content, все 4 документа на месте.
    {
        use tantivy::schema::Value as _;
        let raw = tantivy::Index::open_in_dir(next5.join("tantivy")).unwrap();
        let reader = raw.reader().unwrap();
        let searcher = reader.searcher();
        let content_field = raw.schema().get_field("content").unwrap();
        let mut total = 0usize;
        let mut stored_nonempty = 0usize;
        for seg in searcher.segment_readers() {
            let store = seg.get_store_reader(2).unwrap();
            for doc in store.iter::<tantivy::TantivyDocument>(seg.alive_bitset()) {
                let doc = doc.unwrap();
                total += 1;
                if !doc
                    .get_first(content_field)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .is_empty()
                {
                    stored_nonempty += 1;
                }
            }
        }
        assert_eq!(total, 4);
        assert_eq!(stored_nonempty, 0, "content вынесен из docstore");
    }
    // Сжатие content store: заметно меньше исходного объёма уникальных текстов.
    let raw_unique_bytes = (dup_content.len() + phrase_content.len() + long_content.len()) as u64;
    let dat_bytes = std::fs::metadata(next5.join("docs_content.dat"))
        .unwrap()
        .len();
    assert!(
        dat_bytes < raw_unique_bytes,
        "zstd content store должен сжимать текст: {dat_bytes} vs {raw_unique_bytes}"
    );

    // Hit-set и сниппеты совпадают со stored-индексом.
    let search_n = |index: &Path, q: &str| -> Vec<Value> {
        let idx = index.to_string_lossy().into_owned();
        let (ok, out, err) = run(&["--index-dir", &idx, "search", q, "-n", "100", "--json"]);
        assert!(ok, "поиск '{q}' не выполнен: {err}\n{out}");
        serde_json::from_str(&out).unwrap()
    };
    for q in [
        "v5migratemarker",
        "\"alphaone betatwo\"",
        "gammauniquephraзе",
        "phrase.txt",
    ] {
        let view = |hits: &[Value]| {
            let mut rows: Vec<(String, String, u64)> = hits
                .iter()
                .map(|h| {
                    let mut group = vec![h["path"].as_str().unwrap_or("").to_string()];
                    if let Some(dups) = h["duplicate_paths"].as_array() {
                        for p in dups {
                            if let Some(s) = p.as_str() {
                                group.push(s.to_string());
                            }
                        }
                    }
                    group.sort();
                    (
                        group.join("|"),
                        h["snippet"].as_str().unwrap_or("").to_string(),
                        h["copies"].as_u64().unwrap_or(0),
                    )
                })
                .collect();
            rows.sort();
            rows
        };
        assert_eq!(
            view(&search_n(&source, q)),
            view(&search_n(&next5, q)),
            "parity V5 для '{q}'"
        );
    }
    let hits = search_n(&next5, "v5migratemarker");
    let group = hits
        .iter()
        .find(|h| h["copies"].as_u64().unwrap_or(0) >= 2)
        .expect("группа дубликатов V5");
    assert!(
        hit_paths(std::slice::from_ref(group))
            .iter()
            .any(|p| p.ends_with("dup_b.txt"))
    );

    let source_s = source.to_string_lossy().into_owned();
    let next5_s = next5.to_string_lossy().into_owned();
    let backup_s = backup.to_string_lossy().into_owned();
    let failed_s = failed.to_string_lossy().into_owned();
    let (ok, out, err) = run(&[
        "--index-dir",
        &source_s,
        "promote-v5",
        "--next-dir",
        &next5_s,
        "--backup-dir",
        &backup_s,
    ]);
    assert!(ok, "promote-v5: {err}\n{out}");
    assert!(source.join("docs_content.idx").exists());
    assert!(has_path_suffix(
        &search_json(&source, "v5migratemarker"),
        "dup_a.txt"
    ));
    let (ok, out, err) = run(&[
        "--index-dir",
        &source_s,
        "rollback-v5",
        "--backup-dir",
        &backup_s,
        "--failed-dir",
        &failed_s,
    ]);
    assert!(ok, "rollback-v5: {err}\n{out}");
    assert!(failed.exists());
    assert!(!backup.exists());
    assert!(has_path_suffix(
        &search_json(&source, "v5migratemarker"),
        "dup_a.txt"
    ));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn streaming_resume_skips_cursor_prefix_and_keeps_unchanged_meta() {
    let base = temp_dir("resume_cursor");
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).unwrap();
    for i in 0..40 {
        std::fs::write(
            corpus.join(format!("doc{i:02}.txt")),
            format!("resume cursor marker doc {i} unique text"),
        )
        .unwrap();
    }
    let roots = vec![corpus.to_string_lossy().into_owned()];
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = poiskovik::indexer::ScanProgress::default();
    poiskovik::indexer::streaming::index_folders_streaming(&index, &roots, &progress, &cancel)
        .unwrap();
    let first = poiskovik::storage::load_docs_meta(&index);
    assert_eq!(first.len(), 40);
    assert!(!index.join("scan_candidates.bin").exists());

    // Имитируем прерванный скан после 32 из 40 файлов: список сохранён,
    // курсор указывает на 32, часть счётчиков уже накоплена.
    let mut files: Vec<PathBuf> = (0..40)
        .map(|i| corpus.join(format!("doc{i:02}.txt")))
        .collect();
    files.sort();
    poiskovik::storage::save_scan_list(&index, &roots, &files).unwrap();
    let info =
        poiskovik::storage::load_scan_list_info(&index, &roots, i64::MAX).expect("scan list info");
    assert_eq!(info.files.len(), 40);
    poiskovik::storage::save_scan_progress(
        &index,
        &poiskovik::storage::ScanProgressState {
            version: poiskovik::storage::SCAN_PROGRESS_VERSION,
            roots: roots.clone(),
            saved_at_ms: info.saved_at_ms,
            checksum: info.checksum,
            files_count: 40,
            cursor: 32,
            processed_files: 32,
            reused: 5,
            appended: 0,
            errors: 0,
            current: None,
            state: "paused".to_string(),
            updated_at_ms: 1,
        },
    )
    .unwrap();

    let progress2 = poiskovik::indexer::ScanProgress::default();
    let summary =
        poiskovik::indexer::streaming::index_folders_streaming(&index, &roots, &progress2, &cancel)
            .unwrap();
    assert!(!summary.cancelled);
    assert_eq!(summary.reused, 5 + 8, "курсор должен пропустить 32 файла");
    assert_eq!(summary.processed_files, 40);
    assert_eq!(summary.documents, 40);
    assert!(
        !index.join("poiskovik-scan-progress.json").exists(),
        "после завершения курсор удалён"
    );
    assert!(!index.join("scan_candidates.bin").exists());
    assert_eq!(poiskovik::storage::load_docs_meta(&index).len(), 40);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn streaming_cancel_compacts_meta_and_keeps_resume_state() {
    let base = temp_dir("cancel_resume");
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).unwrap();
    for i in 0..3 {
        std::fs::write(
            corpus.join(format!("cancel{i}.txt")),
            format!("cancel resume marker {i}"),
        )
        .unwrap();
    }
    let roots = vec![corpus.to_string_lossy().into_owned()];
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = poiskovik::indexer::ScanProgress::default();
    poiskovik::indexer::streaming::index_folders_streaming(&index, &roots, &progress, &cancel)
        .unwrap();
    let mut files = vec![
        corpus.join("cancel0.txt"),
        corpus.join("cancel1.txt"),
        corpus.join("cancel2.txt"),
    ];
    files.sort();
    poiskovik::storage::save_scan_list(&index, &roots, &files).unwrap();

    // Отменяем до обработки первого чанка: ветка cancel должна оставить
    // список и курсор, но свернуть docs_meta.log в компактный docs_meta.bin.
    let cancel_now = std::sync::atomic::AtomicBool::new(true);
    let progress2 = poiskovik::indexer::ScanProgress::default();
    let summary = poiskovik::indexer::streaming::index_folders_streaming(
        &index,
        &roots,
        &progress2,
        &cancel_now,
    )
    .unwrap();
    assert!(summary.cancelled);
    assert_eq!(summary.processed_files, 0);
    assert!(
        index.join("scan_candidates.bin").exists(),
        "список сохранён"
    );
    let state = poiskovik::storage::load_scan_progress(&index).expect("курсор сохранён");
    assert_eq!(state.state, "paused");
    assert_eq!(state.cursor, 0);
    assert_eq!(state.files_count, 3);
    assert!(
        !index.join("docs_meta.log").exists(),
        "docs_meta.log должен быть скомпактизирован при отмене"
    );
    assert_eq!(poiskovik::storage::load_docs_meta(&index).len(), 3);

    // Компактизация по требованию сохраняет курсор/список и делает бэкап.
    let backup = base.join("compact-backup");
    let report = poiskovik::storage::compact_meta(&index, &backup).unwrap();
    assert_eq!(report.documents, 3);
    assert!(backup.join("docs_meta.bin").exists());
    assert!(backup.join("scan_candidates.bin").exists());
    assert!(backup.join("poiskovik-scan-progress.json").exists());
    assert!(poiskovik::storage::load_scan_progress(&index).is_some());
    assert!(poiskovik::storage::load_scan_list_info(&index, &roots, i64::MAX).is_some());
    let _ = std::fs::remove_dir_all(&base);
}
