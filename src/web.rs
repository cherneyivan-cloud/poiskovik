//! Локальный HTTP-API и веб-приложение результатов (P2-5).
//!
//! Используется и CLI (`poiskovik-cli serve`), и GUI (`poiskovik --serve`), чтобы
//! приложению не требовался отдельный `poiskovik.exe`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use crate::core::Category;
use crate::search::{Engine, Ranking, SearchHit, SearchOptions};
use crate::storage;
/// Локальный HTTP-API: `GET /search?q=...&format=xml`, как у оригинала (127.0.0.1:4664).
pub fn serve(
    port: u16,
    token: Option<&str>,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let initial = load_serve_index(dir);
    let Some(initial) = initial else {
        println!(
            "Индекс не найден ({}). Сначала: poiskovik-cli index <каталог>.",
            dir.display()
        );
        return Ok(());
    };
    let generation = storage::generation(dir).unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    println!(
        "HTTP-API: http://127.0.0.1:{port}/search?q=<запрос>&format=xml (документов: {})",
        initial.len()
    );
    if token.is_some() {
        println!("Токен включён: добавьте параметр s=<токен> к запросу.");
    }
    serve_forever(listener, token, dir, initial, generation);
    Ok(())
}

/// Запускает HTTP-сервер в фоновом потоке текущего процесса на первом свободном
/// порту из диапазона `start_port..start_port+port_range`. Возвращает порт.
///
/// Нужен GUI: веб-результаты обслуживаются внутри `poiskovik.exe`, без запуска
/// второй копии процесса `--serve`, которая жила бы после закрытия окна.
pub fn start_in_background(
    start_port: u16,
    port_range: u16,
    token: Option<String>,
    dir: &std::path::Path,
) -> Result<u16, String> {
    let Some(initial) = load_serve_index(dir) else {
        return Err(format!("индекс не найден ({})", dir.display()));
    };
    let generation = storage::generation(dir).unwrap_or(0);
    let mut chosen: Option<(TcpListener, u16)> = None;
    let mut last_err: Option<std::io::Error> = None;
    for port in start_port..start_port.saturating_add(port_range.max(1)) {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                chosen = Some((listener, port));
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let Some((listener, port)) = chosen else {
        return Err(match last_err {
            Some(e) => format!("не удалось занять порт: {e}"),
            None => "нет свободных портов".to_string(),
        });
    };
    let dir_owned = dir.to_path_buf();
    std::thread::spawn(move || {
        serve_forever(listener, token.as_deref(), &dir_owned, initial, generation);
    });
    Ok(port)
}

/// Цикл обслуживания HTTP-соединений (блокирующий).
fn serve_forever(
    listener: TcpListener,
    token: Option<&str>,
    dir: &std::path::Path,
    initial: Engine,
    generation: i64,
) {
    // Индекс перечитывается, когда меняется поколение `index.bin` (переиндексация).
    // Состояние — неизменяемые снимки в `ArcSwap`: поиск идёт без общей блокировки,
    // параллельные HTTP-запросы не ждут друг друга.
    let state = std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(ServeState {
        generation,
        index: std::sync::Arc::new(initial),
        advanced: storage::load_settings(dir).advanced_query,
        settings_mtime: storage::settings_mtime(dir),
        search_cache: Vec::new(),
    }));
    let dir_owned = dir.to_path_buf();
    // Ограничение одновременных соединений: локальный клиент не должен исчерпать
    // ресурсы десятками тысяч потоков (P2-4). Сверх лимита — 503 без потока.
    const MAX_CONNECTIONS: usize = 16;
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let busy = active.load(std::sync::atomic::Ordering::Relaxed) >= MAX_CONNECTIONS;
        if busy {
            let mut s = stream;
            let _ = s.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            continue;
        }
        active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let state = std::sync::Arc::clone(&state);
        let dir = dir_owned.clone();
        let token = token.map(|t| t.to_string());
        let active = std::sync::Arc::clone(&active);
        // Поток на соединение: зависший клиент не блокирует остальных.
        std::thread::spawn(move || {
            handle_connection(stream, &state, &dir, token.as_deref());
            active.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        });
    }
}

#[derive(Clone)]
struct ServeState {
    generation: i64,
    index: std::sync::Arc<Engine>,
    /// Кэш настроек: `advanced_query` перечитывается только при смене settings.json.
    advanced: bool,
    settings_mtime: Option<std::time::SystemTime>,
    /// Кэш последних запросов: (ключ запроса, результаты, total).
    search_cache: Vec<(String, Vec<SearchHit>, usize)>,
}

/// Загружает движок для сервера: Tantivy, снимок или пересборка из документов.
fn load_serve_index(dir: &std::path::Path) -> Option<Engine> {
    storage::load_engine(dir)
}

/// Проверяет, что запрос адресован локальному серверу (защита от DNS-rebinding).
pub fn host_is_local(request: &str) -> bool {
    for line in request.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("host") {
            return is_local_host(value.trim());
        }
    }
    false
}

/// `host` или `host:port` — и ничего лишнего. Разрешены ровно `127.0.0.1`,
/// `localhost` и `[::1]` (без учёта регистра). Префиксное сравнение недопустимо:
/// `127.0.0.1.evil.com` и `localhost.evil.com` — чужие хосты (DNS-rebinding).
fn is_local_host(raw: &str) -> bool {
    let host = raw.trim().to_ascii_lowercase();
    // IPv6-литерал: `[::1]` или `[::1]:4664`.
    if let Some(rest) = host.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            return false;
        };
        if !(after.is_empty() || after.starts_with(':')) {
            return false;
        }
        return format!("[{addr}]") == "[::1]";
    }
    // `host[:port]`: отрезаем ровно один числовой порт.
    let name = match host.rsplit_once(':') {
        Some((h, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            h
        }
        None => host.as_str(),
    };
    name == "127.0.0.1" || name == "localhost"
}

/// Значение параметра запроса (после `?`, с url-decoding).
fn query_param(target: &str, name: &str) -> Option<String> {
    let pos = target.find('?')?;
    for pair in target[pos + 1..].split('&') {
        let mut it = pair.splitn(2, '=');
        if it.next() == Some(name) {
            return Some(url_decode(it.next().unwrap_or("")));
        }
    }
    None
}

/// Экранирование для HTML (текст и значения атрибутов).
fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if xml_char_allowed(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// HTML-страница поиска (`/`): современный веб-интерфейс с шапкой, сайдбаром
/// фильтров, карточками результатов с фрагментами содержимого и пагинацией.
pub fn results_page(
    query: &str,
    hits: &[SearchHit],
    total: usize,
    documents: usize,
    token: Option<&str>,
) -> String {
    let t = token.unwrap_or("");
    let mut out = String::with_capacity(64 * 1024);
    out.push_str(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Поисковик — Поиск</title><style>
:root{--bg:#f5f7fb;--panel:#fff;--line:#e2e8f0;--text:#1e293b;--muted:#64748b;--accent:#2563eb;--accent-dark:#1d4ed8;--soft:#eff6ff;--mark:#fde68a}
*{box-sizing:border-box}html,body{margin:0;padding:0}
body{background:var(--bg);color:var(--text);font:14px/1.45 "Segoe UI",Inter,Roboto,Arial,sans-serif}
a{color:inherit;text-decoration:none}button,input,select{font:inherit;color:inherit}
svg{display:block;flex:0 0 auto}
.top{position:sticky;top:0;z-index:30;background:rgba(255,255,255,.94);backdrop-filter:blur(12px);border-bottom:1px solid var(--line)}
.top-in{max-width:1440px;margin:0 auto;padding:14px 24px 10px}
.searchrow{display:flex;align-items:center;gap:18px;flex-wrap:wrap}
.brand{display:flex;align-items:center;gap:11px;min-width:250px}
.logo{width:42px;height:42px;border-radius:12px;background:linear-gradient(145deg,#172554,#2563eb);display:grid;place-items:center;color:#fff;box-shadow:0 8px 18px rgba(37,99,235,.32)}
.brand-name{font-size:21px;font-weight:700;letter-spacing:-.3px;line-height:1.1}
.brand-badge{display:inline-block;margin-left:7px;padding:1px 7px;border-radius:999px;background:var(--soft);color:var(--accent-dark);font-size:10.5px;font-weight:600;vertical-align:2px}
.brand-sub{color:var(--muted);font-size:11.5px;margin-top:2px}
.searchbox{display:flex;align-items:center;gap:8px;flex:1 1 560px;min-width:320px;background:#fff;border:1px solid #d7dee9;border-radius:12px;padding:5px 6px 5px 12px;box-shadow:0 2px 8px rgba(15,23,42,.05)}
.searchbox:focus-within{border-color:#93c5fd;box-shadow:0 0 0 3px rgba(59,130,246,.14)}
.searchbox .glass{color:#94a3b8}
.q{flex:1;border:0;outline:0;background:transparent;padding:8px 2px;font-size:15px;min-width:80px}
.icon-btn{border:0;background:transparent;color:var(--muted);cursor:pointer;padding:6px;border-radius:8px}
.icon-btn:hover{background:#f1f5f9;color:var(--text)}
.btn{display:inline-flex;align-items:center;gap:7px;border:1px solid #cfd8e6;background:#fff;border-radius:9px;padding:8px 13px;cursor:pointer;white-space:nowrap;font-size:13px;transition:background .15s,border-color .15s}
.btn:hover{background:#f8fafc;border-color:#b7c4d8}
.btn.primary{background:var(--accent);border-color:var(--accent);color:#fff;box-shadow:0 4px 12px rgba(37,99,235,.25)}
.btn.primary:hover{background:var(--accent-dark)}
.meta-head{display:flex;align-items:center;gap:12px;margin-left:auto;color:var(--muted);font-size:12.5px}
.dot{width:8px;height:8px;border-radius:50%;background:#22c55e;box-shadow:0 0 0 3px rgba(34,197,94,.16)}
.subhead{display:flex;align-items:center;gap:14px;margin-top:12px;flex-wrap:wrap}
.tabs{display:flex;gap:6px;flex-wrap:wrap}
.tab{border:1px solid transparent;background:transparent;border-radius:8px;padding:6px 11px;color:var(--muted);cursor:pointer;font-size:13px}
.tab:hover{background:#f1f5f9;color:var(--text)}
.tab.active{background:var(--soft);border-color:#bfdbfe;color:var(--accent-dark);font-weight:600}
.subright{display:flex;align-items:center;gap:14px;margin-left:auto;color:var(--muted);font-size:12.5px}
select{border:1px solid #d7dee9;background:#fff;border-radius:8px;padding:6px 9px;color:var(--text);font-size:12.5px}
.layout{display:grid;grid-template-columns:250px minmax(0,1fr);gap:26px;max-width:1440px;margin:0 auto;padding:20px 24px 34px;align-items:start}
.sidebar{position:sticky;top:150px;background:#fff;border:1px solid var(--line);border-radius:12px;padding:16px;box-shadow:0 2px 10px rgba(15,23,42,.04)}
.side-title{font-size:12px;font-weight:700;text-transform:uppercase;letter-spacing:.5px;color:#475569;margin:0 0 9px}
.side-group{padding-bottom:14px;margin-bottom:14px;border-bottom:1px solid #eef2f7}
.side-group:last-child{border-bottom:0;margin-bottom:0;padding-bottom:0}
.check{display:flex;align-items:center;gap:9px;padding:5px 0;color:#334155;cursor:pointer;font-size:13px}
.check input{accent-color:var(--accent);width:15px;height:15px}
.type-ico{width:20px;height:20px;border-radius:5px;display:grid;place-items:center;font-size:9px;font-weight:700;color:#fff}
.t-mpp{background:#2563eb}.t-excel{background:#16a34a}.t-pdf{background:#dc2626}.t-word{background:#2b6cb0}.t-cad{background:#7c3aed}
.loc{display:flex;align-items:center;gap:8px;padding:5px 0;color:#334155;font-size:13px;cursor:pointer}
.results{min-width:0}
.hit{background:#fff;border:1px solid var(--line);border-radius:11px;padding:14px 16px;margin-bottom:11px;box-shadow:0 1px 4px rgba(15,23,42,.04);cursor:pointer;transition:border-color .15s,box-shadow .15s}
.hit:hover{border-color:#c7d5e8;box-shadow:0 4px 14px rgba(15,23,42,.07)}
.hit.selected{border-color:#60a5fa;background:#f8fbff;box-shadow:0 0 0 3px rgba(96,165,250,.16)}
.hit-row{display:flex;gap:13px;align-items:flex-start}
.badge{width:42px;height:42px;border-radius:9px;display:grid;place-items:center;color:#fff;font-size:10.5px;font-weight:700;letter-spacing:.3px;flex:0 0 auto}
.b-mpp{background:linear-gradient(145deg,#1d4ed8,#3b82f6)}.b-excel{background:linear-gradient(145deg,#15803d,#22c55e)}
.b-pdf{background:linear-gradient(145deg,#b91c1c,#ef4444)}.b-word{background:linear-gradient(145deg,#1e40af,#3b82f6)}
.b-cad{background:linear-gradient(145deg,#6d28d9,#8b5cf6)}.b-file{background:linear-gradient(145deg,#475569,#94a3b8)}
.hit-body{min-width:0;flex:1}
.hit-title{margin:0 0 2px;font-size:15.5px;font-weight:650;line-height:1.3;word-break:break-word}
.hit-title mark,.snip-text mark{background:var(--mark);color:#422006;border-radius:3px;padding:0 1px}
.path{color:var(--muted);font-size:12px;word-break:break-all}
.meta{color:#7c8aa0;font-size:11.5px;margin-top:2px}
.snip{margin:9px 0 4px;background:#f8fafc;border:1px solid #edf1f6;border-left:3px solid #bfdbfe;border-radius:8px;padding:8px 11px;display:flex;gap:9px;align-items:flex-start}
.snip .kind{font-size:11px;font-weight:600;color:var(--accent-dark);margin-bottom:2px}
.snip-text{font-size:12.5px;color:#475569;line-height:1.5;word-break:break-word}
.actions{display:flex;gap:7px;flex-wrap:wrap;margin-top:10px}
.actions .btn{padding:5px 10px;font-size:12px;border-radius:7px}
.hit.selected .actions .btn.primary{background:var(--accent);color:#fff}
.info{margin-top:9px;background:#f1f5f9;border-radius:8px;padding:8px 10px;font-size:11.5px;color:#475569}
.info[hidden]{display:none}
.empty{padding:34px 10px;color:var(--muted);text-align:center}
.footer{display:flex;align-items:center;gap:14px;margin-top:16px;padding-top:14px;border-top:1px solid var(--line);flex-wrap:wrap}
.pager{display:flex;align-items:center;gap:5px}
.page-btn{border:1px solid transparent;background:transparent;border-radius:7px;padding:6px 10px;cursor:pointer;color:#334155;font-size:12.5px}
.page-btn:hover{background:#eef2f7}
.page-btn.active{background:var(--accent);border-color:var(--accent);color:#fff;font-weight:600}
.page-btn:disabled{opacity:.45;cursor:default}
.shown{margin-left:auto;color:var(--muted);font-size:12px}
@media(max-width:900px){.layout{grid-template-columns:1fr}.sidebar{position:static}.meta-head{margin-left:0}}
</style></head><body>
<svg width="0" height="0" style="position:absolute" aria-hidden="true"><defs>
<symbol id="i-open" viewBox="0 0 24 24" fill="none"><path d="M14 4h6v6M20 4l-9 9" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"/></symbol>
<symbol id="i-folder" viewBox="0 0 24 24" fill="none"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" stroke="currentColor" stroke-width="1.7"/></symbol>
<symbol id="i-copy" viewBox="0 0 24 24" fill="none"><rect x="8" y="8" width="11" height="12" rx="2" stroke="currentColor" stroke-width="1.7"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h2" stroke="currentColor" stroke-width="1.7"/></symbol>
<symbol id="i-edit" viewBox="0 0 24 24" fill="none"><path d="M4 20h16M6 16l9-9 3 3-9 9H6v-3Z" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/></symbol>
<symbol id="i-info" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="9" stroke="currentColor" stroke-width="1.7"/><path d="M12 11v5" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"/><circle cx="12" cy="7.6" r="1.1" fill="currentColor"/></symbol>
</defs></svg>
"#,
    );

    out.push_str("<div class=\"top\"><div class=\"top-in\"><div class=\"searchrow\">");
    out.push_str(
        r#"<div class="brand"><div class="logo"><svg width="23" height="23" viewBox="0 0 24 24" fill="none"><circle cx="10.4" cy="10.4" r="6.4" stroke="white" stroke-width="2"/><path d="m15.2 15.2 4.4 4.4" stroke="white" stroke-width="2" stroke-linecap="round"/><path d="M7.6 8.6h5.6M7.6 11.4h3.8" stroke="white" stroke-width="1.4" stroke-linecap="round"/></svg></div><div><div class="brand-name">Поисковик<span class="brand-badge">Поиск</span></div><div class="brand-sub">Поиск по локальной сети и ПК</div></div></div>"#,
    );
    out.push_str(&format!(
        r#"<form class="searchbox" method="get" action="/"><span class="glass"><svg width="18" height="18" viewBox="0 0 24 24" fill="none"><circle cx="10.5" cy="10.5" r="6.5" stroke="currentColor" stroke-width="2"/><path d="m15.4 15.4 4.6 4.6" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg></span><input class="q" type="text" name="q" placeholder="Найти документ, фрагмент текста или значение…" value="{}" autofocus><button class="icon-btn" type="button" title="Очистить" onclick="clearQuery(this)"><svg width="16" height="16" viewBox="0 0 24 24" fill="none"><path d="m6 6 12 12M18 6 6 18" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg></button><button class="btn primary" type="submit"><svg width="16" height="16" viewBox="0 0 24 24" fill="none"><rect x="3" y="4" width="18" height="13" rx="2" stroke="white" stroke-width="1.8"/><path d="M8 21h8M12 17v4" stroke="white" stroke-width="1.8" stroke-linecap="round"/></svg>Искать на компьютере</button><button class="btn" type="submit" formaction="https://www.google.com/search" formtarget="_blank"><svg width="16" height="16" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="9" stroke="currentColor" stroke-width="1.7"/><path d="M3 12h18M12 3c2.6 2.4 4 5.7 4 9s-1.4 6.6-4 9c-2.6-2.4-4-5.7-4-9s1.4-6.6 4-9Z" stroke="currentColor" stroke-width="1.4"/></svg>Искать в интернете</button></form>"#,
        html_escape(query)
    ));
    out.push_str(&format!(
        r#"<div class="meta-head"><span class="dot"></span><span>{} документов в индексе</span><button class="btn" type="button" onclick="location.reload()"><svg width="15" height="15" viewBox="0 0 24 24" fill="none"><path d="M20 11a8 8 0 1 0-2.3 5.7M20 5v6h-6" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/></svg>Обновить индекс</button></div>"#,
        documents
    ));
    out.push_str("</div><div class=\"subhead\"><div class=\"tabs\" id=\"tabs\">");
    for (id, label) in [
        ("all", "Все"),
        ("mpp", "MS Project"),
        ("excel", "Таблицы Excel"),
        ("docs", "Документы"),
        ("cad", "Чертёжи DWG"),
    ] {
        let active = if id == "all" { " active" } else { "" };
        out.push_str(&format!(
            "<button class=\"tab{active}\" type=\"button\" data-tab=\"{id}\">{label} <span class=\"cnt\"></span></button>"
        ));
    }
    let google_q = url_encode(query.trim());
    out.push_str(&format!(
        "<a class=\"tab\" href=\"https://www.google.com/search?q={google_q}\" target=\"_blank\" rel=\"noopener\">В интернете</a>"
    ));
    out.push_str(
        r#"</div><div class="subright"><label>Сортировка: <select id="sort"><option value="relevance">По релевантности</option><option value="date">По дате</option><option value="name">По имени</option><option value="size">По размеру</option></select></label><span id="status">"#,
    );
    out.push_str(&format!(
        "Найдено {} файлов{}",
        total,
        if hits.is_empty() {
            String::new()
        } else {
            format!(" (показано {})", hits.len().min(10))
        }
    ));
    out.push_str("</span></div></div></div></div>");

    // Основная сетка: сайдбар фильтров и результаты.
    out.push_str("<div class=\"layout\"><aside class=\"sidebar\">");
    out.push_str("<div class=\"side-group\"><h3 class=\"side-title\">Тип файла</h3>");
    for (value, cls, tag, label) in [
        ("mpp", "t-mpp", "MPP", "MS Project (.mpp)"),
        ("excel", "t-excel", "XLS", "Excel (.xlsx, .xlsm)"),
        ("pdf", "t-pdf", "PDF", "PDF"),
        ("word", "t-word", "DOC", "Word (.docx)"),
        ("cad", "t-cad", "DWG", "CAD / Чертёжи (.dwg)"),
    ] {
        out.push_str(&format!(
            "<label class=\"check\"><input type=\"checkbox\" class=\"type\" value=\"{value}\"><span class=\"type-ico {cls}\">{tag}</span>{label}</label>"
        ));
    }
    out.push_str("</div><div class=\"side-group\"><h3 class=\"side-title\">Дата изменения</h3>");
    for (value, label) in [
        ("all", "За все время"),
        ("today", "Сегодня"),
        ("week", "На этой неделе"),
        ("month", "За месяц"),
    ] {
        let checked = if value == "all" { " checked" } else { "" };
        out.push_str(&format!(
            "<label class=\"check\"><input type=\"radio\" name=\"date\" value=\"{value}\"{checked}>{label}</label>"
        ));
    }
    out.push_str("</div><div class=\"side-group\"><h3 class=\"side-title\">Местоположение</h3>");
    for (value, label) in [
        ("design", "Проектирование"),
        ("current", "Текущие объекты"),
        ("mail", "Почта"),
    ] {
        out.push_str(&format!(
            "<label class=\"loc\"><input type=\"radio\" name=\"loc\" value=\"{value}\"><svg width=\"15\" height=\"15\" viewBox=\"0 0 24 24\" fill=\"none\"><path d=\"M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z\" stroke=\"#64748b\" stroke-width=\"1.7\"/></svg>{label}</label>"
        ));
    }
    out.push_str("</div></aside><main class=\"results\"><div id=\"hitlist\">");

    if query.trim().is_empty() {
        out.push_str(
            "<div class=\"empty\">Введите запрос — находится и содержимое, и имена файлов.</div>",
        );
    } else if query.chars().filter(|c| !c.is_whitespace()).count() < 3 {
        out.push_str(
            "<div class=\"empty\">Введите минимум 3 символа — поиск начнётся автоматически.</div>",
        );
    } else if hits.is_empty() {
        out.push_str(&format!(
            "<div class=\"empty\">Ничего не найдено по запросу «{}».</div>",
            html_escape(query)
        ));
    } else {
        for (order, hit) in hits.iter().enumerate() {
            let ext = hit
                .file_name
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            let (badge_cls, badge_text) = web_badge(&ext);
            let kind = web_snippet_kind(&hit.file_name, hit.category);
            let title = highlight_terms_html(&hit.title, query);
            let snippet = highlight_terms_html(&hit.snippet_plain, query);
            let path = html_escape(&hit.path);
            let path_lower = html_escape(&hit.path.to_lowercase());
            let selected = if order == 0 { " selected" } else { "" };
            let copies = if hit.copies > 1 {
                format!(" · Копий: {}", hit.copies)
            } else {
                String::new()
            };
            let versions = if hit.versions > 1 {
                format!(" · Версий: {}", hit.versions)
            } else {
                String::new()
            };
            out.push_str(&format!(
                r#"<article class="hit{selected}" data-ext="{ext}" data-mtime="{mtime}" data-size="{size}" data-order="{order}" data-path="{path_lower}" data-raw="{path}">
<div class="hit-row"><span class="badge {badge_cls}">{badge_text}</span><div class="hit-body">
<h2 class="hit-title">{title}</h2>
<div class="path">{path}</div>
<div class="meta">Размер: {human} · Изменён: {date}{copies}{versions}</div>
"#,
                mtime = hit.mtime_ms,
                size = hit.size,
                human = human_size_web(hit.size),
                date = format_date_ms(hit.mtime_ms),
            ));
            if !hit.snippet_plain.trim().is_empty() {
                out.push_str(&format!(
                    r#"<div class="snip"><span class="kind">{kind}</span><div class="snip-text">{snippet}</div></div>"#
                ));
            }
            // URL-ы команд собирает JS из одного data-raw строки: раньше каждая из
            // четырёх кнопок несла длинный percent-encoded путь (до ~3 КБ на строку).
            out.push_str(&format!(
                r##"<div class="actions">
<button class="btn primary" type="button" data-action="open" data-mode="open"><svg width="14" height="14"><use href="#i-open"/></svg>Открыть файл</button>
<button class="btn" type="button" data-action="open" data-mode="folder"><svg width="14" height="14"><use href="#i-folder"/></svg>Открыть папку</button>
<button class="btn" type="button" data-action="copy" data-path="{path}"><svg width="14" height="14"><use href="#i-copy"/></svg>Копировать путь</button>
<button class="btn" type="button" data-action="open" data-mode="openas"><svg width="14" height="14"><use href="#i-edit"/></svg>Открыть с помощью</button>
<button class="btn" type="button" data-action="open" data-mode="properties"><svg width="14" height="14"><use href="#i-info"/></svg>Свойства</button>
<button class="btn" type="button" data-action="info"><svg width="14" height="14"><use href="#i-info"/></svg>Инфо</button>
</div><div class="info" hidden>Категория: <code>{cat}</code> · id: {id} · балл: {score:.2} · копий: {copies_n} · версий: {versions_n} · писем в треде: {thread}</div>
</div></div></article>"##,
                cat = hit.category.as_xml_str(),
                id = hit.id,
                score = hit.score,
                copies_n = hit.copies,
                versions_n = hit.versions,
                thread = hit.thread,
            ));
        }
    }
    out.push_str(
        "<div class=\"empty\" id=\"nofilter\" hidden>Нет файлов, подходящих под фильтры.</div>",
    );
    out.push_str("</div><footer class=\"footer\"><div class=\"pager\" id=\"pager\"></div><span class=\"shown\" id=\"shown\"></span></footer></main></div>");
    let token_q = if t.is_empty() {
        String::new()
    } else {
        format!("&s={}", url_encode(t))
    };
    let token_q_js = serde_json::to_string(&token_q).unwrap_or_else(|_| "\"\"".to_string());
    out.push_str(
        r#"<script>
const TOKEN_Q=__TOKEN_Q__;
const TOTAL=__TOTAL__;
const $=s=>document.querySelector(s), $$=s=>[...document.querySelectorAll(s)];
const hits=$$('#hitlist .hit');
const state={tab:'all',types:new Set(),date:'all',loc:'all',sort:'relevance',page:1,per:10};
const EXT={mpp:['mpp'],excel:['xlsx','xlsm','xls','csv','ods','tsv'],docs:['pdf','doc','docx','rtf','odt','txt','md','markdown'],cad:['dwg','dxf']};
const SET={mpp:['mpp'],excel:['xlsx','xlsm','xls','csv','ods','tsv'],pdf:['pdf'],word:['doc','docx','rtf','odt'],cad:['dwg','dxf']};
function ext(h){return h.dataset.ext||''}
function inSet(h,set){return SET[set]?SET[set].includes(ext(h)):false}
function tabOk(h){if(state.tab==='all')return true;return (EXT[state.tab]||[]).includes(ext(h))}
function typeOk(h){if(!state.types.size)return true;return [...state.types].some(t=>inSet(h,t))}
function dateOk(h){if(state.date==='all')return true;const now=new Date();const d=new Date(Number(h.dataset.mtime)||0);const midnight=new Date(now.getFullYear(),now.getMonth(),now.getDate()).getTime();if(state.date==='today')return d.getTime()>=midnight;const days=state.date==='week'?7:30;return d.getTime()>=midnight-days*86400000}
function locOk(h){if(state.loc==='all')return true;const p=h.dataset.path||'';if(state.loc==='design')return p.includes('проектирование');if(state.loc==='current')return p.includes('текущие объекты');if(state.loc==='mail')return p.includes('почта')||p.includes('outlook')||p.includes('thunderbird');return true}
function sortHits(list){const m={relevance:(a,b)=>Number(a.dataset.order)-Number(b.dataset.order),date:(a,b)=>Number(b.dataset.mtime)-Number(a.dataset.mtime),name:(a,b)=>a.querySelector('.hit-title').textContent.localeCompare(b.querySelector('.hit-title').textContent,'ru'),size:(a,b)=>Number(b.dataset.size)-Number(a.dataset.size)};return list.sort(m[state.sort]||m.relevance)}
function apply(){
  const filtered=sortHits(hits.filter(h=>tabOk(h)&&typeOk(h)&&dateOk(h)&&locOk(h)));
  const pages=Math.max(1,Math.ceil(filtered.length/state.per));
  state.page=Math.min(Math.max(1,state.page),pages);
  const start=(state.page-1)*state.per;
  const page=filtered.slice(start,start+state.per);
  const visible=new Set(page);
  hits.forEach(h=>{h.hidden=!visible.has(h);h.classList.remove('selected')});
  page.forEach((h,i)=>h.classList.toggle('selected',i===0));
  const nofilter=$('#nofilter');if(nofilter)nofilter.hidden=!(hits.length>0&&filtered.length===0);
  const tabs=$$('#tabs .tab[data-tab]');
  const truncated=TOTAL>hits.length;
  for(const tab of tabs){const id=tab.dataset.tab;const n=id==='all'?TOTAL:hits.filter(h=>(EXT[id]||[]).includes(ext(h))).length;const cnt=tab.querySelector('.cnt');cnt.textContent=(id==='all'||!truncated)?`(${n})`:'';tab.classList.toggle('active',id===state.tab)}
  const localFiltered=state.tab!=='all'||state.types.size>0||state.date!=='all'||state.loc!=='all';
  $('#status').textContent=localFiltered?`Найдено ${TOTAL} файлов (по фильтрам: ${filtered.length}${filtered.length?`, показано ${page.length}`:''})`:`Найдено ${TOTAL} файлов${TOTAL?` (показано ${page.length})`:''}`;
  $('#shown').textContent=`Показано ${page.length} из ${TOTAL} результатов`;
  const pager=$('#pager');pager.innerHTML='';
  const add=(label,pageNo,disabled,active)=>{const b=document.createElement('button');b.className='page-btn'+(active?' active':'');b.textContent=label;b.disabled=!!disabled;if(!disabled&&!active)b.onclick=()=>{state.page=pageNo;apply();window.scrollTo({top:0,behavior:'smooth'})};pager.appendChild(b)};
  add('← Предыдущая',state.page-1,state.page<=1,false);
  const from=Math.max(1,state.page-2),to=Math.min(pages,from+4);
  for(let p=from;p<=to;p++)add(String(p),p,false,p===state.page);
  add('Следующая →',state.page+1,state.page>=pages,false);
}
function clearQuery(btn){const q=$('.q');q.value='';q.focus()}
$$('#tabs .tab[data-tab]').forEach(t=>t.onclick=()=>{state.tab=t.dataset.tab;state.page=1;apply()});
$$('.type').forEach(c=>c.onchange=()=>{state.types=new Set($$('.type:checked').map(x=>x.value));state.page=1;apply()});
$$('input[name=date]').forEach(r=>r.onchange=()=>{if(r.checked){state.date=r.value;state.page=1;apply()}});
$$('input[name=loc]').forEach(r=>r.onchange=()=>{if(r.checked){state.loc=r.value;state.page=1;apply()}});
$('#sort').onchange=e=>{state.sort=e.target.value;apply()};
hits.forEach(h=>h.addEventListener('click',e=>{if(e.target.closest('button'))return;hits.forEach(x=>x.classList.remove('selected'));h.classList.add('selected')}));
document.addEventListener('click',e=>{const b=e.target.closest('[data-action]');if(!b)return;e.stopPropagation();const a=b.dataset.action;
  if(a==='open'){const row=b.closest('.hit');const p=row?row.dataset.raw:'';const mode=b.dataset.mode||'open';const url='/api/open?mode='+encodeURIComponent(mode)+'&path='+encodeURIComponent(p)+TOKEN_Q;fetch(url,{method:'POST',headers:{'X-Requested-With':'poiskovik-open'}}).then(r=>r.text()).then(t=>{b.title=t}).catch(()=>{})}
  else if(a==='copy'){navigator.clipboard.writeText(b.dataset.path||'').then(()=>{const old=b.textContent;b.textContent='Скопировано ✓';setTimeout(()=>b.textContent=old,1400)}).catch(()=>{})}
  else if(a==='info'){const box=b.closest('.hit-body').querySelector('.info');box.hidden=!box.hidden}
});
if(hits.length)apply();
</script></body></html>"#,
    );
    // Токен доступа (если включён) и точное общее число найденных файлов
    // подставляются в JS-константы.
    out.replace("__TOKEN_Q__", &token_q_js)
        .replace("__TOTAL__", &total.to_string())
}

/// Иконка/класс бейджа по расширению.
fn web_badge(ext: &str) -> (&'static str, &'static str) {
    match ext {
        "mpp" => ("b-mpp", "MPP"),
        "xlsx" | "xlsm" | "xls" | "csv" | "ods" | "tsv" => ("b-excel", "XLSX"),
        "pdf" => ("b-pdf", "PDF"),
        "doc" | "docx" | "rtf" | "odt" => ("b-word", "DOCX"),
        "dwg" | "dxf" => ("b-cad", "DWG"),
        _ => ("b-file", "FILE"),
    }
}

/// Подпись контекста фрагмента для веб-карточки.
fn web_snippet_kind(name: &str, category: Category) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match category {
        Category::Email => "Письмо",
        Category::Task => "Задача",
        Category::Calendar => "Встреча",
        Category::Contact => "Контакт",
        Category::Web => "Страница",
        _ => match ext.as_str() {
            "mpp" => "Задача",
            "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" => "Лист",
            "dwg" | "dxf" => "Слой / аннотация",
            "pdf" | "doc" | "docx" | "odt" | "rtf" | "ppt" | "pptx" | "odp" => "Раздел",
            _ => "Строка",
        },
    }
}

/// HTML с подсветкой всех вхождений терминов запроса.
fn highlight_terms_html(text: &str, query: &str) -> String {
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        return html_escape(text);
    }
    let mut terms: Vec<String> = query
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| w.chars().count() >= 2)
        .collect();
    terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
    terms.dedup();
    if terms.is_empty() {
        return html_escape(text);
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for term in &terms {
        let mut pos = 0;
        while let Some(found) = lower[pos..].find(term) {
            let start = pos + found;
            let end = start + term.len();
            ranges.push((start, end));
            pos = end;
        }
    }
    if ranges.is_empty() {
        return html_escape(text);
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        match merged.last_mut() {
            Some((_, le)) if s <= *le => *le = (*le).max(e),
            _ => merged.push((s, e)),
        }
    }
    let mut out = String::with_capacity(text.len() + merged.len() * 17);
    let mut pos = 0;
    for (s, e) in merged {
        if s > pos {
            out.push_str(&html_escape(&text[pos..s]));
        }
        out.push_str("<mark>");
        out.push_str(&html_escape(&text[s..e]));
        out.push_str("</mark>");
        pos = e;
    }
    if pos < text.len() {
        out.push_str(&html_escape(&text[pos..]));
    }
    out
}

/// Человекочитаемый размер файла для веб-карточки.
fn human_size_web(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} Б")
    } else if b < KB * KB {
        format!("{:.1} КБ", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} МБ", b / (KB * KB))
    } else {
        format!("{:.1} ГБ", b / (KB * KB * KB))
    }
}

/// Дата epoch-мс → `дд.мм.гггг` (локальное время для отображения).
fn format_date_ms(ms: i64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let _ = secs.rem_euclid(86_400);
    format!("{d:02}.{m:02}.{y}")
}

/// Дни от 1970-01-01 → (год, месяц, день) по алгоритму Хауарда Хиннанта.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// URL-кодирование значения (для ссылок `/api/open?...`).
fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Проверяет путь для `/api/open`: абсолютный, без управляющих символов и кавычек,
/// без `..`, существует и после канонизации находится внутри одного из корней
/// индексации. Возвращает исходный (нормальный) абсолютный путь для открытия.
fn validate_open_path(
    dir: &std::path::Path,
    raw: &str,
) -> Result<std::path::PathBuf, (u16, &'static str)> {
    if raw.trim().is_empty() {
        return Err((400, "нужен параметр path"));
    }
    if raw.chars().any(|c| c == '"' || c.is_control()) {
        return Err((400, "недопустимые символы в пути"));
    }
    if raw.split(['\\', '/']).any(|part| part == "..") {
        return Err((400, "недопустимый путь"));
    }
    let target = std::path::PathBuf::from(raw);
    if !target.is_absolute() {
        return Err((400, "путь должен быть абсолютным"));
    }
    let roots = storage::indexing_roots(dir);
    if roots.is_empty() {
        return Err((403, "корни индексации не заданы"));
    }
    let canonical_target = std::fs::canonicalize(&target).map_err(|_| (400, "файл не найден"))?;
    if !std::fs::metadata(&canonical_target).is_ok() {
        return Err((400, "файл недоступен"));
    }
    let allowed = roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|canonical_root| canonical_target.starts_with(canonical_root))
            .unwrap_or(false)
    });
    if !allowed {
        return Err((403, "путь вне корней индексации"));
    }
    Ok(target)
}

/// Проверяет, что запрос `/api/open` пришёл от нашей страницы (POST + заголовок,
/// который сторонняя страница не может выставить без CORS-preflight).
fn is_open_request_allowed(request: &str) -> bool {
    let mut lines = request.lines();
    let method = lines
        .next()
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or("");
    if !method.eq_ignore_ascii_case("POST") {
        return false;
    }
    lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("x-requested-with")
                && value.trim().eq_ignore_ascii_case("poiskovik-open")
        })
    })
}

/// Открывает файл или его папку (локальная машина). Только для локального хоста.
fn open_path_request(path: &str, mode: &str) -> &'static str {
    if path.is_empty()
        || path.chars().any(|c| c == '"' || c.is_control())
        || path.split(['\\', '/']).any(|part| part == "..")
    {
        return "err";
    }
    let target = std::path::Path::new(path);
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let shell = |verb: &str| -> bool {
            let verb: Vec<u16> = format!("{verb}\0").encode_utf16().collect();
            let file: Vec<u16> = format!("{}\0", target.display()).encode_utf16().collect();
            // SAFETY: строки с завершающим NUL живут до конца вызова; остальное null.
            let result = unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    verb.as_ptr(),
                    file.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                )
            };
            (result as isize) > 32
        };
        match mode {
            "folder" => {
                use std::os::windows::process::CommandExt;
                // Ровно `/select,"путь"`: иначе Command цитирует весь аргумент
                // и Проводник открывает «Документы» вместо папки файла.
                let mut cmd = std::process::Command::new("explorer");
                cmd.raw_arg(format!("/select,\"{}\"", target.display()));
                if cmd.spawn().is_ok() { "ok" } else { "err" }
            }
            "openas" => {
                if shell("openas") || shell("open") {
                    "ok"
                } else {
                    "err"
                }
            }
            "properties" => {
                if shell("properties") {
                    "ok"
                } else {
                    "err"
                }
            }
            _ => {
                let mut cmd = std::process::Command::new("explorer");
                cmd.arg(target);
                if cmd.spawn().is_ok() { "ok" } else { "err" }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let arg = if mode == "folder" {
            target.parent().unwrap_or(target)
        } else {
            target
        };
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if std::process::Command::new(opener).arg(arg).spawn().is_ok() {
            "ok"
        } else {
            "err"
        }
    }
}

fn respond(mut stream: &std::net::TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Cache-Control: no-store\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Обрабатывает один HTTP-запрос: `GET /search?q=…&num=…`.
fn handle_connection(
    mut stream: std::net::TcpStream,
    state: &arc_swap::ArcSwap<ServeState>,
    dir: &std::path::Path,
    token: Option<&str>,
) {
    // Таймаут чтения/записи: полуоткрытое соединение не должно занимать поток вечно.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut buf = [0u8; 8192];
    let mut total = 0usize;
    // Дочитываем заголовки, пока не встретим конец заголовков или не заполним буфер.
    loop {
        if total >= buf.len() {
            break;
        }
        match stream.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let request = String::from_utf8_lossy(&buf[..total]);
    let line = request.lines().next().unwrap_or("");
    let target = line.split_whitespace().nth(1).unwrap_or("/");

    if !host_is_local(&request) {
        respond(
            &stream,
            "403 Forbidden",
            "Host должен быть 127.0.0.1/localhost",
        );
        return;
    }
    if let Some(expected) = token {
        let got = query_param(target, "s");
        if got.as_deref() != Some(expected) {
            respond(
                &stream,
                "403 Forbidden",
                "Неверный или отсутствующий токен (s=)",
            );
            return;
        }
    }

    // Признак «это наш сервер» для GUI (порт может быть занят Google Desktop).
    if target == "/health" {
        respond(&stream, "200 OK", "poiskovik-ok");
        return;
    }

    // Открыть файл/папку из веб-страницы результатов (только локальный хост + токен).
    if target.starts_with("/api/open") {
        if !is_open_request_allowed(&request) {
            respond(
                &stream,
                "403 Forbidden",
                "Открытие доступно только POST-запросом со страницы результатов",
            );
            return;
        }
        match query_param(target, "path") {
            Some(path) if !path.trim().is_empty() => {
                let mode = query_param(target, "mode").unwrap_or_else(|| "open".to_string());
                match validate_open_path(dir, &path) {
                    Ok(valid_path) => {
                        let status = open_path_request(&valid_path.to_string_lossy(), &mode);
                        respond(&stream, "200 OK", status);
                    }
                    Err((code, msg)) => {
                        let status = if code == 403 {
                            "403 Forbidden"
                        } else {
                            "400 Bad Request"
                        };
                        respond(&stream, status, msg);
                    }
                }
            }
            _ => respond(&stream, "400 Bad Request", "нужен параметр path"),
        }
        return;
    }

    // Снимок состояния: поиск ниже идёт по нему без общей блокировки.
    let mut snapshot = state.load_full();
    // Перечитываем индекс, если он был переиндексирован после старта сервера.
    let current = storage::generation(dir).unwrap_or(0);
    if current != snapshot.generation
        && let Some(fresh) = load_serve_index(dir)
    {
        let mut next = (*snapshot).clone();
        next.index = std::sync::Arc::new(fresh);
        next.generation = current;
        next.search_cache.clear();
        snapshot = std::sync::Arc::new(next);
        state.store(snapshot.clone());
    }
    // Настройки читаем только при изменении settings.json, а не на каждый запрос.
    let settings_mtime = storage::settings_mtime(dir);
    if snapshot.settings_mtime != settings_mtime {
        let mut next = (*snapshot).clone();
        next.advanced = storage::load_settings(dir).advanced_query;
        next.settings_mtime = settings_mtime;
        snapshot = std::sync::Arc::new(next);
        state.store(snapshot.clone());
    }

    let (query, num) = parse_query(target);
    let wants_html = target == "/"
        || target.starts_with("/?")
        || query_param(target, "format").as_deref() == Some("html");
    let documents = snapshot.index.len();
    // Как и в окне поиска: до 3 символов поиск не запускаем (страница покажет подсказку).
    let short_query = query.chars().filter(|c| !c.is_whitespace()).count() < 3;
    let (hits, total) = if short_query {
        (Vec::new(), 0)
    } else {
        // Для HTML-страницы отдаём до 100 результатов: фильтры, сортировка и
        // пагинация работают на клиенте, чтобы не перезагружать страницу.
        let limit = if wants_html { 100 } else { num };
        let advanced = snapshot.advanced;
        // Небольшой кэш последних запросов: обновление страницы и повторные
        // запросы не запускают поиск заново (сбрасывается при смене индекса).
        let cache_key = format!("{query}\u{1f}{limit}\u{1f}{advanced}");
        if let Some((hits, total)) = snapshot
            .search_cache
            .iter()
            .find(|(key, _, _)| *key == cache_key)
            .map(|(_, hits, total)| (hits.clone(), *total))
        {
            (hits, total)
        } else {
            // Паника в разборе/сниппете не должна обрывать HTTP-соединение.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                snapshot.index.search_with_total(
                    &query,
                    &SearchOptions {
                        ranking: Ranking::Relevance,
                        limit,
                        dedupe_copies: true,
                        group_versions: true,
                        group_threads: true,
                        advanced,
                    },
                )
            }))
            .unwrap_or_else(|_| (Vec::new(), 0));
            if !result.0.is_empty() || result.1 > 0 {
                let index_gen = snapshot.generation;
                let st_mtime = snapshot.settings_mtime;
                let result_ref = &result;
                let key_ref = &cache_key;
                state.rcu(|s| {
                    // Индекс/настройки уже сменились — не пишем устаревший кэш.
                    if s.generation != index_gen
                        || s.advanced != advanced
                        || s.settings_mtime != st_mtime
                        || s.search_cache.iter().any(|(k, _, _)| k == key_ref)
                    {
                        return (**s).clone();
                    }
                    let mut next = (**s).clone();
                    next.search_cache
                        .push((key_ref.clone(), result_ref.0.clone(), result_ref.1));
                    if next.search_cache.len() > 16 {
                        next.search_cache.remove(0);
                    }
                    next
                });
            }
            result
        }
    };

    if wants_html {
        let body = results_page(&query, &hits, total, documents, token);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\
             X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
             Cache-Control: no-store\r\n\
             Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; \
             script-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; \
             base-uri 'none'; frame-ancestors 'none'\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        return;
    }

    let body = results_xml(&hits, total);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/xml; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Cache-Control: no-store\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub fn url_decode(s: &str) -> String {
    let s = s.replace('+', " ");
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Достаёт `q` и `num` из target-части HTTP-запроса.
pub fn parse_query(target: &str) -> (String, usize) {
    let mut query = String::new();
    let mut num = 10usize;
    let mut category: Option<String> = None;
    if let Some(pos) = target.find('?') {
        for pair in target[pos + 1..].split('&') {
            let mut it = pair.splitn(2, '=');
            let key = it.next().unwrap_or("");
            let value = it.next().unwrap_or("");
            match key {
                "q" => query = url_decode(value),
                "num" => num = url_decode(value).parse().unwrap_or(10),
                // Ограничение по категории, как в Query API оригинала.
                "category" => category = Some(url_decode(value)),
                _ => {}
            }
        }
    }
    if let Some(category) = category {
        let category = category.trim();
        if !category.is_empty() {
            if !query.is_empty() {
                query.push(' ');
            }
            query.push_str("category:");
            query.push_str(category);
        }
    }
    (query, num.clamp(1, 100))
}

/// Сниппет для XML: экранированный текст, `<b>` ставится только вокруг подсветки.
/// Литеральные `<b>` из документа остаются экранированными (`&lt;b&gt;`).
fn snippet_xml(hit: &SearchHit) -> String {
    let text = &hit.snippet_plain;
    match hit.snippet_highlight {
        Some((a, b))
            if a <= b
                && b <= text.len()
                && text.is_char_boundary(a)
                && text.is_char_boundary(b) =>
        {
            format!(
                "{}<b>{}</b>{}",
                xml_escape(&text[..a]),
                xml_escape(&text[a..b]),
                xml_escape(&text[b..])
            )
        }
        _ => xml_escape(text),
    }
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            // Управляющие символы, недопустимые в XML 1.0, выбрасываем.
            c if xml_char_allowed(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// Допустимый символ XML 1.0 (Char production).
fn xml_char_allowed(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{a}' | '\u{d}')
        || ('\u{20}'..='\u{d7ff}').contains(&c)
        || ('\u{e000}'..='\u{fffd}').contains(&c)
        || c >= '\u{10000}'
}

/// XML-ответ в формате, близком к оригинальному HTTP/XML-API.
fn results_xml(hits: &[SearchHit], total: usize) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n");
    // GDS: count — всего совпадений, а не только показанных.
    out.push_str(&format!("<results count=\"{total}\">\n"));
    for h in hits {
        out.push_str("<result>\n");
        out.push_str(&format!(
            "<category>{}</category>\n",
            h.category.as_xml_str()
        ));
        out.push_str(&format!("<doc_id>{}</doc_id>\n", h.id));
        out.push_str(&format!("<title>{}</title>\n", xml_escape(&h.title)));
        out.push_str(&format!("<url>{}</url>\n", xml_escape(&h.path)));
        out.push_str(&format!("<snippet>{}</snippet>\n", snippet_xml(h)));
        out.push_str(&format!("<time>{}</time>\n", filetime_from_ms(h.mtime_ms)));
        out.push_str(&format!("<icon>{}</icon>\n", icon_for(h.category)));
        out.push_str("</result>\n");
    }
    out.push_str("</results>\n");
    out
}

/// FILETIME: 100-нс интервалы с 1601-01-01 (как в GDS); `mtime_ms` — epoch ms.
pub fn filetime_from_ms(mtime_ms: i64) -> u64 {
    const EPOCH_DIFF_MS: i64 = 11_644_473_600_000;
    if mtime_ms <= 0 {
        return 0;
    }
    ((mtime_ms + EPOCH_DIFF_MS) as u64).saturating_mul(10_000)
}

/// Иконка категории (пути как у GDS: `/file.gif`, `/email.gif`, …).
pub fn icon_for(category: crate::core::Category) -> &'static str {
    use crate::core::Category;
    match category {
        Category::File
        | Category::Text
        | Category::Office
        | Category::Media
        | Category::Shortcut => "/file.gif",
        Category::Email => "/email.gif",
        Category::Web => "/web.gif",
        Category::Im | Category::Chat => "/chat.gif",
        Category::Contact => "/contact.gif",
        Category::Calendar => "/calendar.gif",
        Category::Task => "/task.gif",
        Category::Note => "/note.gif",
        Category::Journal => "/journal.gif",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit() -> SearchHit {
        SearchHit {
            id: 1,
            path: "C:\\work\\note.txt".into(),
            file_name: "note.txt".into(),
            title: "note.txt".into(),
            category: Category::Text,
            mtime_ms: 1_700_000_000_000,
            size: 12,
            score: 1.0,
            snippet: "hello world".into(),
            copies: 1,
            duplicate_paths: Vec::new(),
            versions: 1,
            version_paths: Vec::new(),
            thread: 1,
            thread_paths: Vec::new(),
            snippet_plain: "hello world".into(),
            snippet_highlight: None,
        }
    }

    #[test]
    fn results_page_uses_svg_sprite_and_stays_small() {
        let hits: Vec<SearchHit> = (0..100).map(|_| hit()).collect();
        let page = results_page("hello", &hits, 100, 100, None);
        assert!(
            page.contains("<symbol id=\"i-open\""),
            "спрайт иконок на странице"
        );
        assert!(
            page.contains("<use href=\"#i-open\"/>"),
            "кнопки используют спрайт"
        );
        // Раньше 100 карточек давали ~350 КБ из-за повторяемых SVG в каждой.
        assert!(
            page.len() < 250_000,
            "страница на 100 результатов слишком большая: {} байт",
            page.len()
        );
    }
}
