use super::*;

fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("corpus")
}

#[test]
fn keep_previous_text_only_when_new_is_empty() {
    let prev = Document {
        id: 0,
        path: "C:\\t\\a.txt".into(),
        file_name: "a.txt".into(),
        category: crate::core::Category::Text,
        size: 10,
        mtime_ms: 1,
        title: None,
        content: "важный текст".into(),
        email: None,
    };
    let empty = parsers::Extracted::default();
    assert!(
        keep_previous_text(&empty, 10, &prev),
        "текст должен сохраниться"
    );
    assert!(
        !keep_previous_text(&empty, 0, &prev),
        "пустой файл — очищаем"
    );
    let mut no_prev_text = prev.clone();
    no_prev_text.content.clear();
    assert!(!keep_previous_text(&empty, 10, &no_prev_text));
}

#[test]
fn mbox_becomes_separate_documents() {
    let dir = std::env::temp_dir().join("poiskovik_mbox_docs");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("mail.mbox"),
        "From - Mon Jan 1 00:00:00 2026\nSubject: Alpha mail\nFrom: anna@example.com\n\nzebraalpha тело\n\
         From - Mon Jan 2 00:00:00 2026\nSubject: Beta mail\nFrom: boris@example.com\n\nzebrabeta текст\n",
    )
    .unwrap();
    let config = ScanConfig::with_defaults(vec![dir.clone()]);
    let report = scan(&config);
    assert_eq!(report.errors, 0, "ошибки: {:?}", report.error_samples);
    assert_eq!(
        report.documents.len(),
        2,
        "письма: {:?}",
        report.documents.len()
    );
    assert!(
        report
            .documents
            .iter()
            .all(|d| d.category == Category::Email && d.email.is_some())
    );
    assert!(
        report
            .documents
            .iter()
            .any(|d| d.path.contains("mail.mbox#1"))
    );

    let index = crate::search::Index::build(report.documents);
    let hits = index.search(
        "zebrabeta",
        &crate::search::SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "поиск по второму письму: {hits:?}");
    assert_eq!(hits[0].title, "Beta mail");

    let hits = index.search(
        "from:anna",
        &crate::search::SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "фильтр from: должен работать по письмам");
    assert_eq!(hits[0].title, "Alpha mail");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn broken_zip_keeps_previous_documents() {
    use std::io::Write;
    let dir = std::env::temp_dir().join("poiskovik_zip_broken");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bundle.zip");
    {
        let file = fs::File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("note.txt", opts).unwrap();
        zw.write_all("zebra zip content".as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let config = ScanConfig::with_defaults(vec![dir.clone()]);
    let first = scan(&config);
    assert_eq!(first.documents.len(), 1);
    assert!(first.documents[0].content.contains("zebra zip"));

    // Портим архив (он «временно не читается»).
    fs::write(&path, b"not a zip at all, broken").unwrap();
    let second = scan_incremental(&config, &first.documents);
    assert_eq!(
        second.documents.len(),
        1,
        "документы архива должны сохраниться"
    );
    assert!(
        second.documents[0].content.contains("zebra zip"),
        "текст потерян: {:?}",
        second.documents
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mbox_expands_into_email_documents() {
    let dir = std::env::temp_dir().join("poiskovik_mbox_scan");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("mail.mbox"),
        "From - Mon Nov 24 09:00:00 2026\nSubject: One\nFrom: a@x\n\nbody\n\
         From - Mon Nov 24 10:00:00 2026\nSubject: Two\nFrom: b@x\n\nbody\n",
    )
    .unwrap();
    let report = scan(&ScanConfig::with_defaults(vec![dir.clone()]));
    assert_eq!(
        report.documents.len(),
        2,
        "каждое письмо — отдельный документ"
    );
    assert!(
        report
            .documents
            .iter()
            .all(|d| d.category == crate::core::Category::Email)
    );
    assert!(
        report.documents[0].path.ends_with("mail.mbox#0"),
        "путь: {}",
        report.documents[0].path
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn no_document_limit_by_default() {
    // Искусственного лимита нет: индексируются все найденные файлы.
    assert_eq!(default_max_documents(), usize::MAX);
    assert_eq!(default_content_budget(), u64::MAX);
}

#[test]
fn cancelled_scan_stops_immediately() {
    use std::sync::atomic::AtomicBool;
    let cancel = AtomicBool::new(true);
    let progress = ScanProgress::default();
    let report = scan_incremental_controlled(
        &ScanConfig::with_defaults(vec![corpus_root()]),
        &[],
        &progress,
        Some(&cancel),
    );
    assert!(report.cancelled, "скан должен быть отменён");
    assert!(report.documents.is_empty());
}

#[test]
fn discovered_counter_reports_walk_progress() {
    let progress = ScanProgress::default();
    let report = scan_incremental_with_progress(
        &ScanConfig::with_defaults(vec![corpus_root()]),
        &[],
        &progress,
    );
    assert_eq!(
        progress.discovered(),
        report.files_found,
        "во время обхода счётчик должен совпасть с числом найденных файлов"
    );
}

#[test]
fn heavy_limiter_caps_concurrency() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let limiter = HeavyLimiter::new_default();
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                limiter.run(true, || {
                    let now = active.fetch_add(1, Ordering::Relaxed) + 1;
                    peak.fetch_max(now, Ordering::Relaxed);
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    active.fetch_sub(1, Ordering::Relaxed);
                });
            });
        }
    });
    assert!(
        peak.load(Ordering::Relaxed) <= heavy_limit(),
        "одновременно тяжёлых файлов: {} > {}",
        peak.load(Ordering::Relaxed),
        heavy_limit()
    );
    // Лёгкие файлы лимитер не ограничивает.
    let light_active = AtomicUsize::new(0);
    let light_peak = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                limiter.run(false, || {
                    let now = light_active.fetch_add(1, Ordering::Relaxed) + 1;
                    light_peak.fetch_max(now, Ordering::Relaxed);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    light_active.fetch_sub(1, Ordering::Relaxed);
                });
            });
        }
    });
    assert!(light_peak.load(Ordering::Relaxed) > 1);
}

#[test]
fn stream_file_skips_unchanged_and_reparses_changed() {
    let dir = std::env::temp_dir().join("poiskovik_stream_file");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("note.txt");
    fs::write(&path, "альфа бета").unwrap();
    let config = ScanConfig::with_defaults(vec![dir.clone()]);
    let budget = ContentBudget::new(u64::MAX);
    let mut prev: crate::storage::DocInfoMap = HashMap::new();
    let containers = crate::storage::ContainerMap::new();

    match stream_file(
        &path,
        0,
        &config.skip_extensions,
        &prev,
        &containers,
        &budget,
        None,
    )
    .unwrap()
    {
        StreamFile::Parsed { docs, container } => {
            assert!(container.is_none());
            assert_eq!(docs.len(), 1);
            let doc = &docs[0];
            prev.insert(
                doc.path.clone(),
                crate::storage::DocInfo::from_document(doc, 42),
            );
        }
        StreamFile::Unchanged(_) => panic!("новый файл должен разбираться"),
    }
    match stream_file(
        &path,
        0,
        &config.skip_extensions,
        &prev,
        &containers,
        &budget,
        None,
    )
    .unwrap()
    {
        StreamFile::Unchanged(hash) => assert_eq!(hash, 42, "неизменённый файл пропущен"),
        StreamFile::Parsed { .. } => panic!("неизменённый файл не должен читаться заново"),
    }
    fs::write(&path, "альфа бета гамма").unwrap();
    match stream_file(
        &path,
        0,
        &config.skip_extensions,
        &prev,
        &containers,
        &budget,
        None,
    )
    .unwrap()
    {
        StreamFile::Parsed { docs, .. } => {
            assert_eq!(docs.len(), 1, "изменённый файл разобран")
        }
        StreamFile::Unchanged(_) => panic!("изменённый файл должен разбираться"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stream_file_keeps_old_on_transient_empty_parse() {
    let dir = std::env::temp_dir().join("poiskovik_stream_file_empty");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("doc.txt");
    fs::write(&path, "важный текст маркер").unwrap();
    let config = ScanConfig::with_defaults(vec![dir.clone()]);
    let budget = ContentBudget::new(u64::MAX);
    let containers = crate::storage::ContainerMap::new();
    let mut prev: crate::storage::DocInfoMap = HashMap::new();
    match stream_file(
        &path,
        0,
        &config.skip_extensions,
        &prev,
        &containers,
        &budget,
        None,
    )
    .unwrap()
    {
        StreamFile::Parsed { docs, .. } => {
            let doc = &docs[0];
            assert!(!doc.content.trim().is_empty());
            prev.insert(
                doc.path.clone(),
                crate::storage::DocInfo::from_document(doc, 42),
            );
        }
        StreamFile::Unchanged(_) => panic!("новый файл должен разбираться"),
    }
    // Файл изменён (mtime/size), но декодер видит бинарные данные (NUL) и
    // возвращает пустой текст — старый документ не должен затираться.
    fs::write(&path, b"\0\0binary garbage\0").unwrap();
    match stream_file(
        &path,
        0,
        &config.skip_extensions,
        &prev,
        &containers,
        &budget,
        None,
    )
    .unwrap()
    {
        StreamFile::Unchanged(hash) => assert_eq!(hash, 42, "старая версия сохранена"),
        StreamFile::Parsed { docs, .. } => {
            panic!("пустой разбор не должен затирать: {:?}", docs.len())
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn progress_reports_total_and_done() {
    let progress = ScanProgress::default();
    let report = scan_incremental_with_progress(
        &ScanConfig::with_defaults(vec![corpus_root()]),
        &[],
        &progress,
    );
    let candidates = report.files_found - report.skipped_by_extension;
    assert_eq!(
        progress.total(),
        candidates,
        "total должен быть числом кандидатов"
    );
    assert_eq!(progress.done(), candidates, "все файлы обработаны");
    assert_eq!(progress.fraction(), Some(1.0));
}

#[test]
fn parse_hook_receives_every_batch_and_can_stop() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let progress = ScanProgress::default();
    let files = crawl_candidates(&config, &progress, None).files;
    assert!(!files.is_empty());
    let mut seen = Vec::new();
    let report = scan_incremental_list(
        &config,
        files,
        &[],
        &ScanProgress::default(),
        None,
        &mut |batch| {
            seen.extend(batch.iter().map(|d| d.path.clone()));
            false // просим остановиться после первой порции
        },
    );
    assert!(report.cancelled, "остановка по требованию приёмника");
    assert!(!seen.is_empty(), "приёмник получил документы");
    assert_eq!(
        seen,
        report
            .documents
            .iter()
            .map(|d| d.path.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn scan_progress_current_is_thread_safe() {
    let progress = ScanProgress::default();
    assert_eq!(progress.current(), None);
    std::thread::scope(|scope| {
        for t in 0..4 {
            let progress = &progress;
            scope.spawn(move || {
                for i in 0..200 {
                    progress.set_current(std::path::Path::new(&format!(
                        "C:\\data\\t{t}\\file_{i}.txt"
                    )));
                    if let Some(cur) = progress.current() {
                        assert!(cur.contains("file_"), "текущий файл: {cur}");
                    }
                }
            });
        }
    });
    assert!(progress.current().is_some_and(|s| s.contains("file_")));
}

#[test]
fn progress_fraction_is_none_until_total_known() {
    let progress = ScanProgress::default();
    assert_eq!(progress.fraction(), None);
    assert_eq!(progress.total(), 0);
}

#[test]
fn content_budget_stops_reading_when_exhausted() {
    let budget = ContentBudget::new(10);
    assert!(budget.charge(4));
    assert_eq!(budget.remaining(), 6);
    assert!(
        budget.charge(100),
        "перерасход допустим (последний файл), но бюджет обнуляется"
    );
    assert_eq!(budget.remaining(), 0);
    assert!(!budget.charge(1), "после исчерпания текст не читается");
}

#[test]
fn guarded_catches_parser_panic() {
    let result: io::Result<()> = guarded(|| panic!("тестовая паника парсера"));
    assert!(result.is_err(), "паника должна превращаться в ошибку файла");
}

#[test]
fn zip_contents_become_documents() {
    use std::io::Write;
    let dir = std::env::temp_dir().join("poiskovik_zip_scan");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bundle.zip");
    {
        let file = fs::File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("inner/needle.txt", opts).unwrap();
        zw.write_all("needle zip content".as_bytes()).unwrap();
        zw.start_file("readme.md", opts).unwrap();
        zw.write_all(b"markdown inside zip").unwrap();
        zw.finish().unwrap();
    }
    let config = ScanConfig::with_defaults(vec![dir.clone()]);
    let report = scan(&config);
    assert_eq!(report.errors, 0, "ошибки: {:?}", report.error_samples);
    let names: Vec<&str> = report.documents.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(report.documents.len(), 2, "пути: {names:?}");
    assert!(
        report
            .documents
            .iter()
            .any(|d| d.path.contains("bundle.zip!inner/needle.txt"))
    );
    let index = crate::search::Index::build(report.documents);
    let hits = index.search(
        "needle",
        &crate::search::SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "поиск по содержимому zip: {hits:?}");
    assert!(hits[0].path.contains("bundle.zip!"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scans_corpus_and_filters_skip_extensions() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let report = scan(&config);
    assert_eq!(report.skipped_by_extension, 1, "marker_skip.tmp пропущен");
    assert_eq!(report.errors, 0);
    // Устойчиво к добавлению фикстур: документов = файлов - пропущенных - ошибок.
    assert_eq!(
        report.documents.len() as u64,
        report.files_found - report.skipped_by_extension - report.errors
    );
    assert!(
        !report
            .documents
            .iter()
            .any(|d| d.file_name == "marker_skip.tmp")
    );
    // Известные документы присутствуют.
    for name in [
        "web_page.html",
        "plain_content.txt",
        "otchet.txt",
        "office.docx",
    ] {
        assert!(
            report.documents.iter().any(|d| d.file_name == name),
            "ожидался {name}"
        );
    }
}

#[test]
fn extracts_html_title_and_text() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let report = scan(&config);
    let page = report
        .documents
        .iter()
        .find(|d| d.file_name == "web_page.html")
        .expect("web_page.html проиндексирован");
    assert_eq!(page.title.as_deref(), Some("gadmarc webpage"));
    assert!(page.content.contains("gadmarc in html content"));
}

#[test]
fn indexes_file_content() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let report = scan(&config);
    let doc = report
        .documents
        .iter()
        .find(|d| d.file_name == "plain_content.txt")
        .expect("plain_content.txt проиндексирован");
    assert!(doc.content.contains("gadmarc appears"));
}

#[test]
fn deterministic_order_and_ids() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let a = scan(&config);
    let b = scan(&config);
    let paths_a: Vec<_> = a.documents.iter().map(|d| (&d.id, &d.path)).collect();
    let paths_b: Vec<_> = b.documents.iter().map(|d| (&d.id, &d.path)).collect();
    assert_eq!(paths_a, paths_b);
    // id идут подряд от 0.
    let mut ids: Vec<_> = a.documents.iter().map(|d| d.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, (0..a.documents.len() as u64).collect::<Vec<_>>());
}

#[test]
fn subfolders_are_included() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let report = scan(&config);
    assert!(report.documents.iter().any(|d| d.path.contains("docs")));
}

#[test]
fn incremental_reuses_unchanged_documents() {
    let config = ScanConfig::with_defaults(vec![corpus_root()]);
    let first = scan(&config);
    assert_eq!(first.reused, 0);
    assert!(!first.documents.is_empty());

    let second = scan_incremental(&config, &first.documents);
    assert_eq!(second.reused, second.documents.len() as u64);

    let a: Vec<_> = first
        .documents
        .iter()
        .map(|d| (&d.path, &d.content))
        .collect();
    let b: Vec<_> = second
        .documents
        .iter()
        .map(|d| (&d.path, &d.content))
        .collect();
    assert_eq!(a, b);
}

#[test]
fn empty_content_is_reparsed_on_incremental_scan() {
    let dir = std::env::temp_dir().join("poiskovik_reparse_empty");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("value.txt");
    fs::write(&file, "uniquevalue 42").unwrap();
    let config = ScanConfig::with_defaults(vec![dir.clone()]);
    let first = scan(&config);
    assert_eq!(first.documents.len(), 1);
    // Имитируем документ из старого индекса: текст не был извлечён.
    let mut docs = first.documents.clone();
    docs[0].content.clear();
    docs[0].title = None;
    let second = scan_incremental(&config, &docs);
    assert_eq!(second.reused, 0, "пустой текст должен переразбираться");
    assert!(
        second.documents[0].content.contains("uniquevalue"),
        "текст восстановлен: {}",
        second.documents[0].content
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn disabled_root_documents_are_preserved_on_streaming_rescan() {
    let base = std::env::temp_dir().join(format!("poiskovik_disabled_root_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let a = base.join("a");
    let b = base.join("b");
    let index = base.join("index");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("a.txt"), "активный корень").unwrap();
    fs::write(b.join("b.txt"), "выключенный корень").unwrap();
    let roots = vec![a.display().to_string(), b.display().to_string()];
    let preserved = vec![b.display().to_string()];
    let progress = ScanProgress::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    streaming::index_folders_streaming(&index, &roots, &progress, &cancel).unwrap();
    assert_eq!(crate::storage::load_docs_meta(&index).len(), 2);
    // Удаляем файл из выключенной папки и пересканируем только активную:
    // документ выключенной папки должен остаться в индексе.
    fs::remove_file(b.join("b.txt")).unwrap();
    streaming::index_folders_streaming_preserving(
        &index,
        &[a.display().to_string()],
        &preserved,
        &progress,
        &cancel,
    )
    .unwrap();
    let meta = crate::storage::load_docs_meta(&index);
    assert_eq!(
        meta.len(),
        2,
        "документ выключенной папки сохранён: {:?}",
        meta.keys().collect::<Vec<_>>()
    );
    assert!(meta.contains_key(&a.join("a.txt").display().to_string()));
    assert!(meta.contains_key(&b.join("b.txt").display().to_string()));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn nested_roots_can_be_disabled_independently() {
    let base = std::env::temp_dir().join(format!(
        "poiskovik_nested_roots_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&base);
    let parent = base.join("parent");
    let child = parent.join("child");
    let index = base.join("index");
    fs::create_dir_all(&child).unwrap();
    let parent_file = parent.join("root.txt");
    let child_file = child.join("child.txt");
    fs::write(&parent_file, "родительский файл").unwrap();
    fs::write(&child_file, "дочерний файл").unwrap();
    let parent_root = parent.display().to_string();
    let child_root = child.display().to_string();
    let roots = vec![parent_root.clone(), child_root.clone()];
    let progress = ScanProgress::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    streaming::index_folders_streaming(&index, &roots, &progress, &cancel).unwrap();
    let initial = crate::storage::load_docs_meta(&index);
    assert_eq!(initial.len(), 2);

    // Выключен родитель, но дочерний корень остаётся активным: дочерний файл
    // обновляется/добавляется, а остальное содержимое родителя сохраняется.
    fs::write(&parent_file, "родительский файл изменён").unwrap();
    let added_child = child.join("new.txt");
    fs::write(&added_child, "новый дочерний файл").unwrap();
    streaming::index_folders_streaming_preserving(
        &index,
        std::slice::from_ref(&child_root),
        std::slice::from_ref(&parent_root),
        &progress,
        &cancel,
    )
    .unwrap();
    let meta = crate::storage::load_docs_meta(&index);
    let parent_key = parent_file.display().to_string();
    let initial_parent_hash = initial.get(&parent_key).expect("родитель в индексе").hash;
    let parent_after = meta.get(&parent_key).expect("родитель сохранён");
    assert_eq!(
        parent_after.hash, initial_parent_hash,
        "файл выключенного родителя не переиндексирован"
    );
    assert!(meta.contains_key(&child_file.display().to_string()));
    assert!(meta.contains_key(&added_child.display().to_string()));

    // Теперь наоборот: активен родитель, выключен вложенный дочерний корень.
    // Дочерние документы сохраняются, новый дочерний файл не индексируется,
    // а активный родительский файл обновляется.
    let child_hash_before = meta
        .get(&child_file.display().to_string())
        .expect("дочерний в индексе")
        .hash;
    let root_after_first = meta.get(&parent_key).expect("родитель в индексе").hash;
    fs::write(&parent_file, "родительский файл ещё раз изменён").unwrap();
    fs::write(&child_file, "дочерний файл изменён").unwrap();
    let added_child2 = child.join("new2.txt");
    fs::write(&added_child2, "второй новый дочерний файл").unwrap();
    streaming::index_folders_streaming_preserving(
        &index,
        std::slice::from_ref(&parent_root),
        std::slice::from_ref(&child_root),
        &progress,
        &cancel,
    )
    .unwrap();
    let meta2 = crate::storage::load_docs_meta(&index);
    assert_eq!(
        meta2
            .get(&child_file.display().to_string())
            .expect("дочерний сохранён")
            .hash,
        child_hash_before,
        "выключенный дочерний файл не переиндексирован"
    );
    assert!(!meta2.contains_key(&added_child2.display().to_string()));
    assert_ne!(
        meta2.get(&parent_key).expect("родитель обновлён").hash,
        root_after_first,
        "активный родительский файл обновляется"
    );
    let _ = fs::remove_dir_all(&base);
}
