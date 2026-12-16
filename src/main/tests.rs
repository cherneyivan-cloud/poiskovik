use super::*;
use poiskovik::web::{
    filetime_from_ms, host_is_local, icon_for, parse_query, results_page, url_decode, xml_escape,
};

fn test_doc(id: u64, path: &str, category: poiskovik::core::Category) -> Document {
    Document {
        id,
        path: path.to_string(),
        file_name: path.to_string(),
        category,
        size: 0,
        mtime_ms: 0,
        title: None,
        content: String::new(),
        email: None,
    }
}

#[test]
fn merge_scanned_keeps_external_sources() {
    use poiskovik::core::Category;
    let file = test_doc(7, "C:\\a\\b.txt", Category::File);
    let mail = test_doc(8, "tb://profile#1", Category::Email);
    let web = test_doc(9, "https://example.com/", Category::Web);
    let merged = storage::merge_scanned(vec![file], vec![mail, web]);
    assert_eq!(merged.len(), 3, "внешние источники должны сохраниться");
    assert!(merged.iter().any(|d| d.path.starts_with("tb://")));
    assert!(merged.iter().any(|d| d.path.starts_with("https://")));
    let ids: Vec<u64> = merged.iter().map(|d| d.id).collect();
    assert_eq!(ids, [0, 1, 2], "id перенумерованы без дублей");
}

#[test]
fn upsert_web_keeps_richer_content() {
    use poiskovik::core::Category;
    let mut docs = vec![Document {
        path: "https://example.com/".into(),
        category: Category::Web,
        title: Some("Страница".into()),
        content: "полный текст страницы".into(),
        ..test_doc(0, "https://example.com/", Category::Web)
    }];
    let mut next_id = 1;
    // История по тому же URL не должна затирать текст из кэша.
    upsert_web(
        &mut docs,
        &mut next_id,
        "https://example.com/",
        Some("История".into()),
        "заголовок и url".into(),
        100,
    );
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].content, "полный текст страницы");
    assert_eq!(docs[0].title.as_deref(), Some("Страница"));
    assert_eq!(docs[0].mtime_ms, 100, "дата из истории подставляется");

    // Новый URL добавляется с уникальным id.
    upsert_web(
        &mut docs,
        &mut next_id,
        "https://new.example/",
        None,
        "x".into(),
        0,
    );
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[1].id, 1);
}

#[test]
fn watcher_helpers_replace_and_remove_docs() {
    use poiskovik::core::Category;
    let mut docs = vec![
        test_doc(0, "C:\\w\\a.txt", Category::File),
        test_doc(1, "C:\\w\\bundle.zip!inner.txt", Category::File),
        test_doc(2, "C:\\w\\sub\\c.txt", Category::File),
        test_doc(3, "https://example.com/", Category::Web),
    ];

    // Изменение файла заменяет и его, и раскрытые записи архива.
    replace_file_docs(
        &mut docs,
        "C:\\w\\a.txt",
        vec![test_doc(9, "C:\\w\\a.txt", Category::Text)],
    );
    assert_eq!(docs.iter().filter(|d| d.path == "C:\\w\\a.txt").count(), 1);
    replace_file_docs(
        &mut docs,
        "C:\\w\\bundle.zip",
        vec![test_doc(10, "C:\\w\\bundle.zip!new.txt", Category::Text)],
    );
    assert!(!docs.iter().any(|d| d.path.contains("bundle.zip!inner.txt")));
    assert!(docs.iter().any(|d| d.path.contains("bundle.zip!new.txt")));

    // Удаление каталога убирает всё поддерево, но не внешние источники.
    remove_path_docs(&mut docs, "C:\\w");
    assert!(docs.iter().all(|d| d.path.starts_with("https://")));
}

#[test]
fn html_page_escapes_document_text_and_has_buttons() {
    let mut doc = test_doc(0, "C:\\a\\zebra<script>.txt", Category::File);
    doc.file_name = "zebra<script>.txt".into();
    doc.title = Some("<img src=x onerror=alert(1)>".into());
    doc.content = "before <script>alert(1)</script> zebra after".into();
    let index = Index::build(vec![doc]);
    let hits = index.search("zebra", &SearchOptions::default());
    let page = results_page("zebra", &hits, hits.len(), index.len(), None);
    assert!(
        page.contains("&lt;script&gt;"),
        "текст должен быть экранирован"
    );
    assert!(
        !page.contains("<script>alert"),
        "чужой script не должен попасть как тег"
    );
    assert!(page.contains("Открыть папку"), "кнопка папки");
    assert!(page.contains("Копировать путь"), "кнопка копирования");
    assert!(page.contains("Инфо"), "кнопка информации");
    assert!(
        page.contains("Искать в интернете"),
        "кнопка интернет-поиска"
    );

    // До трёх символов поиск не запускается — подсказка на странице.
    let short = results_page("ab", &[], 0, index.len(), None);
    assert!(short.contains("минимум 3 символа"), "страница: {short}");
}

#[test]
fn host_must_match_exactly() {
    // Локальные адреса (с портом и без).
    for h in [
        "127.0.0.1",
        "127.0.0.1:4664",
        "localhost",
        "localhost:4664",
        "[::1]",
        "[::1]:4664",
        "LocalHost:80",
    ] {
        let req = format!("GET / HTTP/1.1\r\nHost: {h}\r\n\r\n");
        assert!(host_is_local(&req), "должен быть локальным: {h}");
    }
    // Чужие хосты, в т.ч. с локальным префиксом (DNS-rebinding).
    for h in [
        "127.0.0.1.evil.com",
        "localhost.evil.com",
        "evil.com",
        "127.0.0.10",
        "localhost:abc",
        "10.0.0.1:4664",
        "[::2]:4664",
    ] {
        let req = format!("GET / HTTP/1.1\r\nHost: {h}\r\n\r\n");
        assert!(!host_is_local(&req), "не должен быть локальным: {h}");
    }
    // Нет заголовка Host — не локальный.
    assert!(!host_is_local("GET / HTTP/1.1\r\n\r\n"));
}

#[test]
fn xml_escape_removes_invalid_control_chars() {
    assert_eq!(xml_escape("a\u{1}b<&>"), "ab&lt;&amp;&gt;");
    assert_eq!(xml_escape("tab\tlf\ncr\r"), "tab\tlf\ncr\r");
}

#[test]
fn filetime_is_100ns_since_1601() {
    // 2026-01-01T00:00:00Z = 1767225600000 ms; FILETIME = (ms + 11644473600000) * 10 000.
    let ft = filetime_from_ms(1_767_225_600_000);
    assert_eq!(ft, 134_116_992_000_000_000);
    assert_eq!(filetime_from_ms(0), 0);
    assert_eq!(filetime_from_ms(-5), 0);
}

#[test]
fn icons_match_categories() {
    use poiskovik::core::Category;
    assert_eq!(icon_for(Category::Email), "/email.gif");
    assert_eq!(icon_for(Category::Web), "/web.gif");
    assert_eq!(icon_for(Category::File), "/file.gif");
}

#[test]
fn url_decoding() {
    assert_eq!(url_decode("a+b%20c"), "a b c");
    assert_eq!(url_decode("%D0%BE"), "о");
    assert_eq!(url_decode("bad%zz"), "bad%zz");
}

#[test]
fn query_parsing() {
    let (q, n) = parse_query("/search&s=token?q=hello+world&num=5&format=xml");
    assert_eq!(q, "hello world");
    assert_eq!(n, 5);
    let (q, n) = parse_query("/search?q=test&category=email&num=3");
    assert_eq!(q, "test category:email");
    assert_eq!(n, 3);
    let (q, _) = parse_query("/search?category=web");
    assert_eq!(q, "category:web");
    let (q, n) = parse_query("/search");
    assert_eq!(q, "");
    assert_eq!(n, 10);
}

#[test]
fn xml_escaping() {
    assert_eq!(xml_escape("a<b&c>"), "a&lt;b&amp;c&gt;");
}
