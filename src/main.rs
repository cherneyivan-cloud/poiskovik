//! CLI-точка входа `poiskovik`.
//!
//! Команды (см. `PLAN.md`):
//! - `index` — инкрементальная индексация каталогов в `%LOCALAPPDATA%\poiskovik\index`;
//! - `search` — поиск по сохранённому индексу (или по каталогу `--root` без сохранения);
//! - `status` — состояние индекса.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};

use poiskovik::core::{Category, Document};
use poiskovik::indexer::{self, ScanConfig};
use poiskovik::search::{Engine, Index, Ranking, SearchOptions};
use poiskovik::storage;

#[derive(Parser, Debug)]
#[command(
    name = "poiskovik",
    version = poiskovik::ENGINE_VERSION,
    about = "Локальный поиск по файлам диска (аналог Google Desktop Search)"
)]
struct Cli {
    /// Каталог индекса (по умолчанию `%LOCALAPPDATA%\poiskovik\index`).
    #[arg(long, global = true)]
    index_dir: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Проиндексировать каталоги (инкрементально) и сохранить индекс.
    Index {
        /// Каталоги для индексации.
        paths: Vec<String>,
        /// Полная переиндексация: не переиспользовать содержимое из прошлого индекса
        /// (нужно после исправлений парсеров).
        #[arg(long)]
        full: bool,
    },
    /// Поиск: по сохранённому индексу, либо по каталогу `--root` (без сохранения).
    Search {
        /// Строка запроса (операторы: "фраза", -слово, filetype:…, under:…).
        #[arg(allow_hyphen_values = true)]
        query: String,
        /// Если задано — индексировать этот каталог в памяти и искать по нему.
        #[arg(long, short = 'r')]
        root: Option<String>,
        /// Сколько результатов показать.
        #[arg(long, short = 'n', default_value_t = 10)]
        num: usize,
        /// Сортировать по дате изменения, а не по релевантности.
        #[arg(long)]
        recency: bool,
        /// Вывести результаты в JSON.
        #[arg(long)]
        json: bool,
        /// Показывать все побайтово одинаковые копии отдельными результатами.
        #[arg(long)]
        all_copies: bool,
        /// Показывать все версии файлов (`Отчёт (1).docx`) отдельными результатами.
        #[arg(long)]
        all_versions: bool,
        /// Показывать все письма треда (`Re: Тема`) отдельными результатами.
        #[arg(long)]
        all_threads: bool,
        /// Отключить всю группировку (копии, версии, треды) одним флагом.
        #[arg(long)]
        no_grouping: bool,
    },
    /// Настройки: папки для индексирования.
    Settings {
        /// Каталоги, которые нужно индексировать (сохраняются в настройки).
        paths: Vec<String>,
        /// Показать текущие настройки.
        #[arg(long)]
        show: bool,
    },
    /// Показать состояние индекса.
    Status {
        /// Вывести в JSON (для скриптов и мониторинга).
        #[arg(long)]
        json: bool,
    },
    /// Следить за изменениями файлов и инкрементально обновлять индекс.
    Watch {
        /// Каталоги для слежения/индексации.
        paths: Vec<String>,
        /// Пауза-дебаунс в секундах после события.
        #[arg(long, default_value_t = 3)]
        debounce: u64,
    },
    /// Локальный HTTP-API поиска (аналог 127.0.0.1:4664).
    Serve {
        /// Порт (по умолчанию 4664, как у оригинала).
        #[arg(long, default_value_t = 4664)]
        port: u16,
        /// Токен доступа (параметр `s=`); также читается из `GDESKTOP_SERVE_TOKEN`.
        #[arg(long)]
        token: Option<String>,
    },
    /// Веб-история браузеров (Chrome/Edge/Firefox): показать или импортировать в индекс.
    History {
        /// Сколько записей взять.
        #[arg(long, default_value_t = 2000)]
        limit: usize,
        /// Добавить историю в индекс (иначе только показать).
        #[arg(long)]
        import: bool,
        /// Вывести в JSON.
        #[arg(long)]
        json: bool,
    },
    /// Закладки браузеров (Chrome/Edge/Firefox): показать или импортировать в индекс.
    Bookmarks {
        /// Сколько закладок взять.
        #[arg(long, default_value_t = 2000)]
        limit: usize,
        /// Добавить закладки в индекс (иначе только показать).
        #[arg(long)]
        import: bool,
        /// Вывести в JSON.
        #[arg(long)]
        json: bool,
    },
    /// Кэш страниц браузеров (blockfile Chrome/Edge): показать или импортировать в индекс.
    Cache {
        /// Каталог `Cache_Data`; по умолчанию — Chrome и Edge (Default).
        #[arg(long)]
        dir: Option<String>,
        /// Сколько страниц взять из каждого кэша.
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        /// Включить JS/CSS (по умолчанию только страницы: html/plain/xml/json).
        #[arg(long)]
        assets: bool,
        /// Добавить страницы в индекс.
        #[arg(long)]
        import: bool,
        /// Вывести в JSON.
        #[arg(long)]
        json: bool,
    },
    /// Автозапуск при входе в Windows (`on`/`off`/`status`).
    Autostart {
        /// Действие: on, off или status.
        #[arg(value_parser = ["on", "off", "status"])]
        action: String,
    },
    /// Почта Outlook из PST/OST: показать или импортировать в индекс.
    Pst {
        /// Путь к .pst/.ost.
        file: String,
        /// Сколько элементов прочитать.
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        /// Добавить письма в индекс.
        #[arg(long)]
        import: bool,
        /// Вывести в JSON.
        #[arg(long)]
        json: bool,
    },
    /// Почта Thunderbird: gloda-база или mbox-папки профиля.
    Tb {
        /// Путь к базе; по умолчанию ищется в профилях Thunderbird.
        #[arg(long)]
        db: Option<String>,
        /// Каталог профиля Thunderbird (тогда читаются mbox-папки Inbox/Sent/…).
        #[arg(long)]
        profile: Option<String>,
        /// Сколько писем взять.
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        /// Добавить письма в индекс.
        #[arg(long)]
        import: bool,
        /// Вывести в JSON.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> std::process::ExitCode {
    // Служебный режим: извлечение DWG в отдельном процессе (таймаут в парсере).
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // Постоянный воркер разбора DWG: читает пути из stdin, пишет текст в stdout.
    if args.iter().any(|a| a == "--extract-dwg-worker") {
        poiskovik::indexer::parsers::dwg_worker_loop();
        return std::process::ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--extract-worker") {
        poiskovik::indexer::parsers::parser_worker_loop();
        return std::process::ExitCode::SUCCESS;
    }
    if let Some(pos) = args.iter().position(|a| a == "--extract-dwg") {
        let path = args.get(pos + 1).cloned().unwrap_or_default();
        // SAFETY: дочерний процесс однопоточный на этом этапе.
        unsafe { std::env::set_var("GDESKTOP_DWG_INPROCESS", "1") };
        let extracted = poiskovik::indexer::parsers::extract(
            std::path::Path::new(&path),
            poiskovik::indexer::classify::Kind::Dwg,
        );
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(extracted.content.as_bytes());
        let _ = out.flush();
        return std::process::ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    let dir = cli
        .index_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(storage::index_dir);
    // Дочерние компоненты (лог пропущенных парсеров, temp_db) берут каталог
    // индекса через storage::index_dir(); для CLI с --index-dir фиксируем его.
    if cli.index_dir.is_some() {
        // SAFETY: однопоточный старт CLI до запуска фоновых потоков.
        unsafe { std::env::set_var("GDESKTOP_INDEX_DIR", &dir) };
    }
    poiskovik::panic_log::install(&dir);
    match run(cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ошибка: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let dir = cli
        .index_dir
        .map(PathBuf::from)
        .unwrap_or_else(storage::index_dir);

    match cli.command {
        Command::Index { paths, full } => {
            // Без аргументов — корни из настроек (или legacy roots.json), а если их нет
            // совсем — диск системы и папка пользователя (как первичная настройка GDS).
            let paths = if paths.is_empty() {
                storage::indexing_roots(&dir)
            } else {
                paths
            };
            let mut paths = storage::dedupe_roots(&paths);
            if paths.is_empty() {
                paths = storage::default_index_roots();
                if !paths.is_empty() {
                    println!(
                        "Настройки не заданы — индексирую по умолчанию: {}",
                        paths.join(", ")
                    );
                    let mut settings = storage::load_settings(&dir);
                    settings.roots = paths.clone();
                    let _ = storage::save_settings(&dir, &settings);
                }
            }
            if paths.is_empty() {
                println!(
                    "poiskovik-cli index: каталоги не указаны. Укажите пути или сохраните их в настройках:\n  poiskovik-cli settings C:\\Users\\me\\Documents"
                );
                return Ok(());
            }
            let roots: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            let config = ScanConfig::with_defaults(roots);
            // Прежние корни: если набор изменился, файлы старых корней из индекса уйдут
            // (внешние источники `://` сохраняются) — предупреждаем, чтобы это не
            // выглядело потерей (P2-9).
            let old_roots = storage::dedupe_roots(&storage::indexing_roots(&dir));
            let same_roots = old_roots.len() == paths.len()
                && old_roots
                    .iter()
                    .zip(&paths)
                    .all(|(a, b)| storage::root_key(a) == storage::root_key(b));
            if !old_roots.is_empty() && !same_roots {
                println!(
                    "ВНИМАНИЕ: индекс будет заменён корнями {}; файлы прежних корней ({}) из индекса уйдут, импортированные веб/почта останутся.",
                    paths.join(", "),
                    old_roots.join(", ")
                );
            }
            // Штатный путь (Tantivy): общий потоковый конвейер с GUI — без
            // монолитного index.bin и полного update(); `--full` и legacy-движок
            // оставляют прежний путь ниже.
            if poiskovik::search::tantivy_engine::enabled() && !full {
                println!("Сканирование {} каталог(ов)…", paths.len());
                let progress = poiskovik::indexer::ScanProgress::default();
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let summary = poiskovik::indexer::streaming::index_folders_streaming(
                    &dir, &paths, &progress, &cancel,
                )?;
                storage::save_roots(&dir, &paths)?;
                let mut settings = storage::load_settings(&dir);
                settings.roots = paths.clone();
                storage::save_settings(&dir, &settings)?;
                println!("Файлов найдено:        {}", summary.files_found);
                println!("Пропущено по типу:     {}", summary.skipped_by_extension);
                println!("Переиспользовано:      {}", summary.reused);
                println!("Документов в индексе:  {}", summary.documents);
                println!("Ошибок чтения:         {}", summary.errors);
                if summary.documents_capped {
                    println!(
                        "ВНИМАНИЕ: достигнут лимит документов ({}), часть файлов не проиндексирована.\n\
                         Увеличьте лимит: GDESKTOP_MAX_DOCUMENTS=<число>.",
                        indexer::default_max_documents()
                    );
                }
                if summary.content_budget_exhausted {
                    println!(
                        "ВНИМАНИЕ: бюджет текста исчерпан — часть файлов проиндексирована только по имени.\n\
                         Увеличьте лимит: GDESKTOP_CONTENT_BUDGET_MB=<МБ> (сейчас {} МБ по умолчанию).",
                        indexer::default_content_budget() / (1024 * 1024)
                    );
                }
                println!("Индекс сохранён в:     {}", dir.display());
                return Ok(());
            }

            // Межпроцессная блокировка: не даём watch/GUI/другому index писать одновременно.
            let _lock = storage::IndexLock::try_acquire(&dir)?
                .ok_or("индекс занят другим процессом (watch или GUI)")?;
            // Полная переиндексация: повреждённый индекс допустимо перезаписать (с
            // предупреждением), в отличие от импорта, который добавляет к существующему.
            let previous = match storage::load_outcome(&dir) {
                storage::LoadOutcome::Loaded(docs) => docs,
                storage::LoadOutcome::Missing => Vec::new(),
                storage::LoadOutcome::Corrupt(msg) => {
                    println!("ВНИМАНИЕ: существующий индекс повреждён и будет перезаписан: {msg}");
                    Vec::new()
                }
            };
            println!(
                "Сканирование {} каталог(ов); в индексе было {} документ(ов)…",
                config.roots.len(),
                previous.len()
            );
            let report = if full {
                println!("Полная переиндексация (содержимое перечитывается заново)");
                indexer::scan_incremental(&config, &[])
            } else {
                indexer::scan_incremental(&config, &previous)
            };
            // Файловый скан заменяет только файловые документы: импортированные
            // веб-страницы, почта и закладки должны пережить переиндексацию.
            let documents = storage::merge_scanned(report.documents, previous);
            poiskovik::mem::debug("cli: после merge_scanned");
            // P2-5: полная переиндексация Tantivy начинается с чистого диска.
            if full && poiskovik::search::tantivy_engine::enabled() {
                storage::reset_tantivy(&dir);
            }
            storage::save(&dir, &documents)?;
            poiskovik::mem::debug("cli: после save(index.bin)");
            storage::save_roots(&dir, &paths)?;
            let mut settings = storage::load_settings(&dir);
            settings.roots = paths.clone();
            storage::save_settings(&dir, &settings)?;
            println!("Файлов найдено:        {}", report.files_found);
            println!("Пропущено по типу:     {}", report.skipped_by_extension);
            println!("Переиспользовано:      {}", report.reused);
            println!("Документов в индексе:  {}", documents.len());
            println!("Ошибок чтения:         {}", report.errors);
            if report.documents_capped {
                println!(
                    "ВНИМАНИЕ: достигнут лимит документов ({}), часть файлов не проиндексирована.\n\
                     Увеличьте лимит: GDESKTOP_MAX_DOCUMENTS=<число>.",
                    indexer::default_max_documents()
                );
            }
            if report.content_budget_exhausted {
                println!(
                    "ВНИМАНИЕ: бюджет текста исчерпан — часть файлов проиндексирована только по имени.\n\
                     Увеличьте лимит: GDESKTOP_CONTENT_BUDGET_MB=<МБ> (сейчас {} МБ по умолчанию).",
                    indexer::default_content_budget() / (1024 * 1024)
                );
            }
            for (path, msg) in &report.error_samples {
                println!("  ! {path}: {msg}");
            }
            println!("Индекс сохранён в:     {}", dir.display());
            // Снимок инвертированного индекса нужен только старому движку:
            // для Tantivy поиск идёт по дисковому индексу.
            if !poiskovik::search::tantivy_engine::enabled() {
                let snapshot = Index::build(documents);
                poiskovik::mem::debug("cli: после Index::build");
                storage::save_index(&dir, &snapshot)?;
            }
            Ok(())
        }
        Command::Search {
            query,
            root,
            num,
            recency,
            json,
            all_copies,
            all_versions,
            all_threads,
            no_grouping,
        } => {
            let index: Engine = if let Some(path) = &root {
                let config = ScanConfig::with_defaults(vec![PathBuf::from(path)]);
                let documents = indexer::scan(&config).documents;
                if documents.is_empty() {
                    println!("Ничего не проиндексировано в '{path}'.");
                    return Ok(());
                }
                Engine::Legacy(Index::build(documents))
            } else if let Some(engine) = storage::load_engine(&dir) {
                engine
            } else {
                let documents = match storage::load_outcome(&dir) {
                    storage::LoadOutcome::Loaded(docs) => docs,
                    storage::LoadOutcome::Missing => {
                        println!(
                            "Индекс не найден ({}). Сначала выполните: poiskovik-cli index <каталог>.",
                            dir.display()
                        );
                        return Ok(());
                    }
                    storage::LoadOutcome::Corrupt(msg) => {
                        return Err(msg.into());
                    }
                };
                if documents.is_empty() {
                    println!(
                        "Индекс пуст ({}). Сначала выполните: poiskovik-cli index <каталог>.",
                        dir.display()
                    );
                    return Ok(());
                }
                Engine::Legacy(Index::build(documents))
            };
            if !poiskovik::search::query::parse(&query).has_conditions() {
                println!("Пустой запрос: укажите термин, фразу или фильтр.");
                return Ok(());
            }
            let advanced = storage::load_settings(&dir).advanced_query;
            let opts = SearchOptions {
                ranking: if recency {
                    Ranking::Recency
                } else {
                    Ranking::Relevance
                },
                limit: num,
                dedupe_copies: !all_copies && !no_grouping,
                group_versions: !all_versions && !no_grouping,
                group_threads: !all_threads && !no_grouping,
                advanced,
            };
            let (hits, total) = index.search_with_total(&query, &opts);
            if json {
                let array: Vec<serde_json::Value> = hits
                    .iter()
                    .map(|h| {
                        serde_json::json!({
                            "doc_id": h.id,
                            "title": h.title,
                            "path": h.path,
                            "category": h.category.as_xml_str(),
                            "score": h.score,
                            "snippet": h.snippet,
                            "snippet_plain": h.snippet_plain,
                            "snippet_highlight": h.snippet_highlight,
                            "mtime_ms": h.mtime_ms,
                            "copies": h.copies,
                            "duplicate_paths": h.duplicate_paths,
                            "versions": h.versions,
                            "version_paths": h.version_paths,
                            "thread": h.thread,
                            "thread_paths": h.thread_paths,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&array)?);
                return Ok(());
            }
            if hits.is_empty() {
                println!("Ничего не найдено по запросу '{query}'.");
                return Ok(());
            }
            println!(
                "Найдено {total} (показано {}) по запросу '{query}':",
                hits.len()
            );
            for (i, h) in hits.iter().enumerate() {
                println!(
                    "{:>2}. {}  [{}]  score={:.1}",
                    i + 1,
                    h.title,
                    h.category.as_xml_str(),
                    h.score
                );
                println!("    {}", h.path);
                if h.copies > 1 {
                    println!(
                        "    ещё копий: {} (например: {})",
                        h.copies - 1,
                        h.duplicate_paths.first().map(String::as_str).unwrap_or("—")
                    );
                }
                if h.versions > 1 {
                    println!(
                        "    ещё версий: {} (например: {})",
                        h.versions - 1,
                        h.version_paths.first().map(String::as_str).unwrap_or("—")
                    );
                }
                if h.thread > 1 {
                    println!(
                        "    писем в треде: {} (например: {})",
                        h.thread,
                        h.thread_paths.first().map(String::as_str).unwrap_or("—")
                    );
                }
                if !h.snippet.is_empty() {
                    println!("    {}", h.snippet);
                }
            }
            Ok(())
        }
        Command::Settings { paths, show } => run_settings(&paths, show, &dir),
        Command::Status { json } => {
            let stats = storage::stats(&dir)?;
            if json {
                let value = match &stats {
                    Some(s) => serde_json::json!({
                        "engine": poiskovik::ENGINE_VERSION,
                        "index_dir": dir.display().to_string(),
                        "documents": s.documents,
                        "bytes": s.bytes,
                        "saved_at_ms": s.saved_at_ms,
                        "version": s.version,
                        "index_present": s.index_present,
                        "schema": s.schema,
                    }),
                    None => serde_json::json!({
                        "engine": poiskovik::ENGINE_VERSION,
                        "index_dir": dir.display().to_string(),
                        "documents": 0,
                        "index_present": false,
                    }),
                };
                println!("{}", serde_json::to_string_pretty(&value)?);
                return Ok(());
            }
            println!("poiskovik {}", poiskovik::ENGINE_VERSION);
            println!("каталог индекса: {}", dir.display());
            match stats {
                Some(s) => {
                    println!("документов:      {}", s.documents);
                    println!("размер индекса:  {} байт", s.bytes);
                    println!("сохранён:        {} (epoch ms)", s.saved_at_ms);
                    println!("версия движка:   {}", s.version);
                    if !s.index_present {
                        println!(
                            "ВНИМАНИЕ: метаданные есть, а файл индекса отсутствует — переиндексируйте."
                        );
                    } else if s.schema == 0 {
                        println!(
                            "ВНИМАНИЕ: meta.json отсутствует или повреждён — выполните poiskovik-cli index."
                        );
                    } else if s.schema != storage::SCHEMA_VERSION {
                        println!(
                            "ВНИМАНИЕ: индекс в формате схемы {}, ожидается {} — переиндексируйте.",
                            s.schema,
                            storage::SCHEMA_VERSION
                        );
                    }
                }
                None => println!("индекс не найден (выполните poiskovik-cli index <каталог>)"),
            }
            Ok(())
        }
        Command::Watch { paths, debounce } => run_watch(&paths, &dir, debounce),
        Command::Serve { port, token } => {
            let token = token.or_else(|| std::env::var("GDESKTOP_SERVE_TOKEN").ok());
            poiskovik::web::serve(port, token.as_deref(), &dir)
        }
        Command::History {
            limit,
            import,
            json,
        } => run_history(limit, import, json, &dir),
        Command::Bookmarks {
            limit,
            import,
            json,
        } => run_bookmarks(limit, import, json, &dir),
        Command::Cache {
            dir: cache_dir,
            limit,
            assets,
            import,
            json,
        } => run_cache(cache_dir.as_deref(), limit, assets, import, json, &dir),
        Command::Autostart { action } => run_autostart(&action),
        Command::Pst {
            file,
            limit,
            import,
            json,
        } => run_pst(&file, limit, import, json, &dir),
        Command::Tb {
            db,
            profile,
            limit,
            import,
            json,
        } => run_tb(db.as_deref(), profile.as_deref(), limit, import, json, &dir),
    }
}

/// Загружает письма Thunderbird: явный профиль → явная gloda-база → найденная gloda →
/// найденный профиль (mbox).
fn load_tb_messages(
    db: Option<&str>,
    profile: Option<&str>,
    limit: usize,
) -> Result<(Vec<indexer::thunderbird::GlodaMessage>, String), String> {
    if let Some(profile) = profile {
        let profile = std::path::PathBuf::from(profile);
        let messages = indexer::thunderbird::read_profile_messages(&profile, limit)?;
        return Ok((messages, profile.display().to_string()));
    }
    if let Some(db) = db {
        let db = std::path::PathBuf::from(db);
        let messages = indexer::thunderbird::read_gloda(&db, limit)?;
        return Ok((messages, db.display().to_string()));
    }
    if let Some(db) = indexer::thunderbird::default_gloda_paths()
        .into_iter()
        .find(|p| p.exists())
    {
        let messages = indexer::thunderbird::read_gloda(&db, limit)?;
        return Ok((messages, db.display().to_string()));
    }
    if let Some(profile) = indexer::thunderbird::default_profile_dirs()
        .into_iter()
        .find(|p| p.is_dir())
    {
        let messages = indexer::thunderbird::read_profile_messages(&profile, limit)?;
        return Ok((messages, profile.display().to_string()));
    }
    Err("Профиль Thunderbird не найден (ни global-messages-db.sqlite, ни mbox-папок).".into())
}

/// Показывает и/или импортирует почту Thunderbird: gloda-база или mbox-папки профиля.
fn run_tb(
    db: Option<&str>,
    profile: Option<&str>,
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let (messages, source) = match load_tb_messages(db, profile, limit) {
        Ok(found) => found,
        Err(e) => {
            println!("{e}");
            return Ok(());
        }
    };
    if messages.is_empty() {
        println!("В '{source}' нет писем с текстом.");
        return Ok(());
    }
    if json {
        let array: Vec<serde_json::Value> = messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "subject": m.subject,
                    "from": m.from,
                    "to": m.to,
                    "body": m.body,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Прочитано писем: {} ({source})", messages.len());
        for m in messages.iter().take(5) {
            println!("  {}", truncate_chars(&m.subject, 70));
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        docs.retain(|d| !d.path.starts_with("tb://"));
        let base_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for (offset, m) in messages.iter().enumerate() {
            docs.push(Document {
                id: base_id + offset as u64,
                path: format!("tb://{source}#{offset}"),
                file_name: if m.subject.trim().is_empty() {
                    "message".into()
                } else {
                    truncate_chars(&m.subject, 80)
                },
                category: Category::Email,
                size: m.body.len() as u64,
                mtime_ms: 0,
                title: if m.subject.trim().is_empty() {
                    None
                } else {
                    Some(m.subject.clone())
                },
                content: format!("subject: {}\n{}\n{}", m.subject, m.from, m.body),
                email: Some(Box::new(poiskovik::core::EmailMeta {
                    subject: m.subject.clone(),
                    from: m.from.clone(),
                    to: m.to.clone(),
                    ..Default::default()
                })),
            });
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            messages.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и/или импортирует почту Outlook из PST/OST.
fn run_pst(
    file: &str,
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let messages = match indexer::pst::read_pst(std::path::Path::new(file), limit) {
        Ok(messages) => messages,
        Err(e) => {
            println!("{e}");
            println!("Подсказка: закройте Outlook (он держит PST эксклюзивно) и повторите.");
            return Ok(());
        }
    };
    if messages.is_empty() {
        // Диагностика: контейнер открылся, но писем с текстом нет (пустой PST,
        // только контакты/календарь либо нестандартные элементы).
        match indexer::pst::describe_pst(std::path::Path::new(file)) {
            Ok(info) => println!(
                "В '{file}' нет писем с текстом (контейнер: {}, элементов: {}{}).",
                info.format,
                info.entries,
                info.display_name
                    .as_deref()
                    .map(|n| format!(", имя: {n}"))
                    .unwrap_or_default()
            ),
            Err(_) => println!("В '{file}' нет писем с текстом."),
        }
        return Ok(());
    }
    if json {
        let array: Vec<serde_json::Value> = messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "subject": m.subject,
                    "from": m.from,
                    "to": m.to,
                    "cc": m.cc,
                    "date": m.date,
                    "body": m.body,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Прочитано писем: {}", messages.len());
        for m in messages.iter().take(5) {
            println!(
                "  {} — {}",
                truncate_chars(&m.subject, 60),
                truncate_chars(&m.from, 50)
            );
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        docs.retain(|d| !d.path.starts_with("pst://"));
        let base_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for (offset, m) in messages.iter().enumerate() {
            let content = format!(
                "from: {}\nto: {}\ncc: {}\nsubject: {}\n{}",
                m.from, m.to, m.cc, m.subject, m.body
            );
            docs.push(Document {
                id: base_id + offset as u64,
                path: format!("pst://{file}#{offset}"),
                file_name: if m.subject.trim().is_empty() {
                    "message".to_string()
                } else {
                    truncate_chars(&m.subject, 80)
                },
                category: Category::Email,
                size: m.body.len() as u64,
                mtime_ms: 0,
                title: if m.subject.trim().is_empty() {
                    None
                } else {
                    Some(m.subject.clone())
                },
                content,
                email: Some(Box::new(poiskovik::core::EmailMeta {
                    from: m.from.clone(),
                    to: m.to.clone(),
                    cc: m.cc.clone(),
                    bcc: String::new(),
                    subject: m.subject.clone(),
                })),
            });
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            messages.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и/или импортирует закладки браузеров в индекс.
fn run_bookmarks(
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let entries = indexer::bookmarks::collect_bookmarks(limit);
    if json {
        let array: Vec<serde_json::Value> = entries
            .iter()
            .map(|b| {
                serde_json::json!({
                    "title": b.title,
                    "url": b.url,
                    "folder": b.folder,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Найдено закладок: {}", entries.len());
        for b in entries.iter().take(5) {
            let folder = if b.folder.is_empty() {
                String::new()
            } else {
                format!(" [{}]", b.folder)
            };
            println!("  {}{folder} — {}", truncate_chars(&b.title, 60), b.url);
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        let mut next_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for b in entries.iter() {
            let content = if b.folder.is_empty() {
                format!("{} {}", b.title, b.url)
            } else {
                format!("{} {} {}", b.folder, b.title, b.url)
            };
            upsert_web(
                &mut docs,
                &mut next_id,
                &b.url,
                Some(b.title.clone()),
                content,
                0,
            );
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            entries.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и сохраняет настройки (папки для индексирования).
fn run_settings(
    paths: &[String],
    show: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let settings = storage::load_settings(dir);
    let existing = storage::dedupe_roots(&settings.roots);
    if !show && paths.is_empty() {
        // без аргументов — показываем
        println!("Папки для индексирования:");
        if existing.is_empty() {
            println!("  (не заданы; выполните poiskovik-cli settings C:\\путь)");
        }
        for root in &existing {
            println!("  {root}");
        }
        return Ok(());
    }
    if !show {
        let cleaned: Vec<String> = storage::dedupe_roots(paths);
        storage::save_settings(
            dir,
            &storage::Settings {
                roots: cleaned.clone(),
                ..storage::Settings::default()
            },
        )?;
        println!("Настройки сохранены ({} папок):", cleaned.len());
        for root in &cleaned {
            println!("  {root}");
        }
        println!("Проиндексируйте их: poiskovik-cli index");
        return Ok(());
    }
    println!("Папки для индексирования:");
    if existing.is_empty() {
        println!("  (не заданы; выполните poiskovik-cli settings C:\\путь)");
    }
    for root in &existing {
        println!("  {root}");
    }
    Ok(())
}

/// Показывает и/или импортирует страницы из blockfile-кэша браузеров.
fn run_cache(
    dir_arg: Option<&str>,
    limit: usize,
    assets: bool,
    import: bool,
    json: bool,
    index_dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut dirs: Vec<std::path::PathBuf> = match dir_arg {
        Some(d) => vec![std::path::PathBuf::from(d)],
        None => indexer::browser_cache::default_cache_dirs()
            .into_iter()
            .filter(|p| p.exists())
            .collect(),
    };
    if dirs.is_empty() {
        println!(
            "Кэш браузеров не найден. Укажите каталог: poiskovik-cli cache --dir <...\\Cache_Data>."
        );
        return Ok(());
    }
    let mut pages: Vec<indexer::browser_cache::CachedPage> = Vec::new();
    for path in dirs.drain(..) {
        match indexer::browser_cache::read_blockfile_cache_with(&path, limit, assets) {
            Ok(found) => {
                println!("{}: страниц {}", path.display(), found.len());
                pages.extend(found);
            }
            Err(e) => println!("{}: {e}", path.display()),
        }
    }
    // Один URL может встретиться в нескольких кэшах — оставляем самое длинное тело.
    let mut by_url: std::collections::HashMap<String, indexer::browser_cache::CachedPage> =
        std::collections::HashMap::new();
    for page in pages {
        match by_url.get(&page.url) {
            Some(existing) if existing.body.len() >= page.body.len() => {}
            _ => {
                by_url.insert(page.url.clone(), page);
            }
        }
    }
    let mut pages: Vec<_> = by_url.into_values().collect();
    pages.sort_by(|a, b| a.url.cmp(&b.url));
    if pages.is_empty() {
        println!("Текстовых страниц в кэше нет (возможно, кэш уже очищен или занят браузером).");
        return Ok(());
    }
    if json {
        let array: Vec<serde_json::Value> = pages
            .iter()
            .map(|p| {
                serde_json::json!({
                    "url": p.url,
                    "content_type": p.content_type,
                    "body": truncate_chars(&p.body, 500),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Прочитано страниц: {}", pages.len());
        for p in pages.iter().take(5) {
            let body: String = p.body.chars().take(60).collect();
            println!(
                "  {} [{}] {}",
                truncate_chars(&p.url, 80),
                p.content_type,
                body
            );
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(index_dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(index_dir)?;
        let mut base_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        let mut updated = 0usize;
        let mut added = 0usize;
        for page in &pages {
            let is_html = page.content_type.contains("html");
            let content = if is_html {
                indexer::parsers::html_to_text(&page.body)
            } else {
                page.body.clone()
            };
            let title = if is_html {
                indexer::parsers::extract_title(&page.body)
            } else {
                None
            };
            if let Some(doc) = docs.iter_mut().find(|d| d.path == page.url) {
                if !content.is_empty() {
                    doc.content = content;
                    if doc.title.is_none() {
                        doc.title = title;
                    }
                    updated += 1;
                }
            } else {
                docs.push(Document {
                    id: base_id,
                    path: page.url.clone(),
                    file_name: truncate_chars(&page.url, 120),
                    category: Category::Web,
                    size: page.body.len() as u64,
                    mtime_ms: 0,
                    title,
                    content,
                    email: None,
                });
                base_id += 1;
                added += 1;
            }
        }
        storage::save(index_dir, &docs)?;
        println!(
            "Импортировано в индекс: добавлено {added}, обновлено {updated} (всего документов: {}).",
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и/или импортирует веб-историю браузеров в индекс.
fn run_history(
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let entries = indexer::history::collect_history(limit);
    if json {
        let array: Vec<serde_json::Value> = entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "title": e.title,
                    "url": e.url,
                    "mtime_ms": e.mtime_ms,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Найдено записей истории: {}", entries.len());
        for e in entries.iter().take(5) {
            let title = truncate_chars(&e.title, 60);
            println!("  {title} — {}", e.url);
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        let mut next_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for e in entries.iter() {
            upsert_web(
                &mut docs,
                &mut next_id,
                &e.url,
                Some(e.title.clone()),
                format!("{} {}", e.title, e.url),
                e.mtime_ms,
            );
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            entries.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Управление автозапуском при входе (Windows: `HKCU\...\CurrentVersion\Run`).
fn run_autostart(action: &str) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        // Автозапуск должен поднимать трей/GUI, а не CLI: если рядом лежит
        // poiskovik.exe — регистрируем его.
        let mut launch = exe.clone();
        if let Some(dir) = exe.parent() {
            let gui = dir.join("poiskovik.exe");
            if gui.exists() {
                launch = gui;
            }
        }
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        match action {
            "on" => {
                let status = std::process::Command::new("reg")
                    .args(["add", key, "/v", "poiskovik", "/t", "REG_SZ", "/d"])
                    .arg(launch.as_os_str())
                    .arg("/f")
                    .status()?;
                if status.success() {
                    println!("Автозапуск включён: {}", launch.display());
                } else {
                    println!("Не удалось включить автозапуск");
                }
            }
            "off" => {
                let status = std::process::Command::new("reg")
                    .args(["delete", key, "/v", "poiskovik", "/f"])
                    .status()?;
                if status.success() {
                    println!("Автозапуск выключен");
                } else {
                    println!("Автозапуск не был включён");
                }
            }
            _ => {
                let output = std::process::Command::new("reg")
                    .args(["query", key, "/v", "poiskovik"])
                    .output()?;
                println!(
                    "Автозапуск: {}",
                    if output.status.success() {
                        "включён"
                    } else {
                        "выключен"
                    }
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = action;
        println!("Автозапуск поддерживается только на Windows");
    }
    Ok(())
}

/// Обновляет веб-документ по URL, не затирая уже извлечённый текст (например, из
/// кэша страниц) и не удаляя записи других источников.
fn upsert_web(
    docs: &mut Vec<Document>,
    next_id: &mut u64,
    url: &str,
    title: Option<String>,
    content: String,
    mtime_ms: i64,
) {
    let title = title.filter(|t| !t.trim().is_empty());
    if let Some(doc) = docs.iter_mut().find(|d| d.path == url) {
        if doc.title.is_none() {
            doc.title = title;
        }
        if doc.content.trim().is_empty() {
            doc.size = content.len() as u64;
            doc.content = content;
        }
        if doc.mtime_ms == 0 {
            doc.mtime_ms = mtime_ms;
        }
        return;
    }
    docs.push(Document {
        id: *next_id,
        path: url.to_string(),
        file_name: url.to_string(),
        category: Category::Web,
        size: content.len() as u64,
        mtime_ms,
        title,
        content,
        email: None,
    });
    *next_id += 1;
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

/// Следит за изменениями файлов и инкрементально обновляет индекс.
fn run_watch(
    paths: &[String],
    dir: &std::path::Path,
    debounce: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    use notify::Watcher;

    let normalized = storage::dedupe_roots(paths);
    let paths = normalized.as_slice();
    if paths.is_empty() {
        println!("poiskovik-cli watch: укажите каталоги для слежения.");
        return Ok(());
    }
    if poiskovik::search::tantivy_engine::enabled() {
        return run_watch_streaming(paths, dir, debounce);
    }
    let roots: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    let config = ScanConfig::with_defaults(roots.clone());
    // Держим блокировку записи на всё время работы watch: параллельные index/импорт
    // или второй watch не должны перезаписывать индекс.
    let _lock = storage::IndexLock::try_acquire(dir)?
        .ok_or("индекс занят другим процессом (index/GUI уже пишет)")?;

    let mut documents = storage::load_for_update(dir)?;
    let report = indexer::scan_incremental(&config, &documents);
    documents = storage::merge_scanned(report.documents, documents);
    storage::save(dir, &documents)?;
    // Снимок сразу после стартового скана: `search`/`serve` не будут пересобирать индекс.
    if !poiskovik::search::tantivy_engine::enabled() {
        let _ = storage::save_index(dir, &Index::build(documents.clone()));
    }
    println!("Начальный индекс: {} документов", documents.len());

    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    for root in &roots {
        watcher.watch(root, notify::RecursiveMode::Recursive)?;
    }
    println!("Слежение за изменениями (Ctrl+C для выхода)…");
    // Периодическая полная сверка: события могут теряться (сеть, переполнение очереди).
    const FULL_SYNC: Duration = Duration::from_secs(600);
    let mut last_full = std::time::Instant::now();
    // Снимок postings пишем не на каждое событие (это сборка индекса по всем документам),
    // а не чаще, чем раз в 30 секунд, и после полной сверки (P2-3).
    const SNAPSHOT_EVERY: Duration = Duration::from_secs(30);
    let mut last_snapshot = std::time::Instant::now() - SNAPSHOT_EVERY;

    loop {
        match rx.recv() {
            Ok(Ok(event)) => {
                // Дебаунс: подождать всплеск событий и собрать все затронутые пути.
                std::thread::sleep(Duration::from_secs(debounce.max(1)));
                let mut changed: std::collections::HashSet<PathBuf> =
                    event.paths.iter().cloned().collect();
                while let Ok(Ok(e)) = rx.try_recv() {
                    changed.extend(e.paths);
                }

                let mut reread = 0usize;
                let mut removed = 0usize;
                for path in changed {
                    let path_string = path.to_string_lossy().into_owned();
                    if path.is_dir() {
                        let report = indexer::scan(&ScanConfig::with_defaults(vec![path.clone()]));
                        if report.errors > 0 {
                            eprintln!(
                                "watch: {} ошибок в {path_string}, каталог пропущен",
                                report.errors
                            );
                            continue;
                        }
                        reread += report.documents.len();
                        replace_dir_docs(&mut documents, &path_string, report.documents);
                    } else if path.is_file() {
                        let report = indexer::scan(&ScanConfig::with_defaults(vec![path.clone()]));
                        if report.errors > 0 {
                            eprintln!("watch: ошибка чтения {path_string}, пропущено");
                            continue;
                        }
                        reread += report.documents.len();
                        replace_file_docs(&mut documents, &path_string, report.documents);
                    } else {
                        // Удалён или недоступен: убираем документы (и содержимое zip).
                        remove_path_docs(&mut documents, &path_string);
                        removed += 1;
                    }
                }

                // Раз в FULL_SYNC — полная сверка (удалённые файлы, пропущенные события).
                if last_full.elapsed() > FULL_SYNC {
                    let report = indexer::scan_incremental(&config, &documents);
                    documents = storage::merge_scanned(report.documents, documents);
                    last_full = std::time::Instant::now();
                    println!("watch: полная сверка индекса");
                }

                // Транзиентная ошибка (файл занят другим процессом) не должна убить
                // watcher: логируем и продолжаем следить.
                match storage::save(dir, &documents) {
                    Ok(()) => {
                        println!(
                            "[{:?}] перечитано файлов: {reread}, удалено: {removed}, документов: {}",
                            event.kind,
                            documents.len()
                        );
                        // Снимок — редко и после полной сверки, чтобы `search`/`serve`
                        // не пересобирали индекс каждый раз (P2-3).
                        let after_full = last_full.elapsed() < SNAPSHOT_EVERY;
                        let snapshot_ok = if poiskovik::search::tantivy_engine::enabled() {
                            true
                        } else {
                            storage::save_index(dir, &Index::build(documents.clone())).is_ok()
                        };
                        if (after_full || last_snapshot.elapsed() >= SNAPSHOT_EVERY) && snapshot_ok
                        {
                            last_snapshot = std::time::Instant::now();
                        }
                    }
                    Err(e) => eprintln!("не удалось сохранить индекс (продолжаю): {e}"),
                }
            }
            Ok(Err(e)) => eprintln!("ошибка watcher: {e}"),
            Err(_) => break,
        }
    }
    Ok(())
}

/// Вотчер для Tantivy-режима: начальный потоковый скан + инкрементальное
/// применение событий через `IncrementalWorker` (тот же путь, что в GUI).
fn run_watch_streaming(
    paths: &[String],
    dir: &std::path::Path,
    debounce: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    use notify::Watcher;

    let progress = poiskovik::indexer::ScanProgress::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let summary =
        poiskovik::indexer::streaming::index_folders_streaming(dir, paths, &progress, &cancel)?;
    // Корни сохраняем, как и обычный index: сервер/поиск знают настройки.
    storage::save_roots(dir, paths)?;
    let mut settings = storage::load_settings(dir);
    settings.roots = paths.to_vec();
    storage::save_settings(dir, &settings)?;
    println!("Начальный индекс: {} документов", summary.documents);

    let mut worker =
        poiskovik::indexer::incremental::IncrementalWorker::new(dir.to_path_buf(), paths.to_vec());
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    for root in paths {
        watcher.watch(std::path::Path::new(root), notify::RecursiveMode::Recursive)?;
    }
    println!("Слежение за изменениями (Ctrl+C для выхода)…");
    const FULL_SYNC: Duration = Duration::from_secs(600);
    let mut last_full = std::time::Instant::now();

    loop {
        match rx.recv() {
            Ok(Ok(event)) => {
                std::thread::sleep(Duration::from_secs(debounce.max(1)));
                let mut changed: std::collections::HashSet<PathBuf> =
                    event.paths.iter().cloned().collect();
                while let Ok(Ok(e)) = rx.try_recv() {
                    changed.extend(e.paths);
                }
                let changed: Vec<PathBuf> = changed.into_iter().collect();
                match worker.apply(&changed, None)? {
                    poiskovik::indexer::incremental::ApplyOutcome::Applied(sum) => println!(
                        "[{:?}] файлов: {}, документов: {}, удалено: {}, ошибок: {}",
                        event.kind, sum.updated_files, sum.updated_docs, sum.removed, sum.errors
                    ),
                    poiskovik::indexer::incremental::ApplyOutcome::Busy => {
                        println!("watch: индекс занят другим проходом, батч пропущен")
                    }
                }
                if last_full.elapsed() > FULL_SYNC {
                    let progress = poiskovik::indexer::ScanProgress::default();
                    let cancel = std::sync::atomic::AtomicBool::new(false);
                    match poiskovik::indexer::streaming::index_folders_streaming(
                        dir, paths, &progress, &cancel,
                    ) {
                        Ok(sum) => println!(
                            "watch: полная сверка индекса — {} документов",
                            sum.documents
                        ),
                        Err(e) => eprintln!("watch: ошибка полной сверки: {e}"),
                    }
                    last_full = std::time::Instant::now();
                }
            }
            Ok(Err(e)) => eprintln!("ошибка watcher: {e}"),
            Err(_) => break,
        }
    }
    Ok(())
}

/// Ключ пути для сравнения (на Windows — без учёта регистра).
fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// Заменяет документы конкретного файла (включая раскрытые записи `file.zip!inner`).
fn replace_file_docs(documents: &mut Vec<Document>, path: &str, new_docs: Vec<Document>) {
    let key = path_key(path);
    let zip_prefix = format!("{key}!");
    documents.retain(|doc| {
        let p = path_key(&doc.path);
        p != key && !p.starts_with(&zip_prefix)
    });
    documents.extend(new_docs);
}

/// Заменяет документы каталога (и вложенных) — например, после создания/удаления папки.
fn replace_dir_docs(documents: &mut Vec<Document>, dir: &str, new_docs: Vec<Document>) {
    let key = path_key(dir);
    let separators = ["\\", "/"];
    documents.retain(|doc| {
        let p = path_key(&doc.path);
        if p == key {
            return false;
        }
        !separators
            .iter()
            .any(|sep| p.starts_with(&format!("{key}{sep}")))
    });
    documents.extend(new_docs);
}

/// Удаляет документы файла/архива/каталога (включая `file.zip!inner` и содержимое папки).
fn remove_path_docs(documents: &mut Vec<Document>, path: &str) {
    let key = path_key(path);
    let zip_prefix = format!("{key}!");
    documents.retain(|doc| {
        let p = path_key(&doc.path);
        if p == key || p.starts_with(&zip_prefix) {
            return false;
        }
        !["\\", "/"]
            .iter()
            .any(|sep| p.starts_with(&format!("{key}{sep}")))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use poiskovik::web::{
        filetime_from_ms, host_is_local, icon_for, parse_query, results_page, url_decode,
        xml_escape,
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
}
