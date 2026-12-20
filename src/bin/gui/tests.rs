//! Тесты GUI: тема, иконка, фильтры, индексация и поиск.

use super::palette::footer_summary;
use super::*;
use poiskovik::core::Category;
use poiskovik::core::Document;
use poiskovik::search::dir_matches;

#[cfg(windows)]
#[test]
fn second_launch_is_rejected_by_singleton_mutex() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name: Vec<u16> = format!(
        "Local\\poiskovik-test-singleton-{}-{unique}\0",
        std::process::id()
    )
    .encode_utf16()
    .collect();
    assert!(
        acquire_named_mutex(&name),
        "первый экземпляр занимает мьютекс"
    );
    assert!(
        !acquire_named_mutex(&name),
        "второй запуск должен видеть занятый мьютекс и завершаться"
    );
}

#[test]
fn sleep_guard_toggle_is_idempotent() {
    // Два включения/выключения подряд не должны паниковать и оставлять
    // удержание power request после выключения.
    assert!(set_prevent_sleep(true), "Windows должен принять запрос сна");
    assert!(set_prevent_sleep(true));
    assert!(set_prevent_sleep(false));
    assert!(set_prevent_sleep(false));
}

#[test]
fn tray_no_tray_env_is_parsed() {
    assert!(!tray_disabled(None));
    assert!(!tray_disabled(Some(std::ffi::OsStr::new(""))));
    assert!(!tray_disabled(Some(std::ffi::OsStr::new("0"))));
    assert!(!tray_disabled(Some(std::ffi::OsStr::new("false"))));
    assert!(tray_disabled(Some(std::ffi::OsStr::new("1"))));
    assert!(tray_disabled(Some(std::ffi::OsStr::new("yes"))));
}

#[test]
fn app_title_colors_have_high_contrast_on_light_and_dark_panels() {
    fn channel(v: u8) -> f32 {
        let s = f32::from(v) / 255.0;
        if s <= 0.039_28 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    fn luminance(c: egui::Color32) -> f32 {
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }
    fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }
    let light_title = title_color_for(false);
    assert_eq!(light_title, egui::Color32::from_rgb(30, 41, 59), "#1E293B");
    assert!(
        contrast(light_title, C_BG) >= 10.0,
        "контраст на светлом фоне: {}",
        contrast(light_title, C_BG)
    );
    assert!(
        contrast(light_title, C_WINDOW) >= 10.0,
        "контраст на белой карточке: {}",
        contrast(light_title, C_WINDOW)
    );
    let dark_title = title_color_for(true);
    assert_eq!(
        dark_title,
        egui::Color32::from_rgb(248, 250, 252),
        "#F8FAFC"
    );
    assert!(
        contrast(dark_title, egui::Color32::from_rgb(15, 23, 42)) >= 10.0,
        "контраст на тёмной панели: {}",
        contrast(dark_title, egui::Color32::from_rgb(15, 23, 42))
    );
    assert!(
        contrast(dark_title, egui::Color32::from_rgb(30, 41, 59)) >= 10.0,
        "контраст на тёмной карточке: {}",
        contrast(dark_title, egui::Color32::from_rgb(30, 41, 59))
    );
}

#[test]
fn app_icon_matches_new_blue_document_and_magnifier() {
    let icon = app_icon_data();
    assert_eq!((icon.width, icon.height), (256, 256));
    assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    assert_eq!(icon.rgba[3], 0, "прозрачное поле вокруг скруглённой иконки");
    let mut opaque = 0usize;
    let mut blue = 0usize;
    let mut white = 0usize;
    for px in icon.rgba.as_chunks::<4>().0 {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        if a > 180 {
            opaque += 1;
            if b > r.saturating_add(40) && g > 60 && b > 120 {
                blue += 1;
            }
            if r > 210 && g > 210 && b > 210 {
                white += 1;
            }
        }
    }
    assert!(opaque > 30_000, "иконка должна быть плотной: {opaque}");
    assert!(blue > 20_000, "синяя плитка/лупа новой иконки: {blue}");
    assert!(white > 8_000, "белый лист и лупа новой иконки: {white}");
    let edge = &icon.rgba[(20 * 256 + 128) * 4..(20 * 256 + 128) * 4 + 4];
    assert!(edge[3] > 200, "верхний край плитки непрозрачен");
    assert!(
        edge[2] > edge[0].saturating_add(40) && edge[1] > 60,
        "край плитки должен быть синим: {edge:?}"
    );
}

#[test]
fn roots_are_parsed_from_text() {
    let text = " C:\\work\\ \n\n# комментарий\n\"D:\\Docs\"\nC:/src";
    let roots = parse_roots(text);
    let expected = if cfg!(windows) {
        vec!["C:\\work", "D:\\Docs", "C:\\src"]
    } else {
        vec!["C:\\work", "D:\\Docs", "C:/src"]
    };
    assert_eq!(roots, expected);
}

#[test]
fn roots_parsing_keeps_drive_root_and_dedupes_existing_paths() {
    let text = "C:\\\nC:\\work\nc:/WORK/\nC:\\work\\\\\nD:\\\nD:";
    let roots = parse_roots(text);
    let expected = if cfg!(windows) {
        vec!["C:\\", "C:\\work", "D:\\"]
    } else {
        vec!["C:\\", "C:\\work", "c:\\WORK", "C:\\work\\", "D:\\", "D:"]
    };
    assert_eq!(roots, expected);
}

#[test]
fn empty_text_gives_no_roots() {
    assert!(parse_roots("   \n\n# only comments\n").is_empty());
}

#[test]
fn filters_match_extensions() {
    assert!(Filter::All.matches("N:\\a.docx", "a.docx"));
    assert!(Filter::Pdf.matches("N:\\Схема.PDF", "Схема.PDF"));
    assert!(Filter::Sheets.matches("N:\\смета.xlsx", "смета.xlsx"));
    assert!(Filter::Sheets.matches("N:\\выгрузка.csv", "выгрузка.csv"));
    assert!(!Filter::Sheets.matches("N:\\письмо.docx", "письмо.docx"));
    assert!(Filter::Docs.matches("N:\\отчёт.docx", "отчёт.docx"));
    assert!(Filter::Docs.matches("N:\\readme.md", "readme.md"));
    assert!(!Filter::Docs.matches("N:\\схема.pdf", "схема.pdf"));
}

#[test]
fn dwg_filter_matches_cad_files() {
    assert!(Filter::Dwg.matches("N:\\план.dwg", "план.dwg"));
    assert!(Filter::Dwg.matches("N:\\ПЛАН2.DXF", "ПЛАН2.DXF"));
    assert!(!Filter::Dwg.matches("N:\\план.pdf", "план.pdf"));
    assert!(!Filter::Dwg.matches("N:\\dwg.txt", "dwg.txt"));
    assert!(!Filter::Dwg.matches("N:\\чертёж", "чертёж"));
}

#[test]
fn outlook_filter_matches_pst_documents() {
    assert!(Filter::Outlook.matches("pst://N:\\Mail\\mail.pst#2097156", "Engine notes"));
    assert!(Filter::Outlook.matches("pst://N:\\Mail\\mail-2013.ost#42", "message"));
    assert!(!Filter::Outlook.matches("N:\\Mail\\report.pdf", "report.pdf"));
    assert!(!Filter::Outlook.matches("N:\\Mail\\mail.pst", "mail.pst"));
    assert!(Filter::All.matches("pst://N:\\Mail\\mail.pst#1", "msg"));
}

#[test]
fn directory_filter_uses_folder_names() {
    assert!(dir_matches(r"N:\ГИП\СП\план.dwg", "гип"));
    assert!(dir_matches(r"N:\ГИП\СП\план.dwg", "сп"));
    assert!(
        !dir_matches(r"N:\ГИП\СП\план.dwg", "план.dwg"),
        "имя файла не участвует в фильтре по каталогу"
    );
    assert!(!dir_matches(r"N:\ГИП\СП\план.dwg", "архив"));
}

#[test]
fn sort_cutoffs_are_ordered() {
    let now = 1_700_000_000_000i64;
    let day = 86_400_000i64;
    assert_eq!(SortMode::Relevance.cutoff_ms(now), None);
    assert_eq!(SortMode::Today.cutoff_ms(now), Some(now - day));
    assert_eq!(SortMode::Days7.cutoff_ms(now), Some(now - 7 * day));
    assert_eq!(SortMode::Days30.cutoff_ms(now), Some(now - 30 * day));
    assert_eq!(SortMode::Days365.cutoff_ms(now), Some(now - 365 * day));
}

#[test]
fn index_state_reports_missing_and_loaded() {
    let dir = std::env::temp_dir().join(format!("poiskovik_gui_state_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let empty = load_index_state(&dir);
    assert!(empty.index.is_none(), "пустой каталог — индекса нет");
    assert!(
        empty.status.contains("не найден"),
        "статус: {}",
        empty.status
    );

    let docs = vec![Document {
        id: 0,
        path: "C:\\a.txt".into(),
        file_name: "a.txt".into(),
        category: Category::Text,
        size: 1,
        mtime_ms: 1,
        title: None,
        content: "текст".into(),
        email: None,
    }];
    storage::save(&dir, &docs).unwrap();
    let loaded = load_index_state(&dir);
    assert!(loaded.index.is_some(), "сохранённый индекс загружается");
    assert!(!loaded.index_error);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn streaming_index_builds_and_reuses_unchanged() {
    let base = std::env::temp_dir().join("poiskovik_gui_stream");
    let _ = std::fs::remove_dir_all(&base);
    let corpus = base.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("plan-doma.txt"), "план дома и смета").unwrap();
    std::fs::write(corpus.join("note.txt"), "заметка про мост").unwrap();
    let index = base.join("index");
    let roots = vec![corpus.to_string_lossy().to_string()];
    let cancel = std::sync::atomic::AtomicBool::new(false);

    let progress = poiskovik::indexer::ScanProgress::default();
    let msg = index_folders(&index, &roots, &progress, &cancel).expect("первая индексация");
    assert!(msg.contains("Индекс: 2 документов"), "{msg}");
    assert!(
        index.join("docs_meta.bin").exists(),
        "метаданные без текстов сохранены"
    );
    let meta = storage::load_docs_meta(&index);
    assert_eq!(meta.len(), 2);
    assert!(
        !index.join("tantivy_manifest.bin").exists(),
        "потоковый проход не переписывает legacy-манифест"
    );

    // Второй проход: файлы не менялись — ни один не читается заново.
    let progress2 = poiskovik::indexer::ScanProgress::default();
    let msg2 = index_folders(&index, &roots, &progress2, &cancel).expect("вторая индексация");
    assert!(msg2.contains("Индекс: 2 документов"), "{msg2}");
    assert_eq!(progress2.reused(), 2, "неизменённые файлы переиспользованы");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn streaming_index_does_not_index_duplicate_roots_twice() {
    let base = std::env::temp_dir().join(format!(
        "poiskovik_gui_stream_dup_roots_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let corpus = base.join("corpus");
    let sub = corpus.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(corpus.join("a.txt"), "первый файл").unwrap();
    std::fs::write(sub.join("b.txt"), "второй файл").unwrap();
    let index = base.join("index");
    let r = corpus.to_string_lossy().into_owned();
    let nested = sub.to_string_lossy().into_owned();
    let mut roots = vec![nested, r.clone(), r.clone(), format!("{r}\\\\")];
    #[cfg(windows)]
    roots.push(r.replace('\\', "/"));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = poiskovik::indexer::ScanProgress::default();
    let summary =
        poiskovik::indexer::streaming::index_folders_streaming(&index, &roots, &progress, &cancel)
            .expect("индексация с дубликатами корней");
    assert_eq!(summary.files_found, 2, "файлы не должны считаться дважды");
    assert_eq!(summary.documents, 2, "в индексе не должно быть дубликатов");
    assert_eq!(
        summary.appended, 2,
        "повторный путь не должен попадать в индекс"
    );
    assert_eq!(storage::load_docs_meta(&index).len(), 2);

    // Повторный запуск с теми же дублирующимися корнями переиспользует файлы.
    let progress2 = poiskovik::indexer::ScanProgress::default();
    let summary2 =
        poiskovik::indexer::streaming::index_folders_streaming(&index, &roots, &progress2, &cancel)
            .expect("повторная индексация");
    assert_eq!(summary2.files_found, 2);
    assert_eq!(summary2.reused, 2);
    assert_eq!(summary2.documents, 2);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn watcher_applies_new_file_incrementally() {
    let base = std::env::temp_dir().join(format!("poiskovik_gui_watch_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let corpus = base.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("first.txt"), "первый файл").unwrap();
    let index = base.join("index");
    let roots = vec![corpus.to_string_lossy().to_string()];
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = poiskovik::indexer::ScanProgress::default();
    index_folders(&index, &roots, &progress, &cancel).expect("начальная индексация");

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let stop_thread = std::sync::Arc::clone(&stop);
    let thread_roots = roots.clone();
    let thread_index = index.clone();
    let handle = std::thread::spawn(move || {
        watcher::watcher_thread(
            thread_roots,
            Vec::new(),
            thread_index,
            tx,
            egui::Context::default(),
            stop_thread,
        );
    });
    // Дать watcher-у время подписаться на каталог.
    std::thread::sleep(std::time::Duration::from_millis(300));
    std::fs::write(corpus.join("second.txt"), "уникальныйвотчермаркер").unwrap();

    let mut updated = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(Job::IndexUpdated(_)) => {
                updated = true;
                break;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = handle.join();
    assert!(updated, "вотчер должен сообщить об обновлении индекса");
    let meta = storage::load_docs_meta(&index);
    assert_eq!(meta.len(), 2, "новый файл добавлен в docs_meta");
    let engine = storage::load_engine(&index).expect("движок");
    let hits = engine.search(
        "уникальныйвотчермаркер",
        &SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "новый файл найден после вотчера");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn streaming_index_keeps_zip_inner_docs_on_repeat() {
    use std::io::Write as _;
    let base = std::env::temp_dir().join("poiskovik_gui_stream_zip");
    let _ = std::fs::remove_dir_all(&base);
    let corpus = base.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    let zip_path = corpus.join("arch.zip");
    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
        zip.start_file("inner.txt", opts).unwrap();
        zip.write_all("уникальныйзипмаркер".as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    std::fs::write(corpus.join("note.txt"), "обычный файл").unwrap();
    let index = base.join("index");
    let roots = vec![corpus.to_string_lossy().to_string()];
    let cancel = std::sync::atomic::AtomicBool::new(false);

    let progress = poiskovik::indexer::ScanProgress::default();
    let msg = index_folders(&index, &roots, &progress, &cancel).expect("индексация");
    assert!(msg.contains("2 документов"), "{msg}");
    let containers = storage::load_containers(&index);
    assert!(containers.contains_key(&zip_path.to_string_lossy().into_owned()));

    // Повторный проход: zip не переразбирается, его внутренний документ на месте.
    let progress2 = poiskovik::indexer::ScanProgress::default();
    let msg2 = index_folders(&index, &roots, &progress2, &cancel).expect("повтор");
    assert!(msg2.contains("2 документов"), "{msg2}");
    assert_eq!(progress2.reused(), 2, "zip и txt переиспользованы");
    let meta = storage::load_docs_meta(&index);
    assert_eq!(meta.len(), 2, "внутренний документ zip не удалён prune");
    let inner_key = format!("{}!inner.txt", zip_path.to_string_lossy());
    assert!(meta.contains_key(&inner_key), "ключ {inner_key} сохранён");
    let engine = storage::load_engine(&index).expect("движок");
    let hits = engine.search(
        "уникальныйзипмаркер",
        &SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert_eq!(
        hits.len(),
        1,
        "поиск по содержимому zip работает после повтора"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn cancelled_crawl_keeps_existing_index() {
    let dir = std::env::temp_dir().join(format!("poiskovik_gui_cancel_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let previous = vec![
        Document {
            id: 0,
            path: "C:\\old\\a.txt".into(),
            file_name: "a.txt".into(),
            category: Category::Text,
            size: 5,
            mtime_ms: 1,
            title: None,
            content: "старый текст".into(),
            email: None,
        },
        Document {
            id: 1,
            path: "C:\\old\\b.txt".into(),
            file_name: "b.txt".into(),
            category: Category::Text,
            size: 5,
            mtime_ms: 1,
            title: None,
            content: "второй".into(),
            email: None,
        },
    ];
    storage::save(&dir, &previous).unwrap();

    // Отмена сразу: обход не начался, сохранять нечего.
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let progress = poiskovik::indexer::ScanProgress::default();
    let msg = index_folders(&dir, &["C:\\nope".to_string()], &progress, &cancel).unwrap();
    assert!(msg.contains("не изменён"), "{msg}");

    let outcome = storage::load_outcome(&dir);
    let docs = match outcome {
        storage::LoadOutcome::Loaded(docs) => docs,
        other => panic!("индекс должен читаться: {other:?}"),
    };
    assert_eq!(docs.len(), 2, "отмена не должна стирать индекс");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn highlighted_job_marks_query() {
    let job = highlighted_job("План-график.xlsx", "граф");
    assert_eq!(job.text, "План-график.xlsx", "текст не должен меняться");
    let marked = job
        .sections
        .iter()
        .filter(|s| s.format.background != egui::Color32::TRANSPARENT)
        .count();
    assert_eq!(marked, 1, "одно вхождение подсвечено");
}

#[test]
fn search_starts_after_three_characters() {
    assert!(!query_ready(""));
    assert!(!query_ready("ab"));
    assert!(!query_ready(" a "), "пробелы не считаются");
    assert!(query_ready("abc"));
    assert!(query_ready("Доб"));
    assert!(query_ready(" Доброква "));
}

#[test]
fn idle_rule_needs_ten_minutes_and_roots() {
    // Порог — 10 минут; без папок и после уже сделанной индексации не запускаем.
    assert!(!should_auto_index(599, false, true));
    assert!(should_auto_index(600, false, true));
    assert!(
        !should_auto_index(600, true, true),
        "в этом простое уже индексировали"
    );
    assert!(
        !should_auto_index(600, false, false),
        "нет папок для индексации"
    );
}

#[test]
fn wake_gap_detection_ignores_normal_frames() {
    assert!(!is_wake_gap(0));
    assert!(!is_wake_gap(1));
    assert!(!is_wake_gap(29));
    assert!(is_wake_gap(30));
    assert!(is_wake_gap(3600), "сон на час — пробуждение");
}

#[test]
fn badges_match_file_types() {
    assert_eq!(badge_style("a.pdf").1, "PDF");
    assert_eq!(badge_style("a.XLSX").1, "XLSX");
    assert_eq!(badge_style("a.doc").1, "DOCX");
    assert_eq!(badge_style("a.pptx").1, "PPTX");
    assert_eq!(badge_style("a.bin").1, "FILE");
    assert_eq!(badge_style("a.pdf").0, C_PDF);
}

#[test]
fn all_query_occurrences_are_highlighted() {
    let mut job = egui::text::LayoutJob::default();
    let base = egui::TextFormat::default();
    let hi = egui::TextFormat {
        background: C_HIGHLIGHT,
        ..Default::default()
    };
    push_highlighted(&mut job, "Проект и проект, ПРОЕКТ", "проект", &base, &hi);
    let marked = job
        .sections
        .iter()
        .filter(|s| s.format.background == C_HIGHLIGHT)
        .count();
    assert_eq!(marked, 3, "все вхождения должны быть подсвечены");
    assert_eq!(job.text, "Проект и проект, ПРОЕКТ");
}

#[test]
fn found_count_uses_real_total_instead_of_limit() {
    // Движок отдал 200 хитов при реальном total=543: без фильтров показываем 543.
    assert_eq!(reported_found_count(543, None), 543);
    // С клиентским фильтром показываем число после фильтрации.
    assert_eq!(reported_found_count(543, Some(37)), 37);
}

#[test]
fn ico_contains_multiple_sizes_for_windows_scaling() {
    let bytes: &[u8] = include_bytes!("../../../assets/poiskovik.ico");
    assert!(bytes.len() > 1024);
    assert_eq!(u16::from_le_bytes([bytes[0], bytes[1]]), 0);
    assert_eq!(u16::from_le_bytes([bytes[2], bytes[3]]), 1);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    assert!(count >= 5, "в ICO должно быть несколько размеров: {count}");
    let mut sizes = Vec::new();
    for i in 0..count {
        let off = 6 + i * 16;
        let w = if bytes[off] == 0 {
            256
        } else {
            bytes[off] as usize
        };
        let h = if bytes[off + 1] == 0 {
            256
        } else {
            bytes[off + 1] as usize
        };
        assert_eq!(w, h, "ICO содержит квадратные значки");
        sizes.push(w);
    }
    for want in [16, 32, 48, 256] {
        assert!(sizes.contains(&want), "в ICO нет размера {want}: {sizes:?}");
    }
}

#[test]
fn result_actions_match_requirements_and_menu_order() {
    let labels: Vec<&str> = FileAction::MENU.iter().map(|a| a.label()).collect();
    assert_eq!(
        &labels[..4],
        &[
            "Открыть",
            "Открыть каталог",
            "Копировать путь",
            "Копировать файл"
        ]
    );
    assert!(labels.contains(&"Открыть с помощью…"));
    assert!(labels.contains(&"Свойства"));
    let tabs: Vec<&str> = SettingsTab::ALL.iter().map(|t| t.label()).collect();
    assert_eq!(
        tabs,
        vec![
            "Общие",
            "Папки и индексация",
            "Поиск",
            "Внешний вид",
            "О программе"
        ]
    );
}

#[cfg(windows)]
#[test]
fn clipboard_separates_file_and_path_and_reports_missing_files() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("poiskovik_clip_{}_{}", std::process::id(), unique));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("буфер.txt");
    std::fs::write(&file, "содержимое для буфера").unwrap();
    let path = file.to_string_lossy().into_owned();

    copy_file_to_clipboard(&path).expect("файл должен попасть в CF_HDROP");
    let files = clipboard_files_for_test();
    assert_eq!(files.len(), 1, "в буфере один файл: {files:?}");
    let got = files[0].to_lowercase();
    assert!(
        got.ends_with("буфер.txt")
            && got.contains(&dir.file_name().unwrap().to_string_lossy().to_lowercase()),
        "путь файла в CF_HDROP: {}",
        files[0]
    );
    assert!(
        clipboard_text_for_test().is_none(),
        "копирование файла не должно подменяться текстом пути"
    );

    let text_path = r"C:\work\проект\отчёт.pdf";
    copy_text_to_clipboard(text_path).expect("текст пути в буфере");
    assert_eq!(clipboard_text_for_test().as_deref(), Some(text_path));
    assert!(
        clipboard_files_for_test().is_empty(),
        "копирование пути не должно подменяться файлом"
    );

    let missing = dir.join("удалённый.txt").to_string_lossy().into_owned();
    let err = copy_file_to_clipboard(&missing).unwrap_err();
    assert!(err.contains("не найден"), "понятная ошибка: {err}");
    let err = open_path(&missing).unwrap_err();
    assert!(err.contains("не найден"), "понятная ошибка открытия: {err}");
    let err = reveal_in_folder(&missing).unwrap_err();
    assert!(err.contains("не найден"), "понятная ошибка каталога: {err}");
    let _ = copy_file_to_clipboard(&dir.to_string_lossy());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn footer_does_not_claim_zero_results_before_search() {
    assert_eq!(footer_summary("", 0, false), "Введите запрос для поиска");
    assert_eq!(footer_summary("   ", 0, false), "Введите запрос для поиска");
    assert_eq!(footer_summary("пр", 0, false), "Введите минимум 3 символа");
    assert_eq!(footer_summary("проект", 0, true), "Идёт поиск…");
    assert_eq!(footer_summary("проект", 0, false), "Найдено: 0 файлов");
    assert_eq!(footer_summary("проект", 1, false), "Найдено: 1 файл");
    assert_eq!(footer_summary("проект", 5, false), "Найдено: 5 файлов");
}

#[test]
fn light_palette_matches_mockup() {
    assert_eq!(C_BG, egui::Color32::from_rgb(248, 249, 251));
    assert_eq!(C_WINDOW, egui::Color32::from_rgb(255, 255, 255));
    assert_eq!(C_BORDER, egui::Color32::from_rgb(226, 232, 239));
    assert_eq!(C_TEXT, egui::Color32::from_rgb(32, 41, 54));
    assert_eq!(C_MUTED, egui::Color32::from_rgb(107, 119, 135));
    assert_eq!(C_CHIP_ACTIVE_BG, egui::Color32::from_rgb(227, 239, 252));
    assert_eq!(C_ACCENT, egui::Color32::from_rgb(23, 107, 193));
    assert_eq!(C_ACCENT_TEXT, egui::Color32::from_rgb(7, 94, 174));
    assert_eq!(C_SELECTED, egui::Color32::from_rgb(241, 247, 254));
    assert_eq!(C_HOVER, egui::Color32::from_rgb(232, 238, 245));
    assert_eq!(C_TITLEBAR, egui::Color32::from_rgb(242, 245, 249));
    assert_eq!(C_SEARCH_BORDER, egui::Color32::from_rgb(185, 201, 220));
    assert_eq!(C_EMPTY_BG, egui::Color32::from_rgb(238, 245, 253));
    assert_eq!(C_HIGHLIGHT, egui::Color32::from_rgb(254, 240, 138));
    assert_eq!(C_ONLINE, egui::Color32::from_rgb(53, 141, 91));
    assert_eq!(C_PDF, egui::Color32::from_rgb(180, 83, 75));
    assert_eq!(C_XLS, egui::Color32::from_rgb(79, 138, 107));
    assert_eq!(C_DOC, egui::Color32::from_rgb(74, 111, 165));
}
