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

#[path = "main/commands.rs"]
mod commands;
use commands::*;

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
    /// Этап V2: собрать кандидат индекса со схемой v2 и merge/GC.
    PrepareV2 {
        /// Каталог кандидата (отдельный от текущего индекса).
        #[arg(long)]
        next_dir: String,
    },
    /// Этап V2: атомарно переключить current -> backup, next -> current.
    PromoteV2 {
        /// Каталог собранного кандидата.
        #[arg(long)]
        next_dir: String,
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
    },
    /// Этап V2: откат backup -> current (текущий уходит в failed).
    RollbackV2 {
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
        /// Куда перенести откатываемый текущий каталог.
        #[arg(long)]
        failed_dir: String,
    },
    /// Этап V3: собрать кандидат с дедупликацией контента (канон + копии).
    PrepareV3 {
        /// Каталог кандидата (отдельный от текущего индекса).
        #[arg(long)]
        next_dir: String,
    },
    /// Этап V3: атомарно переключить current -> backup, next -> current.
    PromoteV3 {
        /// Каталог собранного кандидата.
        #[arg(long)]
        next_dir: String,
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
    },
    /// Этап V3: откат backup -> current (текущий уходит в failed).
    RollbackV3 {
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
        /// Куда перенести откатываемый текущий каталог.
        #[arg(long)]
        failed_dir: String,
    },
    /// Этап V4: собрать кандидат V3 с zstd-сжатием docstore (A/B против LZ4).
    PrepareV4 {
        /// Каталог кандидата (отдельный от текущего индекса).
        #[arg(long)]
        next_dir: String,
        /// Уровень zstd (1..19, по умолчанию 1).
        #[arg(long, default_value_t = 1)]
        zstd_level: i32,
        /// Размер блока docstore в байтах (4096..1048576, по умолчанию 32768).
        #[arg(long, default_value_t = 32768)]
        block_size: usize,
    },
    /// Этап V4: атомарно переключить current -> backup, next -> current.
    PromoteV4 {
        /// Каталог собранного кандидата.
        #[arg(long)]
        next_dir: String,
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
    },
    /// Этап V4: откат backup -> current (текущий уходит в failed).
    RollbackV4 {
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
        /// Куда перенести откатываемый текущий каталог.
        #[arg(long)]
        failed_dir: String,
    },
    /// Этап V5: собрать кандидат с внешним content-addressed store (zstd).
    PrepareV5 {
        /// Каталог кандидата (отдельный от текущего индекса).
        #[arg(long)]
        next_dir: String,
        /// Уровень zstd для docstore/content store (1..19, по умолчанию 1).
        #[arg(long, default_value_t = 1)]
        zstd_level: i32,
        /// Размер блока docstore (4096..1048576, по умолчанию 32768).
        #[arg(long, default_value_t = 32768)]
        block_size: usize,
    },
    /// Этап V5: атомарно переключить current -> backup, next -> current.
    PromoteV5 {
        /// Каталог собранного кандидата.
        #[arg(long)]
        next_dir: String,
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
    },
    /// Этап V5: откат backup -> current (текущий уходит в failed).
    RollbackV5 {
        /// Каталог бэкапа старого индекса.
        #[arg(long)]
        backup_dir: String,
        /// Куда перенести откатываемый текущий каталог.
        #[arg(long)]
        failed_dir: String,
    },
    /// Этап V1: бэкап легаси, сжатие служебных метаданных, GC сиротских сегментов.
    Optimize {
        /// Каталог вне индекса для резервных копий удаляемых легаси-файлов.
        #[arg(long)]
        backup_dir: String,
    },
    /// Компактизация docs_meta/containers в GDDMETA2 с бэкапом (без content store).
    CompactMeta {
        /// Каталог вне индекса для бэкапа изменяемых файлов метаданных и курсора скана.
        #[arg(long)]
        backup_dir: String,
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
    if let Some(pos) = args.iter().position(|a| a == "--extract-outlook") {
        let path = args
            .get(pos + 1)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mtime = args
            .get(pos + 2)
            .and_then(|s| s.to_string_lossy().parse::<i64>().ok())
            .unwrap_or(0);
        poiskovik::indexer::pst::outlook_worker(&path, mtime);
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
            let had_explicit = !paths.is_empty();
            let stored = storage::load_settings(&dir);
            let legacy_roots = storage::dedupe_roots(&storage::load_roots(&dir));
            let configured =
                !storage::dedupe_roots(&stored.roots).is_empty() || !legacy_roots.is_empty();
            let disabled = storage::dedupe_roots(&stored.disabled_roots);
            // Корни, которые сохраняем в настройках (включая выключенные из обновления).
            let requested_roots = if had_explicit {
                storage::dedupe_roots(&paths)
            } else if !storage::dedupe_roots(&stored.roots).is_empty() {
                storage::dedupe_roots(&stored.roots)
            } else {
                legacy_roots
            };
            let paths = if paths.is_empty() {
                storage::active_roots(&requested_roots, &disabled)
            } else {
                storage::active_roots(&paths, &disabled)
            };
            let mut paths = storage::dedupe_roots(&paths);
            let mut saved_roots = requested_roots;
            if paths.is_empty() {
                if had_explicit || configured {
                    println!(
                        "Нет активных папок: все выключены из обновления (включите папку в настройках)."
                    );
                    return Ok(());
                }
                let defaults = storage::default_index_roots();
                paths = storage::active_roots(&defaults, &disabled);
                if !defaults.is_empty() && paths.is_empty() {
                    println!(
                        "Нет активных папок: все выключены из обновления (включите папку в настройках)."
                    );
                    return Ok(());
                }
                if !paths.is_empty() {
                    saved_roots = defaults;
                    println!(
                        "Настройки не заданы — индексирую по умолчанию: {}",
                        saved_roots.join(", ")
                    );
                    let mut settings = storage::load_settings(&dir);
                    settings.roots = saved_roots.clone();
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
                let summary =
                    poiskovik::indexer::streaming::index_folders_streaming_preserving_with_outlook(
                        &dir, &paths, &disabled, &progress, &cancel,
                    )?;
                storage::save_roots(&dir, &saved_roots)?;
                let mut settings = storage::load_settings(&dir);
                settings.roots = saved_roots.clone();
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
            let preserved: Vec<Document> = if disabled.is_empty() {
                Vec::new()
            } else {
                previous
                    .iter()
                    .filter(|doc| storage::path_is_preserved(&doc.path, &paths, &disabled))
                    .cloned()
                    .collect()
            };
            let mut report = report;
            // Вложенные выключенные корни внутри активного не трогаем даже
            // в legacy-ветке: их документы остаются из прошлого снимка.
            report
                .documents
                .retain(|doc| !storage::path_is_preserved(&doc.path, &paths, &disabled));
            let mut documents = storage::merge_scanned(report.documents, previous);
            if !preserved.is_empty() {
                let existing: std::collections::HashSet<String> =
                    documents.iter().map(|d| d.path.clone()).collect();
                documents.extend(
                    preserved
                        .into_iter()
                        .filter(|d| !existing.contains(&d.path)),
                );
                for (id, doc) in documents.iter_mut().enumerate() {
                    doc.id = id as u64;
                }
            }
            poiskovik::mem::debug("cli: после merge_scanned");
            // P2-5: полная переиндексация Tantivy начинается с чистого диска.
            if full && poiskovik::search::tantivy_engine::enabled() {
                storage::reset_tantivy(&dir);
            }
            storage::save(&dir, &documents)?;
            poiskovik::mem::debug("cli: после save(index.bin)");
            storage::save_roots(&dir, &saved_roots)?;
            let mut settings = storage::load_settings(&dir);
            settings.roots = saved_roots.clone();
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
                dir_filter: None,
                outlook_only: false,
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
        Command::PrepareV2 { next_dir } => run_prepare_v2(&dir, &next_dir),
        Command::PromoteV2 {
            next_dir,
            backup_dir,
        } => run_promote_v2(&dir, &next_dir, &backup_dir),
        Command::RollbackV2 {
            backup_dir,
            failed_dir,
        } => run_rollback_v2(&dir, &backup_dir, &failed_dir),
        Command::PrepareV3 { next_dir } => run_prepare_v3(&dir, &next_dir),
        Command::PromoteV3 {
            next_dir,
            backup_dir,
        } => run_promote_v3(&dir, &next_dir, &backup_dir),
        Command::RollbackV3 {
            backup_dir,
            failed_dir,
        } => run_rollback_v3(&dir, &backup_dir, &failed_dir),
        Command::PrepareV4 {
            next_dir,
            zstd_level,
            block_size,
        } => run_prepare_v4(&dir, &next_dir, zstd_level, block_size),
        Command::PromoteV4 {
            next_dir,
            backup_dir,
        } => run_promote_v4(&dir, &next_dir, &backup_dir),
        Command::RollbackV4 {
            backup_dir,
            failed_dir,
        } => run_rollback_v4(&dir, &backup_dir, &failed_dir),
        Command::PrepareV5 {
            next_dir,
            zstd_level,
            block_size,
        } => run_prepare_v5(&dir, &next_dir, zstd_level, block_size),
        Command::PromoteV5 {
            next_dir,
            backup_dir,
        } => run_promote_v5(&dir, &next_dir, &backup_dir),
        Command::RollbackV5 {
            backup_dir,
            failed_dir,
        } => run_rollback_v5(&dir, &backup_dir, &failed_dir),
        Command::Autostart { action } => run_autostart(&action, &dir),
        Command::Optimize { backup_dir } => run_optimize(&dir, &backup_dir),
        Command::CompactMeta { backup_dir } => run_compact_meta(&dir, &backup_dir),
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

#[cfg(test)]
#[path = "main/tests.rs"]
mod tests;
