use super::*;
use crate::core::Category;
use crate::indexer::{ScanConfig, scan};
use std::path::PathBuf;

fn corpus_index() -> Index {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("corpus");
    let report = scan(&ScanConfig::with_defaults(vec![root]));
    Index::build(report.documents)
}

fn names(hits: &[SearchHit]) -> Vec<String> {
    hits.iter().map(|h| h.file_name.clone()).collect()
}

#[test]
fn name_match_outranks_content_match() {
    let idx = corpus_index();
    let hits = idx.search(
        "gadmarc",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    let ns = names(&hits);
    let pos = |n: &str| ns.iter().position(|x| x == n).unwrap();
    assert!(pos("gadmarc_name.txt") < pos("plain_content.txt"));
    assert!(pos("gadmarc_both.txt") < pos("gadmarc_name.txt"));
}

#[test]
fn and_semantics() {
    let idx = corpus_index();
    let hits = idx.search(
        "quarterly report",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    assert_eq!(names(&hits), ["report.txt"]);
}

#[test]
fn phrase_match() {
    let idx = corpus_index();
    let hits = idx.search(
        "\"gadmarc quarterly report\"",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    assert_eq!(names(&hits), ["report.txt"]);
}

#[test]
fn minus_excludes() {
    let idx = corpus_index();
    let hits = idx.search(
        "gadmarc -three",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    let ns = names(&hits);
    assert!(!ns.iter().any(|n| n == "gadmarc_three.txt"));
    assert!(ns.iter().any(|n| n == "gadmarc_name.txt"));
}

#[test]
fn html_title_is_searchable() {
    let idx = corpus_index();
    let hits = idx.search(
        "webpage",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    assert_eq!(names(&hits), ["web_page.html"]);
}

#[test]
fn filetype_filter() {
    let idx = corpus_index();
    let hits = idx.search(
        "gadmarc filetype:html",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    assert_eq!(names(&hits), ["web_page.html"]);
}

#[test]
fn under_filter() {
    let idx = corpus_index();
    let hits = idx.search(
        "gadmarc under:docs",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    assert_eq!(names(&hits), ["report.txt"]);
}

#[test]
fn empty_query_returns_nothing() {
    let idx = corpus_index();
    assert!(idx.search("   ", &SearchOptions::default()).is_empty());
}

#[test]
fn snippet_highlights_term() {
    let idx = corpus_index();
    let hits = idx.search(
        "buried",
        &SearchOptions {
            limit: 20,
            ..Default::default()
        },
    );
    assert_eq!(hits[0].file_name, "deep_inside.txt");
    assert!(hits[0].snippet.contains("<b>buried</b>"));
}

#[test]
fn recency_ranking_orders_by_time() {
    let idx = corpus_index();
    let hits = idx.search(
        "gadmarc",
        &SearchOptions {
            ranking: Ranking::Recency,
            limit: 20,
            ..Default::default()
        },
    );
    let times: Vec<i64> = hits.iter().map(|h| h.mtime_ms).collect();
    let mut sorted = times.clone();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(times, sorted);
}

#[test]
fn category_of_hit_is_web_for_html() {
    let idx = corpus_index();
    let hits = idx.search(
        "webpage",
        &SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert_eq!(hits[0].category, Category::Web);
}

#[test]
fn snippet_highlights_cyrillic_term() {
    let idx = corpus_index();
    let hits = idx.search(
        "отчёт",
        &SearchOptions {
            limit: 5,
            ..Default::default()
        },
    );
    assert!(!hits.is_empty(), "кириллический запрос должен находиться");
    assert!(
        hits.iter().any(|h| h.snippet.contains("<b>")),
        "сниппет должен содержать подсветку без паники"
    );
}

#[test]
fn directory_name_is_searchable_like_gds() {
    // GDS индексирует и ищет по пути: запрос по имени каталога находит файлы
    // (подтверждено COM Query API, см. docs/calibration.md). Ранее ошибочно
    // считалось, что путь не участвует в поиске (oracle §6.7).
    let idx = corpus_index();
    let hits = idx.search(
        "corpus",
        &SearchOptions {
            limit: 50,
            ..Default::default()
        },
    );
    assert!(
        !hits.is_empty(),
        "по имени каталога 'corpus' должны находиться файлы: {:?}",
        names(&hits)
    );
    // Совпадение — по пути, а не по имени файла.
    assert!(
        hits.iter()
            .all(|h| !h.file_name.to_lowercase().contains("corpus")),
        "не ожидалось 'corpus' в именах файлов"
    );
}

#[test]
fn filetype_alias_html_matches_htm() {
    assert!(filetype_matches("page.htm", "html"));
    assert!(filetype_matches("page.HTML", "html"));
    assert!(filetype_matches("page.xhtml", "html"));
    assert!(!filetype_matches("page.txt", "html"));
}

#[test]
fn find_ci_is_case_insensitive_ascii_and_unicode() {
    let s = "Hello WORLD and more";
    let (a, b) = find_ci(s, "world").expect("ASCII без учёта регистра");
    assert_eq!(&s[a..b], "WORLD");

    let s2 = "ЖУРНАЛ Отчёты за год";
    let (a, b) = find_ci(s2, "отчёты").expect("кириллица без учёта регистра");
    assert_eq!(&s2[a..b], "Отчёты");
}

#[test]
fn find_ci_handles_large_text() {
    // Раньше здесь собирался Vec<(usize, char)> на весь документ.
    let mut s = "а".repeat(200_000);
    s.push_str("НУЖНОЕ");
    let (a, b) = find_ci(&s, "нужное").expect("термин в конце большого текста");
    assert_eq!(&s[a..b], "НУЖНОЕ");
}

#[test]
fn find_ci_returns_valid_byte_range() {
    let s = "Квартальный Отчёт за 2026";
    let (a, b) = find_ci(s, "отчёт").expect("найдено без учёта регистра");
    assert_eq!(&s[a..b], "Отчёт");
    assert!(find_ci(s, "нет").is_none());
}

fn make_doc(id: u64, name: &str, content: &str) -> crate::core::Document {
    crate::core::Document {
        id,
        path: format!("C:\\t\\{name}"),
        file_name: name.to_string(),
        category: Category::File,
        size: content.len() as u64,
        mtime_ms: 0,
        title: None,
        content: content.to_string(),
        email: None,
    }
}

#[test]
fn category_filter_limits_results() {
    let file = make_doc(0, "notes.txt", "needle in file");
    let mut web = make_doc(1, "page", "needle on page");
    web.category = Category::Web;
    let mut mail = make_doc(2, "mail", "needle in mail");
    mail.category = Category::Email;
    let idx = Index::build(vec![file.clone(), web, mail]);
    let hits = idx.search(
        "needle",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 3);
    let web_only = idx.search(
        "needle category:web",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(web_only.len(), 1);
    assert_eq!(web_only[0].category, Category::Web);
    let mail_only = idx.search(
        "needle type:mail",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(mail_only.len(), 1);
    assert_eq!(mail_only[0].category, Category::Email);
}

#[test]
fn category_aliases() {
    assert!(category_matches("file", "files"));
    assert!(category_matches("email", "mail"));
    assert!(category_matches("web", "history"));
    assert!(!category_matches("web", "file"));
}

#[test]
fn snippet_highlight_is_safe_for_markup() {
    let doc = make_doc(0, "x.txt", "before <b>fake</b> needle after");
    let idx = Index::build(vec![doc]);
    let hits = idx.search(
        "needle",
        &SearchOptions {
            limit: 1,
            ..Default::default()
        },
    );
    let hit = &hits[0];
    assert!(hit.snippet.contains("<b>needle</b>"));
    // Литеральный тег из документа остаётся текстом в безопасном сниппете.
    assert!(hit.snippet_plain.contains("<b>fake</b>"));
    let (a, b) = hit.snippet_highlight.expect("подсветка");
    assert_eq!(&hit.snippet_plain[a..b], "needle");
}

/// Калибровка по GDS: порядок содержимого следует сырому числу вхождений термина,
/// без нормализации на длину документа (см. docs/calibration.md).
#[test]
fn content_ranking_follows_raw_term_frequency() {
    let many = make_doc(0, "many.txt", &"zebra ".repeat(30));
    let few_long = make_doc(
        1,
        "few.txt",
        &format!("{} zebra {}", "filler ".repeat(2000), "tail ".repeat(2000)),
    );
    let idx = Index::build(vec![few_long, many]);
    let hits = idx.search(
        "zebra",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].file_name, "many.txt",
        "документ с большим числом вхождений должен быть выше, даже если он длиннее: {hits:?}"
    );
}

#[test]
fn postings_snapshot_keeps_doc_lengths() {
    let docs = vec![
        make_doc(0, "a.txt", "zebra one"),
        make_doc(1, "b.txt", "zebra two three four five"),
    ];
    let idx = Index::build(docs.clone());
    let mut buf = Vec::new();
    idx.write_postings(&mut buf).unwrap();
    let restored = Index::read_postings(docs, &buf[..], 64 * 1024 * 1024).expect("снимок читается");
    assert_eq!(restored.doc_len, idx.doc_len);
    let hits = restored.search("zebra", &SearchOptions::default());
    assert_eq!(hits.len(), 2);
}

#[test]
fn email_subject_is_not_counted_as_filename() {
    // P1-4: тема письма (file_name == title) не дублируется в поле имени.
    let mut d = make_doc(0, "zebra subject", "body without the word");
    d.title = Some("zebra subject".into());
    d.category = Category::Email;
    let idx = Index::build(vec![d]);
    let list = idx.postings.get("zebra").expect("posting");
    assert!(
        list.iter().all(|p| p.name == 0),
        "тема не должна быть в name"
    );
    assert!(
        list.iter().any(|p| p.title == 1),
        "тема должна быть в title"
    );
}

#[test]
fn hit_id_is_position_not_document_id() {
    // P2-8: у импортированных документов id могут иметь «дыры»; doc_id = позиция.
    let mut a = make_doc(0, "a.txt", "needle one");
    a.id = 100;
    let mut b = make_doc(1, "b.txt", "needle two");
    b.id = 7;
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "needle",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
    let ids: Vec<u64> = hits.iter().map(|h| h.id).collect();
    assert!(ids.contains(&0) && ids.contains(&1), "ids: {ids:?}");
}

#[test]
fn web_url_is_counted_once_via_path_not_name() {
    // P1-4: у web file_name = URL; он же в path — считаем только в path.
    let mut d = make_doc(0, "zebra", "content");
    d.path = "https://example.com/zebra".into();
    d.file_name = "https://example.com/zebra".into();
    d.title = Some("Page".into());
    d.category = Category::Web;
    let idx = Index::build(vec![d]);
    // Хост из URL попадает в поле пути и не дублируется в имени.
    let list = idx.postings.get("exampl").expect("posting хоста");
    assert!(
        list.iter().all(|p| p.name == 0),
        "URL не должен быть в name"
    );
    assert!(
        list.iter().any(|p| p.path >= 1),
        "хост URL должен быть в path"
    );
}

#[test]
fn postings_snapshot_rejects_corrupt_bounds_and_order() {
    // Зеркало раскладки `PostingsOwned`/`Posting` для ручной сборки «плохого» снимка.
    #[derive(serde::Serialize)]
    struct BadPosting {
        doc: u32,
        name: u32,
        title: u32,
        path: u32,
        content: u32,
        name_pos: Option<Box<[u32]>>,
        content_pos: Option<Box<[u32]>>,
    }
    #[derive(serde::Serialize)]
    struct BadSnapshot {
        postings: HashMap<String, Vec<BadPosting>>,
        hashes: Vec<u64>,
        doc_len: Vec<u32>,
    }
    fn encode(postings: HashMap<String, Vec<BadPosting>>) -> Vec<u8> {
        let snap = BadSnapshot {
            postings,
            hashes: vec![0],
            doc_len: vec![1],
        };
        let mut buf = Vec::new();
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .serialize_into(&mut buf, &snap)
            .unwrap();
        buf
    }
    fn p(doc: u32) -> BadPosting {
        BadPosting {
            doc,
            name: 0,
            title: 0,
            path: 0,
            content: 1,
            name_pos: None,
            content_pos: Some(vec![0].into_boxed_slice()),
        }
    }
    let docs = || vec![make_doc(0, "a.txt", "zebra one")];

    // doc за пределами списка документов — паника в `Index::doc` без проверки.
    let out_of_range = encode(HashMap::from([("zebra".to_string(), vec![p(5)])]));
    assert!(
        Index::read_postings(docs(), &out_of_range[..], 1 << 20).is_none(),
        "снимок с doc вне диапазона должен отклоняться"
    );

    // Постинги не отсортированы по doc — ломают бинарный поиск.
    let unsorted = encode(HashMap::from([("zebra".to_string(), vec![p(0), p(0)])]));
    assert!(
        Index::read_postings(docs(), &unsorted[..], 1 << 20).is_none(),
        "несортированные постинги должны отклоняться"
    );

    // Корректный снимок по-прежнему читается.
    let ok = encode(HashMap::from([("zebra".to_string(), vec![p(0)])]));
    assert!(Index::read_postings(docs(), &ok[..], 1 << 20).is_some());
}

#[test]
fn partial_name_finds_file() {
    // Ввод части имени находит файл: «Доброква» → «…Доброквашин…».
    let doc = make_doc(0, "Свод_БДР_Доходы_Доброквашин.xlsx", "");
    let other = make_doc(1, "другой.txt", "текст без совпадений");
    let idx = Index::build(vec![doc, other]);
    let hits = idx.search(
        "Доброква",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "должен найтись по части имени: {hits:?}");
    assert!(hits[0].file_name.contains("Доброквашин"));
    let (a, b) = hits[0].snippet_highlight.expect("подсветка");
    assert_eq!(&hits[0].snippet_plain[a..b], "Доброква");
}

#[test]
fn partial_word_in_content_finds_file() {
    // Префикс слова в тексте тоже находит документ: «Доброква» → «Доброквашин».
    let idx = Index::build(vec![make_doc(0, "x.txt", "Иванов Доброквашин подписал")]);
    let hits = idx.search("Доброква", &SearchOptions::default());
    assert_eq!(hits.len(), 1, "должен найтись по части слова: {hits:?}");
    let (a, b) = hits[0].snippet_highlight.expect("подсветка");
    assert_eq!(&hits[0].snippet_plain[a..b], "Доброква");
}

#[test]
fn negative_filters_exclude_documents() {
    let mut pdf = make_doc(1, "b.pdf", "needle in pdf");
    pdf.category = Category::File;
    let mut web = make_doc(2, "page", "needle on page");
    web.category = Category::Web;
    let other = make_doc(3, "other.txt", "без искомого слова");
    let idx = Index::build(vec![
        make_doc(0, "a.txt", "needle in text"),
        pdf,
        web,
        other,
    ]);

    let hits = idx.search(
        "needle -filetype:pdf",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert!(
        hits.iter().all(|h| h.file_name != "b.pdf"),
        "PDF не исключён"
    );

    let hits = idx.search(
        "needle -category:web",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert!(hits.iter().all(|h| h.category != Category::Web));

    // Запрос только из исключений: все документы, кроме содержащих слово.
    let hits = idx.search(
        "-needle",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "остаться должен только other.txt: {hits:?}");
    assert_eq!(hits[0].file_name, "other.txt");
}

#[test]
fn cjk_phrase_is_found() {
    let doc = make_doc(0, "zh.txt", "中文搜索 тест");
    let idx = Index::build(vec![doc]);
    for query in ["\"搜索\"", "\"中文搜索\"", "搜索"] {
        let hits = idx.search(
            query,
            &SearchOptions {
                limit: 5,
                ..Default::default()
            },
        );
        assert_eq!(
            hits.len(),
            1,
            "запрос {query} должен найти документ: {hits:?}"
        );
    }
}

#[test]
fn proximity_bonus_prefers_close_terms() {
    let close = make_doc(0, "close.txt", "alpha beta gamma delta");
    let far = make_doc(
        1,
        "far.txt",
        "alpha one two three four five six seven eight nine beta",
    );
    let idx = Index::build(vec![close, far]);
    let hits = idx.search(
        "alpha beta",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].file_name, "close.txt",
        "близкие термины должны ранжироваться выше"
    );
}

#[test]
fn version_markers_are_stripped() {
    for (name, base) in [
        ("Отчёт (1).docx", "Отчёт.docx"),
        ("Отчёт(2).docx", "Отчёт.docx"),
        ("report - copy.txt", "report.txt"),
        ("report - копия.txt", "report.txt"),
        ("report копия.txt", "report.txt"),
        ("report_v2.txt", "report.txt"),
        ("report v3.txt", "report.txt"),
        ("report-v4.txt", "report.txt"),
        ("plain.txt", "plain.txt"),
        ("archive.tar.gz", "archive.tar.gz"),
    ] {
        assert_eq!(version_base_name(name), base, "имя: {name}");
    }
}

#[test]
fn same_folder_versions_are_collapsed() {
    let a = make_doc(0, "report.txt", "first revision of the report");
    let b = make_doc(1, "report (1).txt", "second revision with more words");
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "revision",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(
        hits.len(),
        1,
        "версии в одной папке должны схлопнуться: {hits:?}"
    );
    assert_eq!(hits[0].versions, 2);
    assert_eq!(hits[0].copies, 1);
    assert_eq!(hits[0].version_paths.len(), 1);
}

#[test]
fn versions_in_different_folders_are_kept() {
    let mut a = make_doc(0, "report.txt", "revision one");
    let mut b = make_doc(1, "report (1).txt", "revision two");
    a.path = "C:\\one\\report.txt".into();
    b.path = "C:\\two\\report (1).txt".into();
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "revision",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|h| h.versions == 1));
}

#[test]
fn versions_grouped_even_when_copies_not_deduped() {
    // `--all-copies` (dedupe_copies=false) больше не отключает группировку версий.
    let a = make_doc(0, "report.txt", "first revision of the report");
    let b = make_doc(1, "report (1).txt", "second revision with more words");
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "revision",
        &SearchOptions {
            limit: 10,
            dedupe_copies: false,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "версии должны схлопнуться: {hits:?}");
    assert_eq!(hits[0].versions, 2);
    assert_eq!(hits[0].copies, 1);
}

#[test]
fn version_count_includes_versions_beyond_limit() {
    // Представитель в выборке, версия — за `limit`: счётчик всё равно полный.
    let a = make_doc(0, "report.txt", "revision revision revision one");
    let b = make_doc(1, "report (1).txt", "revision two");
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "revision",
        &SearchOptions {
            limit: 1,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].versions, 2, "{hits:?}");
    assert_eq!(hits[0].version_paths.len(), 1);
}

#[test]
fn threads_can_be_disabled_separately() {
    let idx = Index::build(vec![mail_doc(0, "Re: Бюджет"), mail_doc(1, "Fwd: Бюджет")]);
    let grouped = idx.search(
        "бюджет",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(grouped.len(), 1, "{grouped:?}");
    assert_eq!(grouped[0].thread, 2);
    let separate = idx.search(
        "бюджет",
        &SearchOptions {
            limit: 10,
            group_threads: false,
            ..Default::default()
        },
    );
    assert_eq!(separate.len(), 2, "{separate:?}");
    assert!(separate.iter().all(|h| h.thread == 1));
}

#[test]
fn version_group_key_is_case_insensitive_for_dir() {
    let k1 = version_group_key("C:\\Docs\\Report.txt", "Report.txt").unwrap();
    let k2 = version_group_key("c:\\docs\\report (1).txt", "report (1).txt").unwrap();
    assert_eq!(k1, k2);
    assert!(version_group_key("https://example.com/page", "page").is_none());
}

#[test]
fn thread_prefixes_are_stripped() {
    assert_eq!(strip_thread_prefixes("Re: Бюджет"), "Бюджет");
    assert_eq!(strip_thread_prefixes("Fwd: Re: Бюджет"), "Бюджет");
    assert_eq!(strip_thread_prefixes("RE:  Отчёт"), "Отчёт");
    assert_eq!(strip_thread_prefixes("Ответ: План"), "План");
    assert_eq!(strip_thread_prefixes("Бюджет"), "Бюджет");
}

fn mail_doc(id: u64, subject: &str) -> crate::core::Document {
    crate::core::Document {
        id,
        path: format!("tb://profile#{id}"),
        file_name: subject.to_string(),
        category: Category::Email,
        size: 10,
        mtime_ms: 0,
        title: Some(subject.to_string()),
        content: format!("subject: {subject}\nтело письма про бюджет"),
        email: None,
    }
}

#[test]
fn email_threads_are_grouped() {
    let mut other = mail_doc(3, "Другая тема");
    other.content = "другое письмо".into();
    let idx = Index::build(vec![
        mail_doc(0, "Re: Бюджет"),
        mail_doc(1, "Fwd: Бюджет"),
        mail_doc(2, "Бюджет"),
        other,
        make_doc(4, "budget.txt", "бюджет в файле"),
    ]);
    let hits = idx.search(
        "бюджет",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2, "ожидался тред + файл: {hits:?}");
    let thread = hits
        .iter()
        .find(|h| h.category == Category::Email)
        .expect("письмо должно быть");
    assert_eq!(thread.thread, 3);
    assert_eq!(thread.thread_paths.len(), 2);
    let file = hits
        .iter()
        .find(|h| h.category != Category::Email)
        .expect("файл должен быть");
    assert_eq!(file.thread, 1);
}

#[test]
fn identical_copies_are_collapsed() {
    let a = make_doc(0, "a.txt", "duplicate payload here");
    let b = make_doc(1, "b.txt", "duplicate payload here");
    let c = make_doc(2, "c.txt", "other text");
    let idx = Index::build(vec![a, b, c]);
    let hits = idx.search(
        "duplicate",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 1, "копии должны схлопнуться: {hits:?}");
    assert_eq!(hits[0].copies, 2);
    assert_eq!(hits[0].duplicate_paths.len(), 1);
    assert!(hits[0].duplicate_paths[0].ends_with("b.txt"));
}

#[test]
fn copies_are_kept_when_dedupe_disabled() {
    let a = make_doc(0, "a.txt", "duplicate payload here");
    let b = make_doc(1, "b.txt", "duplicate payload here");
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "duplicate",
        &SearchOptions {
            limit: 10,
            dedupe_copies: false,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|h| h.copies == 1));
}

#[test]
fn empty_documents_are_not_collapsed() {
    let a = make_doc(0, "empty1.txt", "");
    let b = make_doc(1, "empty2.txt", "");
    let idx = Index::build(vec![a, b]);
    let hits = idx.search(
        "filetype:txt",
        &SearchOptions {
            limit: 10,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
}

#[test]
fn dir_filter_matches_folder_name_before_limit() {
    let doc = |id: u64, path: &str, name: &str, content: &str| crate::core::Document {
        id,
        path: path.into(),
        file_name: name.into(),
        category: Category::File,
        size: content.len() as u64,
        mtime_ms: 0,
        title: None,
        content: content.into(),
        email: None,
    };
    let mut docs = vec![
        doc(
            0,
            "N:\\other\\1695.20-ТКР2.3.1\\target.txt",
            "target.txt",
            "projectmarker",
        ),
        doc(
            1,
            "N:\\other\\1695.20-ТКР2.3.1.pdf",
            "1695.20-ТКР2.3.1.pdf",
            "projectmarker",
        ),
    ];
    for i in 0..20 {
        docs.push(doc(
            i + 10,
            &format!("N:\\other\\ranked{i}\\file.txt"),
            "file.txt",
            "projectmarker projectmarker projectmarker",
        ));
    }
    let idx = Index::build(docs);
    let opts = SearchOptions {
        limit: 1,
        dir_filter: Some("1695.20-ТКР2.3.1".into()),
        ..Default::default()
    };
    let (hits, total) = idx.search_with_total("projectmarker", &opts);
    assert_eq!(total, 1, "фильтр применяется до limit/ранжирования");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].file_name, "target.txt");

    // Несколько слов фильтра должны все встречаться в пути каталога.
    let (hits, total) = idx.search_with_total(
        "projectmarker",
        &SearchOptions {
            limit: 5,
            dir_filter: Some("other 1695.20".into()),
            ..Default::default()
        },
    );
    assert_eq!(total, 1);
    assert_eq!(hits[0].file_name, "target.txt");

    // Имя файла не участвует в фильтре по папке.
    let (hits, total) = idx.search_with_total(
        "projectmarker",
        &SearchOptions {
            limit: 5,
            dir_filter: Some("target.txt".into()),
            ..Default::default()
        },
    );
    assert_eq!(total, 0);
    assert!(hits.is_empty());
}

#[test]
fn collapse_respects_limit() {
    // Три уникальных документа + копия первого: при limit=2 остаётся два результата.
    let a = make_doc(0, "a.txt", "needle one");
    let b = make_doc(1, "b.txt", "needle two");
    let c = make_doc(2, "c.txt", "needle three");
    let a2 = make_doc(3, "a-copy.txt", "needle one");
    let idx = Index::build(vec![a, b, c, a2]);
    let hits = idx.search(
        "needle",
        &SearchOptions {
            limit: 2,
            ..Default::default()
        },
    );
    assert_eq!(hits.len(), 2);
    let dup = hits
        .iter()
        .find(|h| h.copies == 2)
        .expect("копия должна быть схлопнута в один результат");
    assert!(dup.file_name.ends_with(".txt"));
    assert_eq!(dup.duplicate_paths.len(), 1);
}
