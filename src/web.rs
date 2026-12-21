//! Локальный HTTP-API и веб-приложение результатов (P2-5).
//!
//! Используется и CLI (`poiskovik-cli serve`), и GUI (`poiskovik --serve`), чтобы
//! приложению не требовался отдельный `poiskovik.exe`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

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

/// Данные HTML-страницы расширенного поиска в браузере.
pub struct PageData<'a> {
    pub query: &'a str,
    pub hits: &'a [SearchHit],
    pub total: usize,
    pub documents: usize,
    pub token: Option<&'a str>,
    /// Серверный фильтр по папке (имя/часть пути каталога, без имени файла).
    pub dir_filter: &'a str,
    /// Ошибка выполнения поиска (паника движка и т. п.) — показывается явно,
    /// чтобы не маскировать сбой под «ничего не найдено».
    pub search_error: Option<&'a str>,
}

/// Совместимая обёртка страницы результатов (без серверного фильтра папки).
pub fn results_page(
    query: &str,
    hits: &[SearchHit],
    total: usize,
    documents: usize,
    token: Option<&str>,
) -> String {
    render_results_page(&PageData {
        query,
        hits,
        total,
        documents,
        token,
        dir_filter: "",
        search_error: None,
    })
}

fn plural_files_web(n: usize) -> &'static str {
    let m = n % 100;
    if (11..=14).contains(&m) {
        return "файлов";
    }
    match m % 10 {
        1 => "файл",
        2..=4 => "файла",
        _ => "файлов",
    }
}

fn format_count_web(n: usize) -> String {
    let raw = n.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i).is_multiple_of(3) {
            out.push('\u{2009}');
        }
        out.push(ch);
    }
    out
}

/// HTML-страница «Расширенный поиск» в едином стиле приложения: шапка с
/// брендом и статусом, строка запроса, вкладки-фильтры как в главном окне,
/// сайдбар (тип, дата, папка), карточки результатов с подсветкой и действиями,
/// сортировка, пагинация, состояния загрузки/пустоты/ошибки.
pub fn render_results_page(data: &PageData<'_>) -> String {
    let query = data.query;
    let hits = data.hits;
    let total = data.total;
    let documents = data.documents;
    let token = data.token.unwrap_or("");
    let dir_filter = data.dir_filter.trim();
    let trimmed = query.trim();
    let has_query = !trimmed.is_empty();
    let query_ready = trimmed.chars().filter(|c| !c.is_whitespace()).count() >= 3;
    let has_error = data.search_error.is_some();

    let status_text = if let Some(err) = data.search_error {
        format!("Ошибка поиска: {err}")
    } else if !has_query {
        "Введите запрос для поиска".to_string()
    } else if !query_ready {
        "Введите минимум 3 символа".to_string()
    } else {
        format!(
            "Найдено: {} {}",
            format_count_web(total),
            plural_files_web(total)
        )
    };

    let mut out = String::with_capacity(64 * 1024);
    out.push_str(
        r##"<!doctype html><html lang="ru"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Поисковик — Расширенный поиск</title><style>
:root{--bg:#f8f9fb;--panel:#fff;--titlebar:#f2f5f9;--line:#e2e8ef;--titlebar-line:#e4e9ef;--text:#202936;--muted:#6b7787;--accent:#176bc1;--accent-text:#075eae;--chip:#e3effc;--selected:#f1f7fe;--hover:#e8eef5;--search-border:#b9c9dc;--highlight:#fef08a;--green:#358d5b;--pdf:#b4534b;--xls:#4f8a6b;--doc:#4a6fa5;--dwg:#7a4fc4;--red:#b4534b}
*{box-sizing:border-box}html,body{margin:0;padding:0}body{background:var(--bg);color:var(--text);font:14px/1.45 "Segoe UI",Inter,Roboto,Arial,sans-serif}
a{color:inherit;text-decoration:none}button,input,select{font:inherit;color:inherit}svg{display:block;flex:0 0 auto}
.appbar{position:sticky;top:0;z-index:30;background:var(--titlebar);border-bottom:1px solid var(--titlebar-line)}
.appbar-in{display:flex;align-items:center;gap:10px;min-height:48px;padding:0 22px}
.brand{display:flex;align-items:center;gap:9px;font-size:14.5px;font-weight:600}
.logo{width:24px;height:24px;display:block}
.online{display:inline-flex;align-items:center;gap:6px;color:#52715d;font-size:12px;margin-left:2px}
.dot{width:7px;height:7px;border-radius:50%;background:var(--green)}
.appbar-meta{margin-left:auto;color:var(--muted);font-size:12px;display:flex;align-items:center;gap:8px;flex-wrap:wrap;justify-content:flex-end}
.page{max-width:1440px;margin:0 auto;padding:22px 30px 30px}
.page-head{display:flex;align-items:flex-start;justify-content:space-between;gap:12px;margin-bottom:16px}
h1{margin:0;font-size:23px;line-height:1.2;font-weight:700;letter-spacing:-.2px}
.page-sub{margin:3px 0 0;color:var(--muted);font-size:13px}
.searchbox{display:flex;align-items:center;flex-wrap:wrap;gap:8px;background:#fff;border:1px solid var(--search-border);border-radius:7px;min-height:56px;padding:6px 8px 6px 14px;box-shadow:0 3px 12px rgba(0,0,0,.045);position:relative}
.searchbox::after{content:"";position:absolute;left:2px;right:2px;bottom:-1px;height:2px;background:var(--accent);border-radius:2px}
.searchbox:focus-within{border-color:var(--accent);box-shadow:0 0 0 3px rgba(23,107,193,.12)}
.search-icon{color:var(--accent);display:flex}
.q{flex:1 1 220px;min-width:120px;border:0;outline:0;background:transparent;padding:8px 2px;font-size:16px}
.q::placeholder{color:#8a98a8}
.clear-btn{border:0;background:transparent;color:var(--muted);cursor:pointer;padding:6px;border-radius:6px}
.clear-btn:hover{background:var(--hover);color:var(--text)}
.search-actions{display:flex;align-items:center;gap:6px;flex-wrap:wrap}
.btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;border:1px solid var(--line);background:#fff;border-radius:6px;padding:8px 13px;min-height:34px;cursor:pointer;white-space:nowrap;font-size:12.5px;transition:background .12s,border-color .12s;color:var(--text)}
.btn:hover{background:var(--hover);border-color:var(--search-border)}
.btn.primary{background:var(--accent);border-color:var(--accent);color:#fff}
.btn.primary:hover{background:#115ca8}
.btn.small{padding:5px 10px;min-height:28px;font-size:12px}
.btn[disabled]{opacity:.55;cursor:default}
.link-btn{border:0;background:transparent;color:var(--accent-text);cursor:pointer;padding:2px 0;font-size:12px}
.link-btn:hover{text-decoration:underline}
.tabs{display:flex;align-items:center;flex-wrap:wrap;gap:4px;margin:12px 0 4px}
.tab{border:1px solid transparent;background:transparent;border-radius:6px;padding:6px 11px;color:#475569;cursor:pointer;font-size:13px}
.tab:hover{background:var(--hover);color:var(--text)}
.tab.active{background:var(--chip);color:var(--accent-text);font-weight:600}
.tab .cnt{color:var(--muted);font-size:11.5px;font-weight:400;margin-left:3px}
.tab.internet{color:var(--muted)}
.layout{display:grid;grid-template-columns:246px minmax(0,1fr);gap:20px;align-items:start;margin-top:10px}
.sidebar{background:#fff;border:1px solid var(--line);border-radius:10px;padding:16px 16px 8px;position:sticky;top:62px}
.side-head{display:flex;align-items:center;justify-content:space-between;margin-bottom:8px}
.side-head h2{margin:0;font-size:14px;font-weight:700}
.side-group{padding:10px 0 12px;border-top:1px solid #eef2f7}
.side-group h3{margin:0 0 6px;font-size:12.5px;font-weight:700;color:#334155}
.check{display:flex;align-items:center;gap:8px;padding:4px 0;color:#334155;cursor:pointer;font-size:13px}
.check input{accent-color:var(--accent);width:15px;height:15px;margin:0}
.type-ico{width:22px;height:20px;border-radius:4px;display:inline-grid;place-items:center;font-size:8.5px;font-weight:700;color:#fff;flex:0 0 auto}
.t-pdf{background:var(--pdf)}.t-xls{background:var(--xls)}.t-doc{background:var(--doc)}.t-dwg{background:var(--dwg)}
.date-range{margin:6px 0 2px;display:flex;flex-direction:column;gap:6px}
.date-range label{display:flex;align-items:center;gap:6px;font-size:12px;color:#475569}
.date-range input{flex:1;min-width:0;border:1px solid var(--line);border-radius:6px;padding:4px 6px;font-size:12px;background:#fff}
.folder-form{display:flex;flex-direction:column;gap:6px}
.folder-form input[type=text]{border:1px solid var(--search-border);border-radius:6px;padding:6px 8px;font-size:12.5px;min-width:0}
.folder-form input[type=text]:focus{outline:0;border-color:var(--accent);box-shadow:0 0 0 2px rgba(23,107,193,.12)}
.side-hint{margin:6px 0 0;color:var(--muted);font-size:11px;line-height:1.4}
.side-note{margin:4px 0 10px;padding:10px;background:#f4f8fd;border:1px solid #e1edf9;border-radius:8px;font-size:11.5px;color:#475569;line-height:1.45}
.side-note strong{display:block;color:var(--text);margin-bottom:2px;font-size:11.5px}
.results{min-width:0}
.results-head{display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;margin:4px 0 10px;min-height:26px}
.results-head h2{margin:0;font-size:13.5px;font-weight:700}
.results-right{display:flex;align-items:center;gap:8px;flex-wrap:wrap;color:var(--muted);font-size:12px}
.results-right select{border:1px solid transparent;background:transparent;border-radius:6px;padding:3px 4px;font-size:12px;color:var(--muted);cursor:pointer}
.results-right select:hover,.results-right select:focus{background:var(--hover);border-color:var(--line);color:var(--text);outline:0}
.hit{background:#fff;border:1px solid var(--line);border-radius:10px;padding:13px 16px 12px 18px;margin-bottom:10px;cursor:pointer;position:relative;outline:none;transition:border-color .12s,background .12s}
.hit:hover{border-color:var(--search-border)}
.hit.selected{border-color:#a9ccf0;background:var(--selected);box-shadow:inset 3px 0 0 var(--accent)}
.hit:focus-visible{box-shadow:inset 3px 0 0 var(--accent),0 0 0 2px rgba(23,107,193,.25)}
.hit-row{display:flex;gap:12px;align-items:flex-start}
.badge{width:38px;height:38px;border-radius:8px;display:grid;place-items:center;color:#fff;font-size:9.5px;font-weight:700;flex:0 0 auto}
.b-pdf{background:var(--pdf)}.b-xls{background:var(--xls)}.b-doc{background:var(--doc)}.b-dwg{background:var(--dwg)}.b-file{background:#64748b}
.hit-body{min-width:0;flex:1}
.hit-title{margin:0 0 2px;font-size:14.5px;font-weight:600;line-height:1.3;word-break:break-word}
.hit-title mark,.snip-text mark{background:var(--highlight);color:var(--text);border-radius:2px;padding:0 1px}
.path{color:var(--muted);font-size:12px;word-break:break-all}
.meta{color:var(--muted);font-size:11.5px;margin-top:3px}
.snip{margin:8px 0 2px;background:#f8f9fb;border:1px solid #edf1f6;border-left:3px solid #cfe0f3;border-radius:7px;padding:7px 10px;display:flex;gap:8px;align-items:flex-start}
.snip .kind{font-size:11px;font-weight:600;color:var(--accent-text);margin:1px 0 0;white-space:nowrap}
.snip-text{font-size:12.5px;color:#475569;line-height:1.45;word-break:break-word}
.actions{display:none;gap:6px;flex-wrap:wrap;margin-top:10px}
.hit.selected .actions,.hit:hover .actions,.hit:focus-within .actions{display:flex}
.actions .btn{padding:5px 10px;min-height:28px;font-size:12px}
.info{margin-top:8px;background:#f4f6f9;border-radius:7px;padding:7px 10px;font-size:11.5px;color:#475569}
.info[hidden]{display:none}
.state{padding:44px 16px;text-align:center;color:var(--muted);background:#fff;border:1px solid var(--line);border-radius:10px}
.state-icon{width:54px;height:54px;margin:0 auto 12px;border-radius:14px;background:#eef5fd;display:grid;place-items:center;color:#5289bd;font-size:24px;font-weight:700}
.state h3{margin:0 0 5px;color:var(--text);font-size:16px}
.state p{margin:0;font-size:12.5px;line-height:1.5;white-space:pre-line}
.state.error .state-icon{background:#fdecec;color:var(--red)}
.state.error h3{color:var(--red)}
.footer{display:flex;align-items:center;gap:12px;flex-wrap:wrap;margin-top:12px}
.pager{display:flex;align-items:center;gap:4px;flex-wrap:wrap}
.page-btn{border:1px solid transparent;background:transparent;border-radius:6px;padding:5px 9px;cursor:pointer;color:#334155;font-size:12px}
.page-btn:hover{background:var(--hover)}
.page-btn.active{background:var(--chip);color:var(--accent-text);font-weight:600}
.page-btn:disabled{opacity:.45;cursor:default}
.shown{margin-left:auto;color:var(--muted);font-size:11.5px}
.toast{position:fixed;left:50%;bottom:22px;transform:translateX(-50%);z-index:80;background:#fff;border:1px solid var(--line);border-radius:8px;padding:9px 14px;box-shadow:0 8px 24px rgba(15,23,42,.16);font-size:12.5px;max-width:min(560px,90vw);color:var(--text)}
.toast.error{color:var(--red);border-color:#eccaca}
.toast[hidden]{display:none}
.loading-overlay{position:fixed;inset:0;z-index:70;background:rgba(248,249,251,.72);display:grid;place-items:center}
.loading-overlay[hidden]{display:none}
.loading-box{background:#fff;border:1px solid var(--line);border-radius:10px;padding:18px 22px;display:flex;align-items:center;gap:10px;box-shadow:0 8px 24px rgba(15,23,42,.12);font-size:13px}
.spinner{width:20px;height:20px;border-radius:50%;border:2.5px solid #dbe7f5;border-top-color:var(--accent);animation:spin .8s linear infinite}
@keyframes spin{to{transform:rotate(360deg)}}
@media(max-width:980px){.layout{grid-template-columns:1fr}.sidebar{position:static}.page{padding:18px 18px 26px}.appbar-in{padding:0 16px}}
@media(max-width:620px){.page{padding:14px 12px 22px}.appbar-in{min-height:44px;padding:6px 12px;flex-wrap:wrap}.appbar-meta{margin-left:0;justify-content:flex-start}.searchbox{padding:8px 10px}.search-actions{width:100%}.search-actions .btn{flex:1 1 auto}.results-head{align-items:flex-start}.shown{margin-left:0}.hit{padding:12px}.hit-row{gap:10px}.actions .btn{font-size:11.5px;padding:5px 8px}.tabs{gap:2px}.tab{padding:6px 8px;font-size:12.5px}.sidebar{padding:14px 14px 6px}}
</style></head><body>
<svg width="0" height="0" style="position:absolute" aria-hidden="true"><defs>
<symbol id="i-open" viewBox="0 0 24 24" fill="none"><path d="M14 4h6v6M20 4l-9 9" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"/></symbol>
<symbol id="i-folder" viewBox="0 0 24 24" fill="none"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" stroke="currentColor" stroke-width="1.7"/></symbol>
<symbol id="i-copy" viewBox="0 0 24 24" fill="none"><rect x="8" y="8" width="11" height="12" rx="2" stroke="currentColor" stroke-width="1.7"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h2" stroke="currentColor" stroke-width="1.7"/></symbol>
<symbol id="i-edit" viewBox="0 0 24 24" fill="none"><path d="M4 20h16M6 16l9-9 3 3-9 9H6v-3Z" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/></symbol>
<symbol id="i-info" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="9" stroke="currentColor" stroke-width="1.7"/><path d="M12 11v5" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"/><circle cx="12" cy="7.6" r="1.1" fill="currentColor"/></symbol>
<symbol id="i-search" viewBox="0 0 24 24" fill="none"><circle cx="10.5" cy="10.5" r="6.5" stroke="currentColor" stroke-width="2"/><path d="m15.4 15.4 4.6 4.6" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></symbol>
</defs></svg>
"##,
    );

    let token_q = if token.is_empty() {
        String::new()
    } else {
        format!("&s={}", url_encode(token))
    };
    let token_hidden = if token.is_empty() {
        String::new()
    } else {
        format!(
            r##"<input type="hidden" name="s" value="{}">"##,
            html_escape(token)
        )
    };
    let dir_hidden = if dir_filter.is_empty() {
        String::new()
    } else {
        format!(
            r##"<input type="hidden" name="dir" value="{}">"##,
            html_escape(dir_filter)
        )
    };
    let google_q = url_encode(trimmed);
    let google_url = format!("https://www.google.com/search?q={google_q}");

    out.push_str(r##"<header class="appbar"><div class="appbar-in">"##);
    out.push_str(
        r##"<div class="brand"><svg class="logo" viewBox="0 0 24 24" aria-hidden="true"><rect width="24" height="24" rx="5.5" fill="#1768C4"/><path d="M6.8 7.2h5l2.3 2.3v6.5H6.8z" fill="#F8FBFF"/><path d="M11.8 7.2v2.3h2.3" fill="#CEE4FC"/><path d="M8.2 11h2.8M8.2 13h2" stroke="#A4C9EC" stroke-width="1" stroke-linecap="round"/><circle cx="14.4" cy="14.2" r="2.4" fill="#1768C4" stroke="#fff" stroke-width="1.2"/><path d="m16.2 16 1.9 1.9" stroke="#fff" stroke-width="1.3" stroke-linecap="round"/></svg><span>Поисковик</span></div><span class="online"><span class="dot"></span>В сети</span>"##,
    );
    out.push_str(&format!(
        r##"<div class="appbar-meta"><span>{} документов в индексе</span><button class="link-btn" type="button" onclick="location.reload()">Обновить</button></div></div></header>"##,
        format_count_web(documents)
    ));

    out.push_str(r##"<main class="page"><div class="page-head"><div><h1>Расширенный поиск</h1><p class="page-sub">Поиск по компьютеру, локальной сети и интернету</p></div></div>"##);

    // Строка запроса и способы поиска.
    out.push_str(&format!(
        r##"<form class="searchbox" id="searchForm" method="get" action="/"><span class="search-icon"><svg width="22" height="22"><use href="#i-search"/></svg></span><input class="q" type="text" name="q" placeholder="Найти файл или фразу в документе" value="{}" autocomplete="off"><button class="clear-btn" type="button" aria-label="Очистить запрос" title="Очистить запрос" onclick="clearQuery()"><svg width="16" height="16" viewBox="0 0 24 24" fill="none"><path d="m6 6 12 12M18 6 6 18" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg></button>{}<span class="search-actions"><button class="btn primary" type="submit">Искать на компьютере</button><button class="btn" type="button" onclick="openInternet()">Искать в интернете</button></span></form>"##,
        html_escape(query),
        dir_hidden,
    ));
    // Токен (если включён) передаём и в поисковой форме.
    if !token_hidden.is_empty() {
        // Вставляем скрытое поле внутрь формы сразу после открывающего тега.
        if let Some(pos) = out.rfind(r##"<form class="searchbox""##)
            && let Some(gt) = out[pos..].find('>')
        {
            let insert_at = pos + gt + 1;
            out.insert_str(insert_at, &token_hidden);
        }
    }

    out.push_str(r##"<div class="tabs" id="tabs">"##);
    for (id, label) in [
        ("all", "Все"),
        ("pdf", "PDF"),
        ("sheets", "Таблицы"),
        ("docs", "Документы"),
        ("dwg", "DWG"),
    ] {
        let active = if id == "all" { " active" } else { "" };
        out.push_str(&format!(
            r##"<button class="tab{active}" type="button" data-tab="{id}">{label} <span class="cnt"></span></button>"##
        ));
    }
    out.push_str(&format!(
        r##"<a class="tab internet" href="{google_url}" target="_blank" rel="noopener">В интернете</a></div>"##
    ));

    // Сетка: сайдбар фильтров + результаты.
    out.push_str(r##"<div class="layout"><aside class="sidebar"><div class="side-head"><h2>Фильтры</h2><button class="link-btn" type="button" id="resetFilters">Сбросить</button></div>"##);

    out.push_str(r##"<div class="side-group"><h3>Тип файла</h3>"##);
    for (value, cls, tag, label) in [
        ("pdf", "t-pdf", "PDF", "PDF"),
        ("sheets", "t-xls", "XLS", "Таблицы"),
        ("docs", "t-doc", "DOC", "Документы"),
        ("dwg", "t-dwg", "DWG", "DWG"),
    ] {
        out.push_str(&format!(
            r##"<label class="check"><input type="checkbox" class="type" value="{value}"><span class="type-ico {cls}">{tag}</span>{label}</label>"##
        ));
    }
    out.push_str(r##"</div><div class="side-group"><h3>Дата изменения</h3>"##);
    for (value, label) in [
        ("all", "За всё время"),
        ("today", "Сегодня"),
        ("week", "На этой неделе"),
        ("month", "За месяц"),
        ("range", "Указать период"),
    ] {
        let checked = if value == "all" { " checked" } else { "" };
        out.push_str(&format!(
            r##"<label class="check"><input type="radio" name="date" value="{value}"{checked}>{label}</label>"##
        ));
    }
    out.push_str(
        r##"<div class="date-range" id="dateRange" hidden><label>С <input type="date" id="dateFrom" aria-label="Дата с"></label><label>по <input type="date" id="dateTo" aria-label="Дата по"></label></div></div>"##,
    );

    out.push_str(&format!(
        r##"<div class="side-group"><h3>Папка</h3><form class="folder-form" id="folderForm" method="get" action="/"><input type="hidden" name="q" value="{}">{token_hidden}<input type="text" name="dir" value="{}" placeholder="Имя или часть пути" autocomplete="off"><button class="btn small" type="submit">Применить</button></form><p class="side-hint">Фильтр по имени папки в пути; имя файла не учитывается, регистр не важен.</p></div>"##,
        html_escape(query),
        html_escape(dir_filter)
    ));
    out.push_str(
        r##"<div class="side-note"><strong>Ограничения браузера</strong>Открытие файлов, папки, свойств и «с помощью» выполняет локальное приложение «Поисковик». Скопировать сам файл в системный буфер обмена из браузера нельзя — для этого используйте команду «Копировать файл» в окне приложения. Копирование пути работает, если браузер разрешает доступ к буферу обмена.</div>"##,
    );
    out.push_str("</aside><section class=\"results\">");

    // Заголовок результатов: число найденных и сортировка.
    out.push_str(&format!(
        r##"<div class="results-head"><h2>Результаты поиска</h2><div class="results-right"><span id="status">{}</span><select id="sort" aria-label="Сортировка"><option value="relevance" selected>По релевантности</option><option value="date">По дате</option><option value="name">По имени</option><option value="size">По размеру</option></select></div></div>"##,
        html_escape(&status_text)
    ));

    out.push_str(r##"<div id="hitlist">"##);
    let mut rendered_hits = false;
    if let Some(err) = data.search_error {
        out.push_str(&format!(
            r##"<div class="state error" id="errorState"><div class="state-icon">!</div><h3>Ошибка поиска</h3><p>{}</p></div>"##,
            html_escape(err)
        ));
    } else if !has_query {
        out.push_str(r##"<div class="state"><div class="state-icon"><svg width="26" height="26"><use href="#i-search"/></svg></div><h3>Всё начинается с поиска</h3><p>Введите название файла или слово из документа,<br>чтобы увидеть результаты.</p></div>"##);
    } else if !query_ready {
        out.push_str(r##"<div class="state"><div class="state-icon"><svg width="26" height="26"><use href="#i-search"/></svg></div><h3>Введите ещё немного символов</h3><p>Для поиска нужно минимум 3 символа.</p></div>"##);
    } else if hits.is_empty() {
        let title = if documents == 0 {
            "Индекс пуст"
        } else {
            "Ничего не найдено"
        };
        let msg = if documents == 0 {
            "В индексе пока нет документов. Добавьте папки и запустите индексацию в приложении «Поисковик».".to_string()
        } else if dir_filter.is_empty() {
            "Попробуйте изменить запрос или снять фильтры.".to_string()
        } else {
            format!(
                "Попробуйте изменить запрос или снять фильтр по папке «{}».",
                dir_filter
            )
        };
        out.push_str(&format!(
            r##"<div class="state"><div class="state-icon"><svg width="26" height="26"><use href="#i-search"/></svg></div><h3>{title}</h3><p>{}</p></div>"##,
            html_escape(&msg)
        ));
    } else {
        rendered_hits = true;
        for (order, hit) in hits.iter().enumerate() {
            let ext = hit
                .file_name
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            let (badge_cls, badge_text) = web_badge(&ext);
            let kind = snippet_kind(&hit.file_name, hit.category);
            let title = highlight_terms_html(&hit.title, query);
            let snippet = highlight_terms_html(&hit.snippet_plain, query);
            let path = html_escape(&hit.path);
            let path_lower = html_escape(&hit.path.to_lowercase());
            let selected = if order == 0 { " selected" } else { "" };
            let mut meta = format!(
                "Размер: {} · Изменён: {}",
                human_size(hit.size),
                format_date_ms(hit.mtime_ms)
            );
            if hit.copies > 1 {
                meta.push_str(&format!(" · Копий: {}", hit.copies));
            }
            if hit.versions > 1 {
                meta.push_str(&format!(" · Версий: {}", hit.versions));
            }
            if hit.thread > 1 {
                meta.push_str(&format!(" · Писем в треде: {}", hit.thread));
            }
            out.push_str(&format!(
                r##"<article class="hit{selected}" tabindex="0" data-ext="{ext}" data-mtime="{mtime}" data-size="{size}" data-order="{order}" data-raw="{path}" data-path="{path_lower}"><div class="hit-row"><span class="badge {badge_cls}">{badge_text}</span><div class="hit-body"><h2 class="hit-title">{title}</h2><div class="path">{path}</div><div class="meta">{meta}</div>"##,
                mtime = hit.mtime_ms,
                size = hit.size,
            ));
            if !hit.snippet_plain.trim().is_empty() {
                out.push_str(&format!(
                    r##"<div class="snip"><span class="kind">{kind}</span><div class="snip-text">{snippet}</div></div>"##
                ));
            }
            out.push_str(
                r##"<div class="actions"><button class="btn primary" type="button" data-action="open" data-mode="open" title="Открыть файл в программе по умолчанию"><svg width="14" height="14"><use href="#i-open"/></svg>Открыть файл</button><button class="btn" type="button" data-action="open" data-mode="folder" title="Открыть папку с файлом"><svg width="14" height="14"><use href="#i-folder"/></svg>Открыть папку</button><button class="btn" type="button" data-action="copy" title="Скопировать полный путь в буфер обмена"><svg width="14" height="14"><use href="#i-copy"/></svg>Копировать путь</button><button class="btn" type="button" data-action="open" data-mode="openas" title="Выбрать программу для открытия"><svg width="14" height="14"><use href="#i-edit"/></svg>Открыть с помощью</button><button class="btn" type="button" data-action="open" data-mode="properties" title="Показать свойства файла"><svg width="14" height="14"><use href="#i-info"/></svg>Свойства</button><button class="btn" type="button" data-action="info" title="Технические сведения о результате"><svg width="14" height="14"><use href="#i-info"/></svg>Инфо</button></div>"##,
            );
            out.push_str(&format!(
                r##"<div class="info" hidden>Категория: <code>{cat}</code> · id: {id} · балл: {score:.2} · копий: {copies} · версий: {versions} · писем в треде: {thread}</div></div></div></article>"##,
                cat = hit.category.as_xml_str(),
                id = hit.id,
                score = hit.score,
                copies = hit.copies,
                versions = hit.versions,
                thread = hit.thread,
            ));
        }
    }
    out.push_str(r##"</div><div class="state" id="nofilter" hidden></div><footer class="footer"><div class="pager" id="pager"></div><span class="shown" id="shown"></span></footer></section></div></main>"##);
    out.push_str(r##"<div class="toast" id="toast" role="status" aria-live="polite" hidden></div><div class="loading-overlay" id="loadingOverlay" hidden><div class="loading-box"><span class="spinner"></span><p>Идёт поиск…</p></div></div>"##);

    let js_token_q = serde_json::to_string(&token_q).unwrap_or_else(|_| "\"\"".to_string());
    let js_status = serde_json::to_string(&status_text).unwrap_or_else(|_| "\"\"".to_string());
    let js_has_query = if has_query && query_ready && !has_error && rendered_hits {
        "true"
    } else {
        "false"
    };
    let js_error = if has_error { "true" } else { "false" };
    out.push_str(
        r##"<script>
const TOKEN_Q=__TOKEN_Q__;
const TOTAL=__TOTAL__;
const HAS_QUERY=__HAS_QUERY__;
const HAS_ERROR=__HAS_ERROR__;
const DIR_FILTER=__DIR_FILTER__;
const INITIAL_STATUS=__STATUS__;
const $=s=>document.querySelector(s), $$=s=>[...document.querySelectorAll(s)];
const hits=$$('#hitlist .hit');
const EXT={pdf:['pdf'],sheets:['xls','xlsx','xlsm','ods','csv','tsv'],docs:['doc','docx','odt','rtf','txt','md','markdown','tex','fb2'],dwg:['dwg','dxf']};
const state={tab:'all',types:new Set(),date:'all',from:'',to:'',sort:'relevance',page:1,per:10};
const TRUNCATED=TOTAL>hits.length;
function pluralFiles(n){const m=n%100;if(m>=11&&m<=14)return 'файлов';const d=m%10;return d===1?'файл':(d>=2&&d<=4)?'файла':'файлов'}
function fmtCount(n){return String(n).replace(/\B(?=(\d{3})+(?!\d))/g,'\u2009')}
function ext(h){return h.dataset.ext||''}
function tabOk(h){return state.tab==='all'||(EXT[state.tab]||[]).includes(ext(h))}
function typeOk(h){if(!state.types.size)return true;return [...state.types].some(t=>(EXT[t]||[]).includes(ext(h)))}
function dayStart(d){return new Date(d.getFullYear(),d.getMonth(),d.getDate()).getTime()}
function parseDateInput(v,end){if(!v)return null;const p=v.split('-').map(Number);if(p.length!==3||!p[0])return null;return new Date(p[0],p[1]-1,p[2],end?23:0,end?59:0,end?59:0).getTime()}
function dateOk(h){if(state.date==='all')return true;const t=Number(h.dataset.mtime)||0;const now=new Date(),midnight=dayStart(now);if(state.date==='today')return t>=midnight;if(state.date==='week')return t>=midnight-7*86400000;if(state.date==='month')return t>=midnight-30*86400000;if(state.date==='range'){const a=parseDateInput(state.from,false),b=parseDateInput(state.to,true);if(a!==null&&t<a)return false;if(b!==null&&t>b)return false;return true}return true}
function sortHits(list){const m={relevance:(a,b)=>Number(a.dataset.order)-Number(b.dataset.order),date:(a,b)=>Number(b.dataset.mtime)-Number(a.dataset.mtime),name:(a,b)=>a.querySelector('.hit-title').textContent.localeCompare(b.querySelector('.hit-title').textContent,'ru'),size:(a,b)=>Number(b.dataset.size)-Number(a.dataset.size)};return list.sort(m[state.sort]||m.relevance)}
function apply(){
 if(!hits.length)return;
 const filtered=sortHits(hits.filter(h=>tabOk(h)&&typeOk(h)&&dateOk(h)));
 const pages=Math.max(1,Math.ceil(filtered.length/state.per));
 state.page=Math.min(Math.max(1,state.page),pages);
 const start=(state.page-1)*state.per,page=filtered.slice(start,start+state.per),visible=new Set(page);
 const hitlist=$('#hitlist');
 hits.forEach(h=>{h.hidden=!visible.has(h);h.classList.remove('selected')});
 page.forEach(h=>{h.classList.add('selected');if(hitlist)hitlist.appendChild(h)});
 const nf=$('#nofilter');
 if(nf){nf.hidden=!(hits.length>0&&filtered.length===0);if(!nf.hidden){nf.textContent=TRUNCATED?'Среди первых '+hits.length+' результатов нет подходящих под фильтры.':'Нет файлов, подходящих под фильтры.'}}
 const allLoaded=TOTAL<=hits.length;
 for(const tab of $$('#tabs .tab[data-tab]')){const id=tab.dataset.tab,n=id==='all'?TOTAL:hits.filter(h=>(EXT[id]||[]).includes(ext(h))).length,cnt=tab.querySelector('.cnt');if(cnt)cnt.textContent=(id==='all'||allLoaded)?'('+fmtCount(n)+')':'';tab.classList.toggle('active',id===state.tab)}
 const localFiltered=state.tab!=='all'||state.types.size>0||state.date!=='all';
 const st=$('#status');
 if(st){if(localFiltered){st.textContent='Найдено: '+fmtCount(TOTAL)+' '+pluralFiles(TOTAL)+' · по фильтрам: '+fmtCount(filtered.length)+(TRUNCATED?' (среди первых '+hits.length+')':'')}else{st.textContent='Найдено: '+fmtCount(TOTAL)+' '+pluralFiles(TOTAL)}}
 const shown=$('#shown');
 if(shown)shown.textContent='Показано '+page.length+' из '+filtered.length+(TRUNCATED?' · загружено первых '+hits.length+' из '+fmtCount(TOTAL):'');
 const pager=$('#pager');
 if(pager){pager.innerHTML='';const add=(label,p,disabled,active)=>{const b=document.createElement('button');b.type='button';b.className='page-btn'+(active?' active':'');b.textContent=label;b.disabled=!!disabled;if(!disabled&&!active)b.onclick=()=>{state.page=p;apply();window.scrollTo({top:0,behavior:'smooth'})};pager.appendChild(b)};
  add('← Назад',state.page-1,state.page<=1,false);
  const from=Math.max(1,state.page-2),to=Math.min(pages,from+4);
  for(let p=from;p<=to;p++)add(String(p),p,false,p===state.page);
  add('Вперёд →',state.page+1,state.page>=pages,false);
 }
}
function clearQuery(){const q=$('.q');if(q){q.value='';q.focus()}}
function openInternet(){const q=($('.q')&&$('.q').value||'').trim();if(!q){showToast('Введите запрос для поиска в интернете.',true);return}window.open('https://www.google.com/search?q='+encodeURIComponent(q),'_blank','noopener')}
let toastTimer=null;
function showToast(text,error){const t=$('#toast');if(!t)return;t.textContent=text;t.classList.toggle('error',!!error);t.hidden=false;clearTimeout(toastTimer);toastTimer=setTimeout(()=>{t.hidden=true},4500)}
function showLoading(text){const o=$('#loadingOverlay');if(!o)return;const p=o.querySelector('p');if(p&&text)p.textContent=text;o.hidden=false}
async function openAction(btn){
 const row=btn.closest('.hit');if(!row)return;const path=row.dataset.raw||'',mode=btn.dataset.mode||'open';
 try{
  const r=await fetch('/api/open?mode='+encodeURIComponent(mode)+'&path='+encodeURIComponent(path)+TOKEN_Q,{method:'POST',headers:{'X-Requested-With':'poiskovik-open'}});
  const t=(await r.text()).trim();
  if(!r.ok){showToast('Не удалось выполнить действие: '+(t||('ошибка '+r.status)),true);return}
  if(t==='ok'){showToast(mode==='open'?'Открываю файл…':mode==='folder'?'Открываю папку…':'Команда выполнена')}
  else{showToast('Не удалось выполнить действие: файл удалён или недоступен, либо не найдена связанная программа.',true)}
 }catch(e){showToast('Не удалось связаться с приложением «Поисковик». Убедитесь, что оно запущено.',true)}
}
async function copyPath(btn){
 const row=btn.closest('.hit'),p=row?row.dataset.raw||'':'';let ok=false;
 try{
  if(navigator.clipboard&&window.isSecureContext){await navigator.clipboard.writeText(p);ok=true}
  else{const ta=document.createElement('textarea');ta.value=p;ta.style.position='fixed';ta.style.opacity='0';document.body.appendChild(ta);ta.select();ok=document.execCommand('copy');ta.remove()}
 }catch(e){ok=false}
 if(ok){const old=btn.innerHTML;btn.disabled=true;btn.textContent='Скопировано ✓';setTimeout(()=>{btn.disabled=false;btn.innerHTML=old},1400);showToast('Путь скопирован в буфер обмена')}
 else{showToast('Не удалось скопировать путь: браузер запретил доступ к буферу обмена.',true)}
}
document.addEventListener('click',e=>{const b=e.target.closest('[data-action]');if(!b)return;e.preventDefault();e.stopPropagation();const a=b.dataset.action;if(a==='open')openAction(b);else if(a==='copy')copyPath(b);else if(a==='info'){const box=b.closest('.hit-body').querySelector('.info');if(box)box.hidden=!box.hidden}});
$$('#tabs .tab[data-tab]').forEach(t=>t.onclick=()=>{state.tab=t.dataset.tab;state.page=1;apply()});
$$('.type').forEach(c=>c.onchange=()=>{state.types=new Set($$('.type:checked').map(x=>x.value));state.page=1;apply()});
$$('input[name=date]').forEach(r=>r.onchange=()=>{if(r.checked){state.date=r.value;const dr=$('#dateRange');if(dr)dr.hidden=state.date!=='range';state.page=1;apply()}});
['#dateFrom','#dateTo'].forEach(sel=>{const el=$(sel);if(el)el.onchange=()=>{state.from=$('#dateFrom').value;state.to=$('#dateTo').value;state.date='range';const rr=document.querySelector('input[name=date][value=range]');if(rr)rr.checked=true;const dr=$('#dateRange');if(dr)dr.hidden=false;state.page=1;apply()}});
const sortSel=$('#sort');if(sortSel)sortSel.onchange=e=>{state.sort=e.target.value;apply()};
const resetBtn=$('#resetFilters');if(resetBtn)resetBtn.onclick=()=>{state.tab='all';state.types.clear();state.date='all';state.from='';state.to='';state.page=1;$$('.type').forEach(c=>c.checked=false);$$('input[name=date]').forEach(r=>r.checked=(r.value==='all'));const df=$('#dateFrom'),dt=$('#dateTo');if(df)df.value='';if(dt)dt.value='';const dr=$('#dateRange');if(dr)dr.hidden=true;if(DIR_FILTER){const f=$('#folderForm');if(f){f.querySelector('input[name=dir]').value='';showLoading('Применяю фильтр по папке…');f.submit();return}}apply()};
const sf=$('#searchForm');if(sf)sf.addEventListener('submit',()=>showLoading('Идёт поиск…'));
const ff=$('#folderForm');if(ff)ff.addEventListener('submit',()=>showLoading('Применяю фильтр по папке…'));
hits.forEach(h=>{
 h.addEventListener('click',e=>{if(e.target.closest('button,a,input,select'))return;hits.forEach(x=>x.classList.remove('selected'));h.classList.add('selected')});
 h.addEventListener('focus',()=>{hits.forEach(x=>x.classList.remove('selected'));h.classList.add('selected')});
 h.addEventListener('keydown',e=>{if(e.key==='Enter'&&e.target===h){const b=h.querySelector('[data-action=open]');if(b)b.click()}});
});
if(hits.length){apply()}
</script></body></html>"##,
    );
    out.replace("__TOKEN_Q__", &js_token_q)
        .replace("__TOTAL__", &total.to_string())
        .replace("__HAS_QUERY__", js_has_query)
        .replace("__HAS_ERROR__", js_error)
        .replace(
            "__DIR_FILTER__",
            &serde_json::to_string(dir_filter).unwrap_or_else(|_| "\"\"".to_string()),
        )
        .replace("__STATUS__", &js_status)
}

use crate::format::{format_date_ms, human_size, snippet_kind};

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
                if shell("open") {
                    "ok"
                } else {
                    "err"
                }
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
                if path.starts_with("pst://") {
                    let outcome: Result<&'static str, String> = if mode == "folder" {
                        match crate::indexer::pst::outlook_source_path(&path) {
                            Some(source) if std::path::Path::new(&source).is_file() => {
                                Ok(open_path_request(&source, "folder"))
                            }
                            Some(_) => Err("файл Outlook не найден".to_string()),
                            None => Err("некорректный путь Outlook".to_string()),
                        }
                    } else {
                        crate::indexer::pst::materialize_outlook_eml(dir, &path)
                            .map(|eml| open_path_request(&eml.to_string_lossy(), &mode))
                    };
                    match outcome {
                        Ok("ok") => respond(&stream, "200 OK", "ok"),
                        Ok(status) => respond(&stream, "200 OK", status),
                        Err(msg) => respond(&stream, "400 Bad Request", &msg),
                    }
                    return;
                }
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
    let dir_filter = query_param(target, "dir")
        .unwrap_or_default()
        .trim()
        .to_string();
    let wants_html = target == "/"
        || target.starts_with("/?")
        || query_param(target, "format").as_deref() == Some("html");
    let documents = snapshot.index.len();
    // Как и в окне поиска: до 3 символов поиск не запускаем (страница покажет подсказку).
    let short_query = query.chars().filter(|c| !c.is_whitespace()).count() < 3;
    let mut search_error: Option<String> = None;
    let (hits, total) = if short_query {
        (Vec::new(), 0)
    } else {
        // Для HTML-страницы отдаём до 100 результатов: фильтры, сортировка и
        // пагинация работают на клиенте, чтобы не перезагружать страницу.
        let limit = if wants_html { 100 } else { num };
        let advanced = snapshot.advanced;
        let dir_opt = if dir_filter.is_empty() {
            None
        } else {
            Some(dir_filter.clone())
        };
        // Небольшой кэш последних запросов: обновление страницы и повторные
        // запросы не запускают поиск заново (сбрасывается при смене индекса).
        let cache_key = format!(
            "{query}\u{1f}{limit}\u{1f}{advanced}\u{1f}{}",
            dir_filter.to_lowercase()
        );
        if let Some((hits, total)) = snapshot
            .search_cache
            .iter()
            .find(|(key, _, _)| *key == cache_key)
            .map(|(_, hits, total)| (hits.clone(), *total))
        {
            (hits, total)
        } else {
            // Паника в разборе/сниппете не должна обрывать HTTP-соединение и
            // маскироваться под «ничего не найдено»: показываем ошибку поиска.
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                snapshot.index.search_with_total(
                    &query,
                    &SearchOptions {
                        ranking: Ranking::Relevance,
                        limit,
                        dedupe_copies: true,
                        group_versions: true,
                        group_threads: true,
                        advanced,
                        dir_filter: dir_opt.clone(),
                        outlook_only: false,
                    },
                )
            })) {
                Ok(result) => result,
                Err(_) => {
                    search_error = Some(
                        "Не удалось выполнить поиск по индексу. Попробуйте повторить запрос."
                            .to_string(),
                    );
                    (Vec::new(), 0)
                }
            };
            if search_error.is_none() && (!result.0.is_empty() || result.1 > 0) {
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
        let body = render_results_page(&PageData {
            query: &query,
            hits: &hits,
            total,
            documents,
            token,
            dir_filter: &dir_filter,
            search_error: search_error.as_deref(),
        });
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
    use crate::core::Category;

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
    fn page_without_query_does_not_claim_zero_results() {
        let page = render_results_page(&PageData {
            query: "",
            hits: &[],
            total: 0,
            documents: 5,
            token: None,
            dir_filter: "",
            search_error: None,
        });
        assert!(
            !page.contains("Найдено: 0 файлов"),
            "до ввода запроса нельзя показывать «найдено 0»"
        );
        assert!(page.contains("Введите запрос для поиска"));
        assert!(page.contains("Тип файла"));
        assert!(page.contains("Дата изменения"));
        for label in ["Все", "PDF", "Таблицы", "Документы", "DWG"] {
            assert!(page.contains(label), "фильтр {label}");
        }
        assert!(
            page.contains("Скопировать сам файл"),
            "ограничение браузера должно быть объяснено"
        );
    }

    #[test]
    fn page_reports_folder_filter_error_and_real_actions() {
        let hits = vec![hit()];
        let page = render_results_page(&PageData {
            query: "hello",
            hits: &hits,
            total: 1,
            documents: 10,
            token: None,
            dir_filter: "проекты",
            search_error: None,
        });
        assert!(page.contains("value=\"проекты\""), "фильтр папки сохранён");
        assert!(page.contains("Открыть файл"));
        assert!(page.contains("Открыть папку"));
        assert!(page.contains("Копировать путь"));
        assert!(page.contains("Открыть с помощью"));
        assert!(page.contains("Свойства"));
        let error_page = render_results_page(&PageData {
            query: "hello",
            hits: &[],
            total: 0,
            documents: 10,
            token: None,
            dir_filter: "",
            search_error: Some("сбой движка"),
        });
        assert!(error_page.contains("Ошибка поиска"));
        assert!(error_page.contains("сбой движка"));
    }

    #[test]
    fn page_is_responsive_and_uses_main_window_filter_names() {
        let page = results_page("hello", &[hit()], 1, 10, None);
        assert!(page.contains("@media(max-width:980px)"), "планшетная сетка");
        assert!(page.contains("@media(max-width:620px)"), "узкий экран");
        assert!(page.contains("data-tab=\"all\">Все"), "вкладка Все");
        assert!(page.contains("data-tab=\"pdf\">PDF"), "вкладка PDF");
        assert!(
            page.contains("data-tab=\"sheets\">Таблицы"),
            "вкладка Таблицы"
        );
        assert!(
            page.contains("data-tab=\"docs\">Документы"),
            "вкладка Документы"
        );
        assert!(page.contains("data-tab=\"dwg\">DWG"), "вкладка DWG");
        assert!(page.contains(">Указать период<"), "фильтр даты");
        assert!(
            page.contains("Скопировать сам файл в системный буфер обмена из браузера нельзя"),
            "ограничение копирования файла"
        );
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
