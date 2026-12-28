//! Интеграционные тесты Outlook PST/OST: индексация в Tantivy, поиск по
//! телу/отправителю/теме/вложениям/папке и обновление индекса при замене и
//! удалении хранилища.

use std::path::PathBuf;
use std::sync::Once;
use std::sync::atomic::AtomicBool;

use poiskovik::core::Category;
use poiskovik::indexer::incremental;
use poiskovik::indexer::streaming::index_folders_streaming;
use poiskovik::indexer::{ScanProgress, pst};
use poiskovik::search::tantivy_engine::TantivyEngine;
use poiskovik::search::{SearchHit, SearchOptions};
use poiskovik::storage;

static OUTLOOK_ENV: Once = Once::new();

fn enable_outlook() {
    OUTLOOK_ENV.call_once(|| {
        // SAFETY: тесты этого файла не читают переменную параллельно до Once.
        unsafe { std::env::set_var("GDESKTOP_OUTLOOK", "1") };
    });
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("outlook")
        .join(name)
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "poiskovik_outlook_{tag}_{}_{}",
        std::process::id(),
        unique()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn index_root(
    index_dir: &std::path::Path,
    root: &std::path::Path,
) -> poiskovik::indexer::streaming::StreamIndexSummary {
    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let roots = vec![root.to_string_lossy().into_owned()];
    index_folders_streaming(index_dir, &roots, &progress, &cancel).unwrap()
}

fn search(engine: &TantivyEngine, query: &str, advanced: bool) -> Vec<SearchHit> {
    engine.search(
        query,
        &SearchOptions {
            limit: 20,
            advanced,
            ..Default::default()
        },
    )
}

#[test]
fn pst_indexes_items_and_searches_mail_fields() {
    enable_outlook();
    let root = temp_dir("pst_root");
    let index_dir = temp_dir("pst_index");
    std::fs::copy(fixture("mail.pst"), root.join("mail.pst")).unwrap();
    // Обычный файл рядом: почтовый фильтр не должен находить его по слову в теле.
    std::fs::write(
        root.join("notes.txt"),
        "заметка: mention from: ada inside body without headers",
    )
    .unwrap();

    let summary = index_root(&index_dir, &root);
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.documents, 5, "4 письма + 1 текстовый файл");

    let meta = storage::load_docs_meta(&index_dir);
    let pst_paths: Vec<&String> = meta.keys().filter(|p| p.starts_with("pst://")).collect();
    assert_eq!(
        pst_paths.len(),
        4,
        "каждый элемент PST — отдельный документ"
    );
    assert!(
        pst_paths
            .iter()
            .all(|p| p.contains("mail.pst#") && p.starts_with("pst://")),
        "пути Outlook: {pst_paths:?}"
    );
    let containers = storage::load_containers(&index_dir);
    let container_key = root.join("mail.pst").to_string_lossy().into_owned();
    assert!(
        containers.contains_key(&container_key),
        "PST должен быть учтён как контейнер: {:?}",
        containers.keys().collect::<Vec<_>>()
    );

    let engine = TantivyEngine::open(&index_dir).expect("Tantivy-индекс открылся");

    // Поиск по телу письма.
    let hits = search(&engine, "Analytical", false);
    assert_eq!(hits.len(), 1, "тело первого письма: {hits:?}");
    assert_eq!(hits[0].title, "Engine notes — draft");
    assert_eq!(hits[0].category, Category::Email);
    assert!(hits[0].path.starts_with("pst://"));
    assert!(hits[0].path.contains("mail.pst#"));
    assert_eq!(
        hits[0].mtime_ms, 1_790_251_200_000,
        "дата письма 2026-09-24T12:00:00Z"
    );

    // Почтовые фильтры работают и в обычном, и в расширенном синтаксисе.
    for advanced in [false, true] {
        let hits = search(&engine, "from:ada", advanced);
        assert_eq!(hits.len(), 2, "from:ada (advanced={advanced}): {hits:?}");
        assert!(
            hits.iter().any(|h| h.title == "Engine notes — draft"),
            "письмо от Ada: {hits:?}"
        );
        let hits = search(&engine, "from:ada@example.com", advanced);
        assert_eq!(hits.len(), 2, "from:ada@example.com (advanced={advanced})");
        assert!(search(&engine, "from:grace", advanced).is_empty());
        let hits = search(&engine, "to:grace@example.com", advanced);
        assert_eq!(hits.len(), 4, "to: (advanced={advanced}): {hits:?}");
        let hits = search(&engine, "cc:charles", advanced);
        assert_eq!(hits.len(), 4, "cc: (advanced={advanced}): {hits:?}");
        let hits = search(&engine, "subject:Newsletter", advanced);
        assert_eq!(hits.len(), 1, "subject: (advanced={advanced}): {hits:?}");
        assert_eq!(hits[0].title, "Newsletter");
        // Обычный файл со словом ada в теле не является письмом.
        let hits = search(&engine, "from:ada", advanced);
        assert!(
            hits.iter().all(|h| h.path.starts_with("pst://")),
            "фильтр from: не должен находить notes.txt: {hits:?}"
        );
    }

    // Поиск по папке (поле folder в тексте элемента) и вложениям.
    let hits = search(&engine, "Projects", false);
    assert_eq!(
        hits.len(),
        2,
        "письма из Projects и Projects/Engine: {hits:?}"
    );
    let hits = search(&engine, "\"Notes on the Engine.txt\"", false);
    assert_eq!(hits.len(), 1, "имя вложения проиндексировано: {hits:?}");
    assert_eq!(hits[0].title, "Engine notes — draft");

    // Similarly для категории.
    assert_eq!(search(&engine, "category:email", true).len(), 4);

    // Виртуальный путь pst:// нельзя открыть в ShellExecute — письмо
    // материализуется во временный .eml из текста индекса.
    let hit = search(&engine, "Analytical", false).remove(0);
    assert_eq!(
        pst::outlook_source_path(&hit.path).as_deref(),
        Some(root.join("mail.pst").to_string_lossy().as_ref())
    );
    let eml = pst::materialize_outlook_eml(&index_dir, &hit.path).expect("eml");
    let eml_text = std::fs::read_to_string(&eml).unwrap();
    let header_block = eml_text.split("\n\n").next().unwrap_or("");
    assert!(
        header_block.is_ascii(),
        "заголовки .eml должны быть ASCII/RFC 2047: {header_block}"
    );
    assert!(
        eml_text.contains("Subject: =?UTF-8?B?"),
        "не-ASCII тема кодируется RFC 2047: {eml_text}"
    );
    assert!(eml_text.contains("Here are the notes on the Analytical Engine."));
    let _ = std::fs::remove_file(&eml);

    // Повторный проход по неизменённому PST переиспользует контейнер без дублей.
    let again = index_root(&index_dir, &root);
    assert_eq!(again.errors, 0);
    assert_eq!(again.documents, 5);
    assert_eq!(
        again.reused, 2,
        "PST-контейнер и notes.txt не переразбираются"
    );
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert_eq!(search(&engine, "Analytical", false).len(), 1);

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);
}

#[test]
fn ost_and_non_mail_outlook_items_are_indexed_with_categories() {
    enable_outlook();
    let root = temp_dir("ost_root");
    let index_dir = temp_dir("ost_index");
    std::fs::copy(fixture("mail-2013.ost"), root.join("mail-2013.ost")).unwrap();
    let summary = index_root(&index_dir, &root);
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.documents, 4);
    let meta = storage::load_docs_meta(&index_dir);
    assert!(
        meta.keys()
            .all(|p| p.starts_with("pst://") && p.contains("mail-2013.ost#")),
        "ключи OST: {:?}",
        meta.keys().collect::<Vec<_>>()
    );
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert_eq!(search(&engine, "Analytical", false).len(), 1);
    assert_eq!(search(&engine, "from:ada", true).len(), 2);
    assert_eq!(search(&engine, "subject:Newsletter", true).len(), 1);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);

    // dist-list.pst: встреча, контакт и список рассылки.
    let root = temp_dir("dist_root");
    let index_dir = temp_dir("dist_index");
    std::fs::copy(fixture("dist-list.pst"), root.join("dist-list.pst")).unwrap();
    let summary = index_root(&index_dir, &root);
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.documents, 3);
    let meta = storage::load_docs_meta(&index_dir);
    let categories: Vec<&str> = meta.values().map(|i| i.category.as_str()).collect();
    assert_eq!(
        categories.iter().filter(|c| **c == "calendar").count(),
        1,
        "категории: {categories:?}"
    );
    assert_eq!(
        categories.iter().filter(|c| **c == "contact").count(),
        2,
        "категории: {categories:?}"
    );
    let engine = TantivyEngine::open(&index_dir).unwrap();
    let hits = search(&engine, "complete test", false);
    assert_eq!(hits.len(), 1, "текст встречи: {hits:?}");
    assert_eq!(hits[0].category, Category::Calendar);
    // Проверка старых элементов (2014/2016 годы): дата извлечена и они находятся.
    assert_eq!(
        hits[0].mtime_ms, 1_470_097_632_000,
        "дата встречи 2016-08-02T00:27:12Z"
    );
    assert!(
        meta.values()
            .any(|i| i.title == "Test appointment" && i.mtime_ms == 1_470_097_632_000)
    );
    let old_contact = search(&engine, "subject:\"contact name 1\"", true);
    assert_eq!(
        old_contact.len(),
        1,
        "старый контакт 2014 года: {old_contact:?}"
    );
    assert!(
        old_contact[0].mtime_ms > 1_401_000_000_000 && old_contact[0].mtime_ms < 1_402_000_000_000,
        "дата контакта 2014 года: {}",
        old_contact[0].mtime_ms
    );
    assert_eq!(search(&engine, "category:contact", true).len(), 2);
    assert_eq!(search(&engine, "category:calendar", true).len(), 1);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);
}

#[test]
fn streaming_replaces_and_prunes_outlook_items_without_duplicates() {
    enable_outlook();
    let root = temp_dir("stream_root");
    let index_dir = temp_dir("stream_index");
    let pst_file = root.join("mail.pst");
    std::fs::copy(fixture("mail.pst"), &pst_file).unwrap();

    let first = index_root(&index_dir, &root);
    assert_eq!(first.errors, 0);
    assert_eq!(first.documents, 4);
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert_eq!(search(&engine, "Analytical", false).len(), 1);

    // Подменяем PST другим хранилищем (размер/дата меняются) — старые элементы
    // должны исчезнуть, новые появиться, без дублей.
    std::fs::copy(fixture("dist-list.pst"), &pst_file).unwrap();
    let second = index_root(&index_dir, &root);
    assert_eq!(second.errors, 0);
    assert_eq!(second.documents, 3, "старые 4 элемента заменены на 3");
    assert_eq!(second.appended, 3);
    let meta = storage::load_docs_meta(&index_dir);
    assert_eq!(meta.len(), 3);
    assert!(meta.keys().all(|p| p.starts_with("pst://")));
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert!(
        search(&engine, "Analytical", false).is_empty(),
        "старый текст удалён"
    );
    assert_eq!(search(&engine, "complete test", false).len(), 1);
    let containers = storage::load_containers(&index_dir);
    let key = pst_file.to_string_lossy().into_owned();
    assert_eq!(
        containers[&key].size,
        std::fs::metadata(&pst_file).unwrap().len()
    );

    // Неизменённый файл: повторный полный проход не создаёт дублей.
    let third = index_root(&index_dir, &root);
    assert_eq!(third.documents, 3);
    assert_eq!(third.appended, 0);
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert_eq!(search(&engine, "complete test", false).len(), 1);

    // Удаляем PST: все его элементы и запись контейнера должны исчезнуть.
    std::fs::remove_file(&pst_file).unwrap();
    let fourth = index_root(&index_dir, &root);
    assert_eq!(fourth.documents, 0, "элементы удалённого PST убраны");
    assert!(storage::load_docs_meta(&index_dir).is_empty());
    assert!(storage::load_containers(&index_dir).is_empty());
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert!(search(&engine, "complete test", false).is_empty());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);
}

#[test]
fn incremental_apply_updates_and_deletes_outlook_items() {
    enable_outlook();
    let root = temp_dir("inc_root");
    let index_dir = temp_dir("inc_index");
    let pst_file = root.join("mail.pst");
    std::fs::copy(fixture("mail.pst"), &pst_file).unwrap();
    let roots = vec![root.to_string_lossy().into_owned()];

    assert_eq!(index_root(&index_dir, &root).documents, 4);

    // Неизменённый файл — no-op.
    let outcome =
        incremental::apply_changes(&index_dir, &roots, std::slice::from_ref(&pst_file), None)
            .unwrap();
    match outcome {
        incremental::ApplyOutcome::Applied(sum) => {
            assert_eq!(sum.updated_docs, 0);
            assert_eq!(sum.removed, 0);
        }
        incremental::ApplyOutcome::Busy => panic!("индекс не должен быть занят"),
    }
    assert_eq!(storage::load_docs_meta(&index_dir).len(), 4);

    // Изменённый PST: точечное обновление удаляет устаревшие элементы.
    std::fs::copy(fixture("dist-list.pst"), &pst_file).unwrap();
    let outcome =
        incremental::apply_changes(&index_dir, &roots, std::slice::from_ref(&pst_file), None)
            .unwrap();
    match outcome {
        incremental::ApplyOutcome::Applied(sum) => {
            assert_eq!(sum.updated_files, 1);
            assert_eq!(sum.updated_docs, 3);
            // В фикстурах Entry.id двух элементов совпадают с прежними id
            // (ключи pst://...#id обновлены), остальные 2 старых элемента удалены.
            assert_eq!(sum.removed, 2, "устаревшие элементы удалены");
            assert_eq!(sum.errors, 0);
        }
        incremental::ApplyOutcome::Busy => panic!("индекс не должен быть занят"),
    }
    let meta = storage::load_docs_meta(&index_dir);
    assert_eq!(meta.len(), 3);
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert!(search(&engine, "Analytical", false).is_empty());
    assert_eq!(search(&engine, "complete test", false).len(), 1);
    drop(engine);

    // Удалённый PST: элементы удаляются из индекса и метаданных.
    std::fs::remove_file(&pst_file).unwrap();
    let outcome =
        incremental::apply_changes(&index_dir, &roots, std::slice::from_ref(&pst_file), None)
            .unwrap();
    match outcome {
        incremental::ApplyOutcome::Applied(sum) => {
            assert_eq!(sum.removed, 3);
            assert_eq!(sum.errors, 0);
        }
        incremental::ApplyOutcome::Busy => panic!("индекс не должен быть занят"),
    }
    assert!(storage::load_docs_meta(&index_dir).is_empty());
    assert!(storage::load_containers(&index_dir).is_empty());
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert!(search(&engine, "complete test", false).is_empty());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);
}

#[test]
fn broken_pst_does_not_erase_previous_items() {
    enable_outlook();
    let root = temp_dir("broken_root");
    let index_dir = temp_dir("broken_index");
    let pst_file = root.join("mail.pst");
    std::fs::copy(fixture("mail.pst"), &pst_file).unwrap();
    assert_eq!(index_root(&index_dir, &root).documents, 4);

    // Временно повреждённый/недоступный файл: ошибка учитывается, старые элементы остаются.
    std::fs::write(&pst_file, b"not a pst anymore").unwrap();
    let summary = index_root(&index_dir, &root);
    assert_eq!(summary.errors, 1);
    assert_eq!(summary.documents, 4, "прежние элементы Outlook сохранены");
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert_eq!(search(&engine, "Analytical", false).len(), 1);
    drop(engine);

    // Восстановленный файл снова обновляет индекс.
    std::fs::copy(fixture("dist-list.pst"), &pst_file).unwrap();
    let summary = index_root(&index_dir, &root);
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.documents, 3);
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert!(search(&engine, "Analytical", false).is_empty());
    assert_eq!(search(&engine, "complete test", false).len(), 1);

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);
}

#[test]
fn outlook_only_filter_and_short_term_prefix() {
    enable_outlook();
    let root = temp_dir("filter_root");
    let index_dir = temp_dir("filter_index");
    std::fs::copy(fixture("mail.pst"), root.join("mail.pst")).unwrap();
    std::fs::write(
        root.join("other.txt"),
        "Каширское шоссе — заметка вне Outlook; Analytical Engine",
    )
    .unwrap();
    let summary = index_root(&index_dir, &root);
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.documents, 5);
    let engine = TantivyEngine::open(&index_dir).unwrap();

    // `ш` в «Каширское ш.:» должно находить и «шоссе» (префикс короткого слова).
    let hits = search(&engine, "Каширское ш", false);
    assert_eq!(hits.len(), 1, "префикс «ш» находит шоссе: {hits:?}");
    assert_eq!(hits[0].file_name, "other.txt");

    // Обычный поиск видит и файл, и письма Outlook.
    let hits = search(&engine, "Analytical", false);
    assert_eq!(hits.len(), 2, "{hits:?}");
    // Серверный фильтр Outlook не теряет письма из-за top-N файлов и даёт точный total.
    let (hits, total) = engine.search_with_total(
        "Analytical",
        &SearchOptions {
            limit: 10,
            advanced: false,
            outlook_only: true,
            ..Default::default()
        },
    );
    assert_eq!(total, 1, "total считается после фильтра Outlook");
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.starts_with("pst://"));
    assert_eq!(hits[0].title, "Engine notes — draft");

    let (hits, total) = engine.search_with_total(
        "Каширское ш",
        &SearchOptions {
            limit: 10,
            advanced: false,
            outlook_only: true,
            ..Default::default()
        },
    );
    assert_eq!(total, 0, "файл вне Outlook исключён");
    assert!(hits.is_empty());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index_dir);
}

#[test]
fn outlook_indexing_is_enabled_by_default_in_scan_config() {
    enable_outlook();
    let config = poiskovik::indexer::ScanConfig::with_defaults(vec![]);
    assert!(
        !config
            .skip_extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case("pst") || e.eq_ignore_ascii_case("ost"))
    );
    assert!(pst::outlook_index_enabled());
}

#[test]
fn auto_outlook_indexing_discovers_outlook_dir() {
    enable_outlook();
    let outlook_dir = temp_dir("auto_outlook_dir");
    std::fs::copy(fixture("mail.pst"), outlook_dir.join("mail.pst")).unwrap();
    let index_dir = temp_dir("auto_outlook_index");
    let root_dir = temp_dir("auto_outlook_empty_root");
    let root_s = root_dir.to_string_lossy().into_owned();

    // SAFETY: переменную читает только этот тест (остальные используют явные roots).
    unsafe { std::env::set_var("GDESKTOP_OUTLOOK_DIR", &outlook_dir) };
    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let result = poiskovik::indexer::streaming::index_folders_streaming_preserving_with_outlook(
        &index_dir,
        std::slice::from_ref(&root_s),
        &[],
        &progress,
        &cancel,
    );
    // SAFETY: тот же тест; снимаем подмену каталога Outlook.
    unsafe { std::env::remove_var("GDESKTOP_OUTLOOK_DIR") };
    let summary = result.unwrap();
    assert_eq!(summary.errors, 0);
    assert_eq!(
        summary.documents, 4,
        "PST найден в каталоге Outlook автоматически"
    );
    let meta = storage::load_docs_meta(&index_dir);
    assert!(meta.keys().all(|p| p.starts_with("pst://")));
    let engine = TantivyEngine::open(&index_dir).unwrap();
    assert_eq!(search(&engine, "Analytical", false).len(), 1);
    assert_eq!(search(&engine, "from:ada", true).len(), 2);

    let _ = std::fs::remove_dir_all(&outlook_dir);
    let _ = std::fs::remove_dir_all(&index_dir);
    let _ = std::fs::remove_dir_all(&root_dir);
}
