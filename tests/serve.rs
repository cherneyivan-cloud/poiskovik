//! Интеграционный тест локального HTTP-API (`poiskovik-cli serve`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_poiskovik-cli")
}

fn free_port() -> u16 {
    // Простой способ взять свободный порт: слушаем 0 и смотрим адрес.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[test]
fn serve_returns_xml_results() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "poiskovik_serve_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let dir_s = dir.to_string_lossy().into_owned();

    // Индексируем корпус.
    let out = Command::new(bin())
        .args(["--index-dir", &dir_s, "index", "tests/corpus"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .unwrap();
    assert!(out.status.success());

    let port = free_port();
    let mut child = Command::new(bin())
        .args(["--index-dir", &dir_s, "serve", "--port", &port.to_string()])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Ждём, пока сервер поднимется.
    let mut stream = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", port)) {
            stream = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut stream = stream.expect("сервер не поднялся");

    stream
        .write_all(b"GET /search?q=gadmarc&num=3&format=xml HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();

    assert!(response.contains("200 OK"), "ответ: {response}");
    assert!(response.contains("<results count="), "ответ: {response}");
    assert!(response.contains("gadmarc"), "ответ: {response}");

    // HTML-страница поиска: строка интернет-поиска, кнопки результата, локальный API.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut health = String::new();
    stream.read_to_string(&mut health).unwrap();
    assert!(
        health.contains("poiskovik-ok"),
        "опознавательный ответ /health: {health}"
    );

    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .write_all(b"GET /?q=gadmarc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    assert!(page.contains("text/html"), "ответ: {page}");
    assert!(page.contains("Искать в интернете"), "страница: {page}");
    assert!(page.contains("Открыть папку"), "страница: {page}");
    assert!(page.contains("Копировать путь"), "страница: {page}");
    assert!(page.contains("Тип файла"), "страница: {page}");
    assert!(page.contains("data-tab=\"dwg\""), "страница: {page}");
    assert!(page.contains("Таблицы"), "страница: {page}");
    assert!(page.contains("Документы"), "страница: {page}");
    assert!(page.contains("Дата изменения"), "страница: {page}");
    assert!(page.contains("Папка"), "страница: {page}");
    assert!(page.contains("/api/open?mode="), "страница: {page}");
    assert!(page.contains("data-raw="), "страница: {page}");

    // Без параметра path эндпоинт открытия отклоняет запрос; GET без заголовка —
    // 403, POST без кастомного заголовка — 403, чужой путь/кавычка — 400/403.
    let request_open = |text: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(text.as_bytes()).unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        response
    };
    let get_open = request_open(
        "GET /api/open?path=C%3A%5CWindows%5Cwin.ini HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    assert!(
        get_open.contains("403 Forbidden"),
        "GET /api/open: {get_open}"
    );

    let no_header = request_open(
        "POST /api/open?path=C%3A%5CWindows%5Cwin.ini HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    assert!(
        no_header.contains("403 Forbidden"),
        "без заголовка: {no_header}"
    );

    let no_path = request_open(
        "POST /api/open HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Requested-With: poiskovik-open\r\n\r\n",
    );
    assert!(no_path.contains("400 Bad Request"), "ответ: {no_path}");

    let outside = request_open(
        "POST /api/open?path=C%3A%5CWindows%5Cwin.ini HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Requested-With: poiskovik-open\r\n\r\n",
    );
    assert!(
        outside.contains("400 Bad Request") || outside.contains("403 Forbidden"),
        "вне корней: {outside}"
    );

    let quote = request_open(
        "POST /api/open?path=C%3A%5Cbad%22quote HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Requested-With: poiskovik-open\r\n\r\n",
    );
    assert!(quote.contains("400 Bad Request"), "кавычка: {quote}");

    let page_headers = request_open("GET /?q=gadmarc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(
        page_headers.contains("X-Content-Type-Options: nosniff"),
        "заголовки: {page_headers}"
    );
    assert!(
        page_headers.contains("Referrer-Policy: no-referrer"),
        "заголовки: {page_headers}"
    );
    assert!(
        page_headers.contains("X-Requested-With"),
        "JS страницы шлёт заголовок: {page_headers}"
    );

    // Ограничение по категории (как в Query API оригинала): календарей в корпусе нет.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .write_all(b"GET /search?category=calendar&num=3 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        response.contains("<results count=\"0\">"),
        "category=calendar должен дать 0: {response}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn background_server_serves_from_current_process() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "poiskovik_serve_bg_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let index_s = dir.to_string_lossy().into_owned();
    let out = Command::new(bin())
        .args(["--index-dir", &index_s, "index", "tests/corpus"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .unwrap();
    assert!(out.status.success());
    let port = poiskovik::web::start_in_background(free_port(), 20, None, &dir)
        .expect("фоновый сервер в текущем процессе");
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("соединение с сервером");
    s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    s.read_to_string(&mut response).unwrap();
    assert!(response.contains("poiskovik-ok"), "ответ: {response}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn web_and_desktop_report_real_total_beyond_limit() {
    // 120 совпадений: HTML-страница отдаёт только 100 карточек, но счётчик
    // должен показывать реальные 120 (как и окно GUI), а не размер выборки.
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "poiskovik_serve_total_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let corpus = dir.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    for i in 0..120 {
        std::fs::write(
            corpus.join(format!("file_{i:03}.txt")),
            format!("needlecommon unique marker {i}"),
        )
        .unwrap();
    }
    let index = dir.join("index");
    let corpus_s = corpus.to_string_lossy().into_owned();
    let index_s = index.to_string_lossy().into_owned();
    let out = Command::new(bin())
        .args(["--index-dir", &index_s, "index", &corpus_s])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .unwrap();
    assert!(out.status.success());

    let port =
        poiskovik::web::start_in_background(free_port(), 20, None, &index).expect("фоновый сервер");
    let request = |target: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(
            format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        response
    };
    let html = request("/?q=needlecommon");
    assert!(
        html.contains("const TOTAL=120;"),
        "HTML должен передавать точный total в JS"
    );
    assert!(
        html.contains("Найдено: 120 файлов"),
        "серверный статус должен показывать 120 файлов"
    );
    assert!(
        html.contains("Показано ") && html.contains("const TOTAL=120;"),
        "пагинация и точный total передаются на страницу"
    );
    let xml = request("/search?q=needlecommon&format=xml&num=10");
    assert!(
        xml.contains("<results count=\"120\">"),
        "XML count должен быть точным total: {}",
        &xml[..xml.len().min(300)]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn serve_rejects_foreign_host_and_checks_token() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "poiskovik_serve_token_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let dir_s = dir.to_string_lossy().into_owned();
    let out = Command::new(bin())
        .args(["--index-dir", &dir_s, "index", "tests/corpus"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .unwrap();
    assert!(out.status.success());

    let port = free_port();
    let mut child = Command::new(bin())
        .args(["--index-dir", &dir_s, "serve", "--port", &port.to_string()])
        .env("GDESKTOP_SERVE_TOKEN", "secret")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Ждём запуска.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && TcpStream::connect(("127.0.0.1", port)).is_err() {
        std::thread::sleep(Duration::from_millis(100));
    }

    let request = |text: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(text.as_bytes()).unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        response
    };

    let foreign = request("GET /search?q=gadmarc&s=secret HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert!(foreign.contains("403 Forbidden"), "ответ: {foreign}");

    let no_token = request("GET /search?q=gadmarc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(no_token.contains("403 Forbidden"), "ответ: {no_token}");

    let ok = request("GET /search?q=gadmarc&s=secret HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(ok.contains("200 OK"), "ответ: {ok}");
    assert!(ok.contains("gadmarc"), "ответ: {ok}");

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn serve_reloads_index_after_reindex() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "poiskovik_serve_reload_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let corpus = dir.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("first.txt"), "zebraserve first").unwrap();
    let index = dir.join("index");
    let corpus_s = corpus.to_string_lossy().into_owned();
    let index_s = index.to_string_lossy().into_owned();

    let out = Command::new(bin())
        .args(["--index-dir", &index_s, "index", &corpus_s])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .unwrap();
    assert!(out.status.success());

    let port = free_port();
    let mut child = Command::new(bin())
        .args([
            "--index-dir",
            &index_s,
            "serve",
            "--port",
            &port.to_string(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && TcpStream::connect(("127.0.0.1", port)).is_err() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let request = |q: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(format!("GET /search?q={q} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
            .unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        response
    };

    assert!(request("zebraserve").contains("first.txt"));

    // Добавляем файл и переиндексируем — сервер должен подхватить новое поколение.
    std::fs::write(corpus.join("second.txt"), "zebraserve second").unwrap();
    std::fs::write(
        corpus.join("spoof.txt"),
        "before <b>fake</b> zebraserve after",
    )
    .unwrap();
    let out = Command::new(bin())
        .args(["--index-dir", &index_s, "index", &corpus_s])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .unwrap();
    assert!(out.status.success());

    let after = request("zebraserve");
    assert!(
        after.contains("second.txt"),
        "сервер не перечитал индекс: {after}"
    );
    assert!(
        after.contains("&lt;b&gt;fake&lt;/b&gt;"),
        "литеральный тег должен быть экранирован: {after}"
    );
    assert!(
        after.contains("<b>zebraserve</b>"),
        "подсветка термина должна остаться: {after}"
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
