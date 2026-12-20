use super::*;
use crate::core::Category;

fn sample() -> Vec<Document> {
    vec![Document {
        id: 0,
        path: "C:\\a\\b.txt".into(),
        file_name: "b.txt".into(),
        category: Category::Text,
        size: 5,
        mtime_ms: 123,
        title: None,
        content: "hello".into(),
        email: None,
    }]
}

fn temp_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("poiskovik_store_{tag}_{}", std::process::id()))
}

#[test]
fn bincode_schema_zero_is_rejected_but_json_fallback_works() {
    let dir = temp_dir("schema_zero");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // index.bin со схемой 0 (без версии) — не читаем.
    {
        let file = File::create(dir.join(INDEX_BIN)).unwrap();
        let mut writer = BufWriter::new(file);
        let payload = IndexBinRef {
            schema: 0,
            version: "0",
            saved_at_ms: 0,
            documents: &sample(),
        };
        encode_bin(&mut writer, &payload).unwrap();
        writer.flush().unwrap();
    }
    assert!(matches!(load_outcome(&dir), LoadOutcome::Corrupt(_)));

    // Legacy JSON остаётся запасным вариантом.
    let legacy = IndexFile {
        schema: 2,
        version: "0.0.1".into(),
        saved_at_ms: 1,
        documents: sample(),
    };
    fs::write(dir.join(INDEX_JSON), serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(matches!(load_outcome(&dir), LoadOutcome::Loaded(_)));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stats_reports_missing_or_stale_meta() {
    let dir = temp_dir("stats_meta");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // Нет ни индекса, ни meta.
    assert!(stats(&dir).unwrap().is_none());

    // Индекс есть, meta нет — синтетическая статистика с предупреждением (schema 0).
    fs::write(dir.join(INDEX_BIN), b"binary").unwrap();
    let s = stats(&dir).unwrap().unwrap();
    assert!(s.index_present);
    assert_eq!(s.schema, 0);
    assert_eq!(s.documents, 0);

    // Нормальное сохранение — схема текущая.
    save(&dir, &sample()).unwrap();
    let s = stats(&dir).unwrap().unwrap();
    assert_eq!(s.schema, SCHEMA_VERSION);
    assert_eq!(s.documents, 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_settings_default_auto_index_on() {
    let dir = temp_dir("settings_legacy");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // Старый файл без поля auto_index: автообновление по умолчанию включено.
    fs::write(dir.join(settings::SETTINGS_FILE), br#"{"roots":["C:\\a"]}"#).unwrap();
    let settings = load_settings(&dir);
    assert_eq!(settings.roots, vec!["C:\\a".to_string()]);
    assert!(settings.auto_index);
    assert!(
        !settings.pause_on_active,
        "фоновая индексация по умолчанию не должна отменяться при активности"
    );
    assert!(settings.prevent_sleep);
    assert!(settings.autostart, "автозапуск по умолчанию включён");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn roots_normalize_dedupe_and_cover_paths() {
    #[cfg(windows)]
    {
        assert_eq!(normalize_root_path(" c:/WORK/ "), "c:\\WORK");
        assert_eq!(normalize_root_path("C:"), "C:\\");
        assert_eq!(normalize_root_path("C:\\"), "C:\\");
        assert_eq!(
            normalize_root_path("\\\\server\\share\\"),
            "\\\\server\\share"
        );
        let roots = vec![
            "C:\\".to_string(),
            "c:/".to_string(),
            "C:\\Users\\me".to_string(),
            "C:\\Work\\".to_string(),
            "c:\\work".to_string(),
        ];
        let deduped = dedupe_roots(&roots);
        assert_eq!(deduped, vec!["C:\\", "C:\\Users\\me", "C:\\Work"]);
        assert!(root_covers("C:\\", "C:\\Users\\me"));
        assert!(root_covers("C:\\Work", "c:/work/sub"));
        assert!(root_covers("C:\\Work", "C:\\Work"), "точное совпадение");
        assert!(!root_covers("C:\\Work", "C:\\Workshop"));
        assert!(!root_covers("C:\\Work", "D:\\Work"));
    }
    #[cfg(not(windows))]
    {
        assert_eq!(normalize_root_path("/data/docs/"), "/data/docs");
        assert_eq!(normalize_root_path("/"), "/");
        let deduped = dedupe_roots(&["/data/docs".into(), "/data/docs/".into()]);
        assert_eq!(deduped, vec!["/data/docs"]);
        assert!(root_covers("/data", "/data/docs"));
        assert!(root_covers("/", "/data"));
        assert!(!root_covers("/data", "/database"));
    }
}

#[test]
fn default_roots_point_to_existing_directories() {
    let roots = default_index_roots();
    assert!(!roots.is_empty(), "должны быть корни по умолчанию");
    let mut unique = roots.clone();
    unique.sort();
    let count = unique.len();
    unique.dedup();
    assert_eq!(
        unique.len(),
        count,
        "корни по умолчанию не должны повторяться"
    );
    for root in &roots {
        assert!(
            Path::new(root).is_dir(),
            "корень по умолчанию должен существовать: {root}"
        );
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    if let Some(home) = home {
        let home = home.display().to_string();
        assert!(
            roots.iter().any(|r| r.eq_ignore_ascii_case(&home)),
            "папка пользователя {home} должна быть в корнях отдельно"
        );
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        const DRIVE_REMOVABLE: u32 = 2;
        const DRIVE_FIXED: u32 = 3;
        let drives = settings::local_drive_roots();
        assert!(
            !drives.is_empty(),
            "должен найтись хотя бы один локальный диск"
        );
        for drive in &drives {
            assert!(
                roots.iter().any(|r| r.eq_ignore_ascii_case(drive)),
                "локальный диск {drive} должен предлагаться по умолчанию"
            );
        }
        for root in &roots {
            if root.len() == 3 && root.ends_with(":\\") {
                let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
                // SAFETY: wide — валидная NUL-терминированная строка.
                let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
                assert!(
                    kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE,
                    "сетевые/CD-приводы не должны попадать в корни: {root} (тип {kind})"
                );
            }
        }
    }
}

fn doc(path: &str, content: &str) -> Document {
    Document {
        id: 0,
        path: path.into(),
        file_name: path.rsplit(['\\', '/']).next().unwrap_or(path).into(),
        category: Category::Text,
        size: content.len() as u64,
        mtime_ms: 1,
        title: None,
        content: content.into(),
        email: None,
    }
}

#[test]
fn partial_scan_does_not_drop_unscanned_documents() {
    let previous = vec![
        doc("C:\\a.txt", "старый"),
        doc("C:\\b.txt", "не сканировался"),
    ];
    // Прерванный проход успел разобрать только `a.txt` (изменён).
    let scanned = vec![doc("C:\\a.txt", "новый")];
    let merged = merge_partial(scanned, previous);
    assert_eq!(merged.len(), 2, "документ вне прохода должен остаться");
    let a = merged.iter().find(|d| d.path == "C:\\a.txt").expect("a");
    assert_eq!(a.content, "новый");
    assert_eq!(a.id, 0);
    let b = merged.iter().find(|d| d.path == "C:\\b.txt").expect("b");
    assert_eq!(b.id, 1, "идентификаторы перенумерованы");
}

#[test]
fn full_scan_drops_deleted_documents() {
    let previous = vec![doc("C:\\a.txt", "1"), doc("C:\\gone.txt", "2")];
    let scanned = vec![doc("C:\\a.txt", "1")];
    let merged = merge_scanned(scanned, previous);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].path, "C:\\a.txt");
}

#[test]
fn scan_list_roundtrip_and_root_mismatch() {
    let dir = temp_dir("scan_list");
    let _ = fs::remove_dir_all(&dir);
    let roots = vec!["N:\\Данные".to_string()];
    let files = vec![
        PathBuf::from("N:\\Данные\\a.dwg"),
        PathBuf::from("N:\\Данные\\b.pdf"),
    ];
    save_scan_list(&dir, &roots, &files).unwrap();
    let loaded = load_scan_list(&dir, &["n:\\Данные\\".to_string()], 60_000).expect("список");
    assert_eq!(loaded, files);
    assert!(
        load_scan_list(&dir, &["N:\\Другое".to_string()], 60_000).is_none(),
        "другие корни — список не подходит"
    );
    assert!(
        load_scan_list(&dir, &roots, -1).is_none(),
        "устаревший список отбрасывается"
    );
    clear_scan_list(&dir);
    assert!(load_scan_list(&dir, &roots, 60_000).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn journal_is_applied_over_index_and_cleared_by_save() {
    let dir = temp_dir("journal");
    let _ = fs::remove_dir_all(&dir);
    save(&dir, &[doc("C:\\a.txt", "старый"), doc("C:\\b.txt", "b")]).unwrap();
    // Незавершённый проход: новинка и изменённый файл.
    append_documents(
        &dir,
        &[doc("C:\\c.txt", "новый"), doc("C:\\a.txt", "обновлён")],
    )
    .unwrap();
    match load_outcome(&dir) {
        LoadOutcome::Loaded(docs) => {
            assert_eq!(docs.len(), 3, "журнал добавляет новые документы");
            let a = docs.iter().find(|d| d.path == "C:\\a.txt").expect("a");
            assert_eq!(a.content, "обновлён");
        }
        other => panic!("индекс должен читаться: {other:?}"),
    }
    // Полное сохранение поглощает журнал.
    save(&dir, &[doc("C:\\a.txt", "обновлён")]).unwrap();
    assert!(load_journal(&dir).is_empty(), "журнал очищен после save");
    let loaded = match load_outcome(&dir) {
        LoadOutcome::Loaded(docs) => docs,
        other => panic!("индекс должен читаться: {other:?}"),
    };
    assert_eq!(loaded.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truncated_journal_tail_is_ignored() {
    let dir = temp_dir("journal_trunc");
    let _ = fs::remove_dir_all(&dir);
    save(&dir, &[doc("C:\\a.txt", "a")]).unwrap();
    append_documents(&dir, &[doc("C:\\b.txt", "b")]).unwrap();
    // Обрыв записи: дописываем половину следующей порции.
    let path = dir.join("scan_journal.bin");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(&[9, 0, 0, 0, 0, 0, 0, 0, 1, 2]);
    fs::write(&path, bytes).unwrap();
    let docs = match load_outcome(&dir) {
        LoadOutcome::Loaded(docs) => docs,
        other => panic!("индекс должен читаться: {other:?}"),
    };
    assert_eq!(docs.len(), 2, "целые записи читаются, обрыв игнорируется");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn docs_meta_roundtrip_with_log() {
    use super::{DocInfo, DocMeta, append_docs_meta, load_docs_meta, save_docs_meta};
    let dir = temp_dir("docs_meta");
    let _ = fs::remove_dir_all(&dir);
    let meta = |path: &str, mtime: i64, size: u64| DocMeta {
        path: path.into(),
        file_name: "f.txt".into(),
        title: String::new(),
        category: "file".into(),
        size,
        mtime_ms: mtime,
        hash: 7,
    };
    let info = |mtime: i64, size: u64| DocInfo {
        file_name: "f.txt".into(),
        title: String::new(),
        category: "file".into(),
        size,
        mtime_ms: mtime,
        hash: 7,
    };
    let mut map = std::collections::HashMap::new();
    map.insert("C:\\a".to_string(), info(1, 10));
    map.insert("C:\\b".to_string(), info(2, 20));
    save_docs_meta(&dir, &map).unwrap();
    // Журнал: изменённый `a` и новый `c`.
    append_docs_meta(&dir, &[meta("C:\\a", 5, 50), meta("C:\\c", 3, 30)]).unwrap();
    let loaded = load_docs_meta(&dir);
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded["C:\\a"].mtime_ms, 5);
    assert_eq!(loaded["C:\\b"].size, 20);
    assert_eq!(loaded["C:\\c"].size, 30);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_docs_meta_without_magic_is_readable() {
    use super::{DocMeta, load_docs_meta};
    let dir = temp_dir("docs_meta_legacy");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    {
        let file = fs::File::create(dir.join("docs_meta.bin")).unwrap();
        let mut writer = std::io::BufWriter::new(file);
        use std::io::Write as _;
        writer.write_all(&1u64.to_le_bytes()).unwrap();
        let old = DocMeta {
            path: "C:\\legacy\\old.txt".into(),
            file_name: "old.txt".into(),
            title: String::new(),
            category: "file".into(),
            size: 5,
            mtime_ms: 11,
            hash: 7,
        };
        bincode::serialize_into(&mut writer, &old).unwrap();
        writer.flush().unwrap();
    }
    let loaded = load_docs_meta(&dir);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded["C:\\legacy\\old.txt"].mtime_ms, 11);
    // После нового сохранения появляется magic, файл читается так же.
    super::save_docs_meta(&dir, &loaded).unwrap();
    let bytes = fs::read(dir.join("docs_meta.bin")).unwrap();
    assert_eq!(&bytes[..8], &super::DOCS_META_MAGIC);
    assert_eq!(load_docs_meta(&dir).len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn meta_ops_log_preserves_order_and_prefix_counts() {
    use super::{
        DocInfo, MetaOp, append_docs_meta, append_meta_ops, count_meta_by_prefix, load_docs_meta,
        save_docs_meta,
    };
    let dir = temp_dir("meta_ops");
    let _ = fs::remove_dir_all(&dir);
    let info = |mtime: i64| DocInfo {
        file_name: "f.txt".into(),
        title: String::new(),
        category: "file".into(),
        size: 1,
        mtime_ms: mtime,
        hash: 1,
    };
    let meta = |path: &str, mtime: i64| DocMeta {
        path: path.into(),
        file_name: "f.txt".into(),
        title: String::new(),
        category: "file".into(),
        size: 1,
        mtime_ms: mtime,
        hash: 1,
    };
    let mut map = std::collections::HashMap::new();
    map.insert("N:\\work\\a.txt".to_string(), info(1));
    map.insert("N:\\work\\b.txt".to_string(), info(1));
    save_docs_meta(&dir, &map).unwrap();
    // Старый журнал: upsert c.
    append_docs_meta(&dir, &[meta("N:\\work\\c.txt", 1)]).unwrap();
    // Новый журнал операций: удалить a, обновить b, добавить d.
    append_meta_ops(
        &dir,
        &[
            MetaOp::Delete(vec!["N:\\work\\a.txt".into()]),
            MetaOp::Upsert(vec![meta("N:\\work\\b.txt", 2), meta("N:\\work\\d.txt", 3)]),
        ],
    )
    .unwrap();
    // Удалить и снова добавить c — последняя операция должна победить.
    append_meta_ops(
        &dir,
        &[
            MetaOp::Delete(vec!["N:\\work\\c.txt".into()]),
            MetaOp::Upsert(vec![meta("N:\\work\\c.txt", 4)]),
        ],
    )
    .unwrap();
    let loaded = load_docs_meta(&dir);
    assert!(!loaded.contains_key("N:\\work\\a.txt"));
    assert_eq!(loaded["N:\\work\\b.txt"].mtime_ms, 2);
    assert_eq!(loaded["N:\\work\\c.txt"].mtime_ms, 4);
    assert_eq!(loaded["N:\\work\\d.txt"].mtime_ms, 3);
    assert_eq!(
        count_meta_by_prefix(&dir, &["N:\\work".to_string()]),
        vec![3],
        "счётчик учитывает операции удаления/добавления"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn containers_roundtrip_with_log() {
    use super::{ContainerInfo, append_containers, load_containers, save_containers};
    let dir = temp_dir("containers");
    let _ = fs::remove_dir_all(&dir);
    let mut map = std::collections::HashMap::new();
    map.insert(
        "C:\\a\\arch.zip".to_string(),
        ContainerInfo {
            mtime_ms: 10,
            size: 100,
        },
    );
    map.insert(
        "C:\\a\\mail.mbox".to_string(),
        ContainerInfo {
            mtime_ms: 20,
            size: 200,
        },
    );
    save_containers(&dir, &map).unwrap();
    append_containers(
        &dir,
        &[(
            "C:\\a\\new.zip".to_string(),
            ContainerInfo {
                mtime_ms: 30,
                size: 300,
            },
        )],
    )
    .unwrap();
    let loaded = load_containers(&dir);
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded["C:\\a\\arch.zip"].mtime_ms, 10);
    assert_eq!(loaded["C:\\a\\new.zip"].size, 300);
    // Повторное сохранение компилирует базу и удаляет журнал.
    save_containers(&dir, &loaded).unwrap();
    assert!(!dir.join("docs_containers.log").exists());
    assert_eq!(load_containers(&dir), loaded);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn meta_prefix_counts_match_paths() {
    use super::{DocInfo, count_meta_by_prefix, save_docs_meta};
    let dir = temp_dir("meta_prefix");
    let _ = fs::remove_dir_all(&dir);
    let info = || DocInfo {
        file_name: "f.txt".into(),
        title: String::new(),
        category: "file".into(),
        size: 1,
        mtime_ms: 1,
        hash: 0,
    };
    let mut map = std::collections::HashMap::new();
    for path in [
        "N:\\work\\a\\1.txt",
        "N:\\work\\b\\2.txt",
        "N:\\other\\3.txt",
    ] {
        map.insert(path.to_string(), info());
    }
    save_docs_meta(&dir, &map).unwrap();
    let counts = count_meta_by_prefix(
        &dir,
        &[
            "N:\\work".to_string(),
            "N:\\other".to_string(),
            "C:\\none".to_string(),
        ],
    );
    assert_eq!(counts, vec![2, 1, 0]);
    // Регистр и прямые слэши нормализуются.
    assert_eq!(
        count_meta_by_prefix(&dir, &["n:/WORK/".to_string()]),
        vec![2]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn settings_roundtrip_and_roots_precedence() {
    let dir = temp_dir("settings");
    let _ = fs::remove_dir_all(&dir);
    let settings = Settings {
        roots: vec!["C:\\a".into(), "C:\\b".into()],
        auto_index: true,
        pause_on_active: false,
        dark_theme: false,
        advanced_query: true,
        prevent_sleep: true,
        autostart: true,
        disabled_roots: Vec::new(),
    };
    save_settings(&dir, &settings).unwrap();
    assert_eq!(load_settings(&dir), settings);

    // Настройки имеют приоритет над legacy `roots.json`.
    save_roots(&dir, &["C:\\legacy".to_string()]).unwrap();
    assert_eq!(indexing_roots(&dir), settings.roots);

    // Выключенная из обновления папка не входит в активные корни, но остаётся
    // в списке настроек (документы из неё сохраняются в поиске).
    let mut with_disabled = settings.clone();
    with_disabled.disabled_roots = vec!["C:\\b".into()];
    save_settings(&dir, &with_disabled).unwrap();
    assert_eq!(indexing_roots(&dir), vec!["C:\\a".to_string()]);
    assert!(root_is_disabled(&with_disabled.disabled_roots, "C:\\b"));
    assert!(
        !root_is_disabled(&with_disabled.disabled_roots, "C:\\b\\sub"),
        "вложенная папка не считается выключенной вместе с родителем"
    );
    assert!(!root_is_disabled(&with_disabled.disabled_roots, "C:\\a"));

    // Вложенные корни отключаются независимо: выключение родителя не
    // выключает дочерний корень, а выключение дочернего не выключает родителя.
    let nested = vec![
        "C:\\a".to_string(),
        "C:\\a\\sub".to_string(),
        "C:\\other".to_string(),
    ];
    assert_eq!(
        active_roots(&nested, &["C:\\a".into()]),
        vec!["C:\\a\\sub".to_string(), "C:\\other".to_string()]
    );
    assert_eq!(
        active_roots(&nested, &["C:\\a\\sub".into()]),
        vec!["C:\\a".to_string(), "C:\\other".to_string()]
    );
    // Активный вложенный корень обновляется, а остальное содержимое
    // выключенного родителя сохраняется.
    assert!(!path_is_preserved(
        "C:\\a\\sub\\file.txt",
        &["C:\\a\\sub".into()],
        &["C:\\a".into()]
    ));
    assert!(path_is_preserved(
        "C:\\a\\file.txt",
        &["C:\\a\\sub".into()],
        &["C:\\a".into()]
    ));
    // Выключенный вложенный корень сохраняется даже внутри активного родителя.
    assert!(path_is_preserved(
        "C:\\a\\sub\\file.txt",
        &["C:\\a".into()],
        &["C:\\a\\sub".into()]
    ));
    assert!(!path_is_preserved(
        "C:\\a\\file.txt",
        &["C:\\a".into()],
        &["C:\\a\\sub".into()]
    ));

    // Без настроек используется legacy-список.
    let legacy = temp_dir("settings_legacy");
    let _ = fs::remove_dir_all(&legacy);
    save_roots(&legacy, &["C:\\legacy".to_string()]).unwrap();
    assert_eq!(indexing_roots(&legacy), vec!["C:\\legacy".to_string()]);

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&legacy);
}

#[test]
fn concurrent_saves_do_not_corrupt_index() {
    let dir = temp_dir("concurrent");
    let _ = fs::remove_dir_all(&dir);
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let docs: Vec<Document> = (0..50)
                    .map(|k| Document {
                        id: k,
                        path: format!("C:\\t\\{i}\\f{k}.txt"),
                        file_name: format!("f{k}.txt"),
                        category: Category::Text,
                        size: 3,
                        mtime_ms: 0,
                        title: None,
                        content: format!("writer {i} doc {k}"),
                        email: None,
                    })
                    .collect();
                save(&dir, &docs).unwrap();
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    match load_outcome(&dir) {
        LoadOutcome::Loaded(docs) => assert_eq!(docs.len(), 50, "индекс должен быть целым"),
        other => panic!("индекс повреждён после параллельных сохранений: {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn save_and_load_roundtrip() {
    let dir = temp_dir("roundtrip");
    let docs = sample();
    save(&dir, &docs).unwrap();
    let loaded = load(&dir).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].path, docs[0].path);
    assert_eq!(loaded[0].content, "hello");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn meta_stats_without_parsing_index() {
    let dir = temp_dir("meta");
    save(&dir, &sample()).unwrap();
    assert!(dir.join(META_FILE).exists());
    let s = stats(&dir).unwrap().unwrap();
    assert_eq!(s.documents, 1);
    assert!(s.bytes > 0);
    assert!(s.index_present);
    // Если index.bin удалить, meta остаётся, но признак index_present сбрасывается.
    fs::remove_file(dir.join(INDEX_BIN)).unwrap();
    let s = stats(&dir).unwrap().unwrap();
    assert!(
        !s.index_present,
        "stats должен замечать отсутствие index.bin"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn missing_index_is_reported() {
    let dir = temp_dir("missing");
    assert!(matches!(load_outcome(&dir), LoadOutcome::Missing));
    assert!(load(&dir).is_err());
    assert!(stats(&dir).unwrap().is_none());
}

#[test]
fn index_lock_is_exclusive() {
    let dir = temp_dir("lock");
    let first = IndexLock::try_acquire(&dir)
        .unwrap()
        .expect("первый замок должен взяться");
    assert!(
        IndexLock::try_acquire(&dir).unwrap().is_none(),
        "второй замок не должен взяться, пока первый жив"
    );
    drop(first);
    assert!(
        IndexLock::try_acquire(&dir).unwrap().is_some(),
        "после освобождения замок снова берётся"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_index_is_detected() {
    let dir = temp_dir("corrupt");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(INDEX_BIN), b"\xFF\xFF\xFF\xFF not bincode").unwrap();
    match load_outcome(&dir) {
        LoadOutcome::Corrupt(msg) => assert!(msg.contains("поврежд")),
        other => panic!("ожидалось Corrupt, получено {other:?}"),
    }
    // load_for_update не паникует; повреждённый индекс — ошибка, а не пустой список.
    assert!(load_for_update(&dir).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_json_index_is_read() {
    let dir = temp_dir("legacy");
    fs::create_dir_all(&dir).unwrap();
    let json = r#"{"schema":2,"version":"0.1.0","saved_at_ms":1,"documents":[{"id":0,"path":"C:\\a\\b.txt","file_name":"b.txt","category":"Text","size":5,"mtime_ms":1,"title":null,"content":"hello"}]}"#;
    fs::write(dir.join(INDEX_JSON), json).unwrap();
    match load_outcome(&dir) {
        LoadOutcome::Loaded(docs) => assert_eq!(docs.len(), 1),
        other => panic!("ожидалось Loaded из legacy JSON, получено {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn atomic_write_leaves_no_tmp() {
    let dir = temp_dir("atomic");
    save(&dir, &sample()).unwrap();
    assert!(dir.join(INDEX_BIN).exists());
    assert!(dir.join(META_FILE).exists());
    assert!(!dir.join(format!("{INDEX_BIN}.tmp")).exists());
    assert!(!dir.join(format!("{META_FILE}.tmp")).exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn incompatible_schema_is_rejected() {
    use std::io::Write;
    let dir = temp_dir("schema");
    fs::create_dir_all(&dir).unwrap();
    let docs = sample();
    let payload = IndexBinRef {
        schema: 99,
        version: "x",
        saved_at_ms: 0,
        documents: &docs,
    };
    {
        let file = File::create(dir.join(INDEX_BIN)).unwrap();
        let mut writer = BufWriter::new(file);
        encode_bin(&mut writer, &payload).unwrap();
        writer.flush().unwrap();
    }
    match load_outcome(&dir) {
        LoadOutcome::Corrupt(msg) => assert!(msg.contains("не поддерживается"), "{msg}"),
        other => panic!("ожидалось Corrupt, получено {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn roots_roundtrip() {
    let dir = temp_dir("roots");
    let roots = vec!["C:\\work".to_string(), "C:\\docs".to_string()];
    save_roots(&dir, &roots).unwrap();
    assert_eq!(load_roots(&dir), roots);
    assert!(load_roots(&temp_dir("no_roots")).is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn index_snapshot_roundtrip_and_invalidation() {
    use crate::core::{Category, Document};
    use crate::search::Index;

    let dir = temp_dir("snapshot");
    let docs = vec![Document {
        id: 0,
        path: "C:\\a\\b.txt".into(),
        file_name: "b.txt".into(),
        category: Category::Text,
        size: 5,
        mtime_ms: 1,
        title: None,
        content: "hello zebra".into(),
        email: None,
    }];
    let index = Index::build(docs.clone());
    save(&dir, &docs).unwrap();
    save_index(&dir, &index).unwrap();
    assert!(dir.join(POSTINGS_FILE).exists());
    let loaded = load_index(&dir).expect("снимок индекса");
    assert_eq!(loaded.len(), 1);

    // Документы не должны дублироваться в снимке: там только постинги.
    let bytes = fs::read(dir.join(POSTINGS_FILE)).unwrap();
    let needle = b"hello zebra";
    assert!(
        !bytes.windows(needle.len()).any(|w| w == needle),
        "текст документа попал в postings.bin"
    );

    // Подмена поколения в meta.json — снимок должен быть отвергнут.
    let meta_path = dir.join(META_FILE);
    let mut meta: serde_json::Value =
        serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["saved_at_ms"] = serde_json::json!(12345);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    assert!(load_index(&dir).is_none(), "снимок другого поколения");

    // Изменение документов инвалидирует снимок.
    save(&dir, &docs).unwrap();
    assert!(!dir.join(POSTINGS_FILE).exists());
    assert!(load_index(&dir).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compressed_scan_list_roundtrip_is_smaller_and_detects_corruption() {
    let dir = temp_dir("scan_list_bin");
    let _ = fs::remove_dir_all(&dir);
    let roots = vec!["N:\\ПРОЕКТЫ".to_string()];
    let prefix = "N:\\ПРОЕКТЫ\\Очень длинный каталог для проверки сжатия\\";
    let files: Vec<PathBuf> = (0..5000)
        .map(|i| PathBuf::from(format!("{prefix}документ_{i:05}.pdf")))
        .collect();
    let raw_len: usize = files.iter().map(|p| p.to_string_lossy().len() + 1).sum();
    save_scan_list(&dir, &roots, &files).unwrap();
    assert!(dir.join(SCAN_LIST_BIN).exists());
    assert!(!dir.join(SCAN_LIST_FILE).exists());
    assert!(!dir.join(SCAN_LIST_META).exists());
    let bytes = fs::read(dir.join(SCAN_LIST_BIN)).unwrap();
    assert_eq!(&bytes[..8], &SCAN_LIST_MAGIC);
    assert!(
        bytes.len() < raw_len / 4,
        "сжатый список {} должен быть намного меньше текста {}",
        bytes.len(),
        raw_len
    );
    let loaded = load_scan_list(&dir, &roots, 60_000).expect("список");
    assert_eq!(loaded, files);
    assert!(load_scan_list(&dir, &["N:\\Другой".to_string()], 60_000).is_none());

    // Контрольная сумма/повреждение: список отбрасывается без паники.
    let mut broken = bytes.clone();
    let last = broken.len() - 4;
    broken[last] ^= 0xff;
    fs::write(dir.join(SCAN_LIST_BIN), &broken).unwrap();
    assert!(load_scan_list(&dir, &roots, 60_000).is_none());
    fs::write(dir.join(SCAN_LIST_BIN), &bytes[..bytes.len() / 2]).unwrap();
    assert!(load_scan_list(&dir, &roots, 60_000).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_text_scan_list_is_read_and_migrated() {
    let dir = temp_dir("scan_list_legacy");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let roots = vec!["C:\\работа".to_string()];
    let files = vec![
        PathBuf::from("C:\\работа\\a.txt"),
        PathBuf::from("C:\\работа\\b.pdf"),
    ];
    let meta = serde_json::json!({
        "roots": roots,
        "saved_at_ms": now_ms(),
        "files": files.len(),
    });
    fs::write(dir.join(SCAN_LIST_META), serde_json::to_vec(&meta).unwrap()).unwrap();
    fs::write(
        dir.join(SCAN_LIST_FILE),
        files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    assert_eq!(load_scan_list(&dir, &roots, 60_000).expect("legacy"), files);
    save_scan_list(&dir, &roots, &files).unwrap();
    assert!(dir.join(SCAN_LIST_BIN).exists());
    assert!(!dir.join(SCAN_LIST_FILE).exists());
    assert_eq!(load_scan_list(&dir, &roots, 60_000).expect("new"), files);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compressed_docs_meta_roundtrip_keeps_old_gddmeta1_readable() {
    let dir = temp_dir("docs_meta_compressed");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let old = DocMeta {
        path: format!("N:\\документы\\{}", "очень длинный путь\\".repeat(12)),
        file_name: "файл.pdf".into(),
        title: "заголовок".into(),
        category: "file".into(),
        size: 123,
        mtime_ms: 456,
        hash: 789,
    };
    // Старый формат GDDMETA1 должен читаться.
    {
        let file = File::create(dir.join(DOCS_META_FILE)).unwrap();
        let mut writer = BufWriter::new(file);
        use std::io::Write as _;
        writer.write_all(b"GDDMETA1").unwrap();
        writer.write_all(&1u64.to_le_bytes()).unwrap();
        bincode::serialize_into(&mut writer, &old).unwrap();
        writer.flush().unwrap();
    }
    let loaded = load_docs_meta(&dir);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[&old.path].mtime_ms, 456);

    let mut map = DocInfoMap::new();
    for i in 0..2000 {
        let path = format!("N:\\{}file_{i:05}.txt", "повторяющийся каталог\\".repeat(4));
        map.insert(
            path,
            DocInfo {
                file_name: format!("file_{i:05}.txt"),
                title: "заголовок".into(),
                category: "file".into(),
                size: i as u64,
                mtime_ms: i as i64,
                hash: i as u64,
            },
        );
    }
    let mut old_estimate = 0usize;
    for (path, info) in &map {
        old_estimate +=
            path.len() + info.file_name.len() + info.title.len() + info.category.len() + 48;
    }
    save_docs_meta(&dir, &map).unwrap();
    let bytes = fs::read(dir.join(DOCS_META_FILE)).unwrap();
    assert_eq!(&bytes[..8], &DOCS_META_MAGIC);
    assert!(
        bytes.len() < old_estimate / 3,
        "сжатый docs_meta {} должен быть заметно меньше оценки {}",
        bytes.len(),
        old_estimate
    );
    let loaded = load_docs_meta(&dir);
    assert_eq!(loaded.len(), map.len());
    assert_eq!(loaded.values().next().unwrap().title, "заголовок");
    assert_eq!(
        count_meta_by_prefix(&dir, &["N:\\".to_string()]),
        vec![map.len()]
    );
    // Повреждённый/обрезанный файл не должен паниковать.
    fs::write(dir.join(DOCS_META_FILE), &bytes[..bytes.len() / 3]).unwrap();
    let _ = load_docs_meta(&dir);
    let _ = count_meta_by_prefix(&dir, &["N:\\".to_string()]);
    let _ = fs::remove_dir_all(&dir);
}
