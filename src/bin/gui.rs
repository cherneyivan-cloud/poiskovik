//! Трей-приложение: иконка в системном трее, окно быстрого поиска и глобальные хоткеи.
//!
//! Запуск: `cargo run --release --features gui --bin poiskovik`.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//!
//! Быстрый вызов окна (показать/скрыть):
//! - **Ctrl-Ctrl** (как в оригинальном Google Desktop),
//! - пункт меню трея «Поиск».
//!
//! На Windows используется **блокирующий** низкоуровневый хук (`WH_KEYBOARD_LL`):
//! перехватывается только Ctrl (для двойного Ctrl). Alt+Space и двойной пробел
//! удалены — они конфликтовали с обычным вводом и системным меню. На других ОС
//! глобальные хоткеи пока не реализованы — остаётся меню трея.
//!
//! Индекс берётся из `poiskovik-cli index …`; кнопка «Обновить индекс»/пункт меню перечитывает
//! его. Ручная проверка обязательна: в headless-среде хоткеи и трей недоступны.

#[cfg(not(windows))]
use std::sync::mpsc::Receiver;

use eframe::egui;

use poiskovik::core::Category;
use poiskovik::search::{Engine, Index, SearchHit, SearchOptions};
use poiskovik::storage;
use poiskovik::update::UpdateInfo;
#[path = "gui/index_job.rs"]
mod index_job;
#[path = "gui/watcher.rs"]
mod watcher;

use index_job::index_folders;
use watcher::WatcherHandle;

/// Заголовок окна (по нему же находится HWND для acrylic-эффекта).
const WINDOW_TITLE: &str = "Поисковик";
/// Версия сборки (из Cargo.toml) — показывается в окне «Индекс» и настройках.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Сигнал от глобального хука клавиатуры (в UI-поток, не-Windows).
#[cfg(not(windows))]
enum Signal {
    Toggle,
}

/// Завершённая фоновая задача (переиндексация, открытие браузера).
enum Job {
    Indexed(String),
    /// Строка статуса от фоновой задачи (без перечитывания индекса).
    Status(String),
    /// Индекс загружен в фоне: окно не ждёт чтения гигабайтов `index.bin`.
    Loaded(Box<IndexState>),
    /// Результат фонового поиска (применяется, только если поколение актуально).
    Searched {
        generation: u64,
        hits: Vec<SearchHit>,
        /// Всего найдено совпадений (без обрезки limit).
        total: usize,
    },
    /// Вотчер применил изменения файлов к индексу.
    IndexUpdated(String),
    /// При запуске найдено более новое обновление на GitHub.
    UpdateAvailable(UpdateInfo),
    /// Фоновое скачивание и подготовка обновления завершены.
    UpdateDownloaded(Result<std::path::PathBuf, String>),
}

/// Результат фоновой загрузки индекса.
struct IndexState {
    index: Option<std::sync::Arc<Engine>>,
    index_error: bool,
    /// Готовая строка статуса (пусто — вычислить по метаданным).
    status: String,
}

/// Загружает индекс: сначала Tantivy (быстро), и только потом — весь `index.bin`.
fn load_index_state(dir: &std::path::Path) -> IndexState {
    if let Some(engine) = storage::load_engine(dir) {
        return IndexState {
            index: Some(std::sync::Arc::new(engine)),
            index_error: false,
            status: String::new(),
        };
    }
    match storage::load_outcome(dir) {
        storage::LoadOutcome::Loaded(docs) => IndexState {
            index: Some(std::sync::Arc::new(Engine::Legacy(Index::build(docs)))),
            index_error: false,
            status: String::new(),
        },
        storage::LoadOutcome::Missing => IndexState {
            index: None,
            index_error: false,
            status: format!(
                "Индекс не найден. Настройте папки в «Настройки» или выполните: poiskovik-cli index ({})",
                dir.display()
            ),
        },
        storage::LoadOutcome::Corrupt(msg) => IndexState {
            index: None,
            index_error: true,
            status: format!(
                "Ошибка индекса: {msg}. Автоиндексация остановлена, чтобы не потерять данные."
            ),
        },
    }
}

/// Результат настройки трея и хоткеев.
struct TraySetup {
    #[cfg(not(windows))]
    hotkey_rx: Receiver<Signal>,
    tray: Option<tray_icon::TrayIcon>,
    menu_search: Option<tray_icon::menu::MenuId>,
    menu_reload: Option<tray_icon::menu::MenuId>,
    menu_settings: Option<tray_icon::menu::MenuId>,
    menu_quit: Option<tray_icon::menu::MenuId>,
}

struct App {
    query: String,
    hits: Vec<SearchHit>,
    /// Всего найдено совпадений (реальный total движка, без обрезки limit).
    hits_total: usize,
    index: Option<std::sync::Arc<Engine>>,
    /// Поколение поиска: результаты от устаревших запросов отбрасываются.
    search_generation: u64,
    /// Версия списка попаданий (меняется при каждом применении результатов).
    hits_version: u64,
    /// Кэш отрисованных строк и подсвеченных LayoutJob (не пересобирается на кадр).
    rows: Vec<RowData>,
    rows_version: u64,
    rows_query: String,
    /// Контекст egui для пробуждения окна после фоновых задач.
    egui_ctx: egui::Context,
    /// Индекс есть на диске, но не читается: автоиндексация запрещена, чтобы не
    /// перезаписать его пустым результатом.
    index_error: bool,
    /// Индекс ещё читается с диска в фоне (окно уже показано).
    loading: bool,
    /// Кэш «папка → документов» (пересчитывается при смене списка папок).
    counts_cache: Option<Vec<(String, usize)>>,
    status: String,
    /// Панель настроек открыта.
    show_settings: bool,
    /// Тёмная тема включена.
    dark: bool,
    /// Нужно поставить фокус в поле поиска (после запуска/показа окна).
    focus_query: bool,
    /// Текст панели настроек (папки, по одной в строке).
    settings_text: String,
    /// Показать ручное редактирование списка (текстом) в панели настроек.
    edit_roots: bool,
    /// Идёт переиндексация в фоне.
    indexing: bool,
    /// Живой прогресс фоновой индексации (файлы/проценты).
    progress: Option<std::sync::Arc<poiskovik::indexer::ScanProgress>>,
    /// Флаг отмены текущей индексации (сетевые папки могут обходиться минутами).
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Отложенное задание индексации: ждёт простоя.
    pending_roots: Option<Vec<String>>,
    /// Текущая индексация приостановлена из-за активности пользователя.
    pause_requested: bool,
    /// Индексация запущена вручную («Начать сейчас») — автопауза не применяется.
    forced: bool,
    /// Индексация уже запускалась в текущий период простоя.
    idle_indexed: bool,
    /// Когда последний раз проверяли простой.
    idle_checked: Option<std::time::Instant>,
    /// Автообновление индекса при простое (из настроек).
    auto_index: bool,
    /// Расширенный синтаксис запроса (И/ИЛИ/НЕ, кавычки, операторы).
    advanced_query: bool,
    /// Показать окно информации об индексе.
    show_info: bool,
    /// Найденное при запуске обновление (фоновая проверка GitHub Releases).
    update: Option<UpdateInfo>,
    /// Идёт фоновое скачивание обновления.
    update_downloading: bool,
    /// Скачанное обновление, готовое к установке после остановки индексации.
    pending_update: Option<std::path::PathBuf>,
    /// Когда обновление готово к установке (ограничение ожидания индексации).
    pending_update_since: Option<std::time::Instant>,
    /// Не давать системе уходить в сон, пока идёт индексация.
    prevent_sleep: bool,
    /// Запускать «Поисковик» при входе в Windows (автозапуск).
    autostart: bool,
    /// Активен ли сейчас запрос `SetThreadExecutionState`.
    sleep_guard_active: bool,
    /// Время последнего кадра update() — для обнаружения пробуждения после сна.
    last_wall_tick: Option<std::time::SystemTime>,
    /// Фильтр категорий в палитре (Все / PDF / Таблицы / Документы / DWG).
    filter: Filter,
    /// Фильтр по имени каталога (подстрока пути без имени файла).
    dir_filter: String,
    /// Сортировка результатов (релевантность или свежесть за период).
    sort: SortMode,
    /// Выбранная строка результатов (клавиши ↑↓/Enter).
    selected: usize,
    /// Прокрутить список к выбранной строке (только после ↑/↓ или нового поиска).
    scroll_to_selected: bool,
    /// Окно уже отцентровано.
    centered: bool,
    /// Было ли окно в фокусе на прошлом кадре (для скрытия при потере фокуса).
    was_focused: bool,
    /// Эффект стекла (acrylic blur) уже применён к окну.
    glass_ready: bool,
    /// Поиск отложен (debounce при вводе).
    pending_search: bool,
    /// Время последнего изменения запроса.
    last_edit: Option<std::time::Instant>,
    /// Канал завершения фоновых задач.
    job_tx: std::sync::mpsc::Sender<Job>,
    job_rx: std::sync::mpsc::Receiver<Job>,
    /// Фоновый вотчер изменений файлов (инкрементальное обновление индекса).
    watcher: Option<WatcherHandle>,
    #[cfg(not(windows))]
    visible: bool,
    #[cfg(not(windows))]
    hotkey_rx: Receiver<Signal>,
    tray: Option<tray_icon::TrayIcon>,
    menu_search: Option<tray_icon::menu::MenuId>,
    menu_reload: Option<tray_icon::menu::MenuId>,
    menu_settings: Option<tray_icon::menu::MenuId>,
    menu_quit: Option<tray_icon::menu::MenuId>,
}

/// Начать перемещение окна при перетаскивании шапки или фона.
///
/// Используем штатный `ViewportCommand::StartDrag` (winit `Window::drag_window`):
/// winit сам ставит флаг `dragging`, шлёт `WM_NCLBUTTONDOWN/HTCAPTION` и по
/// `WM_EXITSIZEMOVE` возвращает `WM_LBUTTONUP` в egui. Прямой `SendMessageW`
/// из кадра egui «съедал» отпускание кнопки, и после первого перетаскивания
/// egui продолжал считать кнопку мыши зажатой — следующие перетаскивания
/// и клики переставали работать.
fn begin_window_drag(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        query: String,
        show_settings: bool,
        auto_start: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        // Держим цикл обновлений живым, даже когда окно скрыто (иначе сигнал хоткея
        // не будет обработан и окно не вернуть).
        let ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            loop {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
        let setup = setup_hotkeys_and_tray(cc);
        let (job_tx, job_rx) = std::sync::mpsc::channel();
        let settings = storage::load_settings(&storage::index_dir());
        install_theme(&cc.egui_ctx, settings.dark_theme);
        sync_autostart_on_startup(settings.autostart);

        let mut app = Self {
            query,
            hits: Vec::new(),
            index: None,
            search_generation: 0,
            hits_version: 0,
            rows: Vec::new(),
            rows_version: 0,
            rows_query: String::new(),
            egui_ctx: cc.egui_ctx.clone(),
            hits_total: 0,
            index_error: false,
            loading: true,
            counts_cache: None,
            status: String::new(),
            show_settings,
            dark: settings.dark_theme,
            focus_query: true,
            settings_text: storage::dedupe_roots(&settings.roots).join("\n"),
            edit_roots: false,
            indexing: false,
            progress: None,
            cancel: None,
            pending_roots: None,
            pause_requested: false,
            forced: false,
            idle_indexed: false,
            idle_checked: None,
            auto_index: settings.auto_index,
            advanced_query: settings.advanced_query,
            show_info: false,
            update: None,
            update_downloading: false,
            pending_update: None,
            pending_update_since: None,
            prevent_sleep: settings.prevent_sleep,
            autostart: settings.autostart,
            sleep_guard_active: false,
            last_wall_tick: Some(std::time::SystemTime::now()),
            filter: Filter::All,
            dir_filter: String::new(),
            sort: SortMode::Relevance,
            selected: 0,
            scroll_to_selected: false,
            centered: false,
            was_focused: false,
            glass_ready: false,
            pending_search: false,
            last_edit: None,
            job_tx,
            job_rx,
            watcher: None,
            #[cfg(not(windows))]
            visible: true,
            #[cfg(not(windows))]
            hotkey_rx: setup.hotkey_rx,
            tray: setup.tray,
            menu_search: setup.menu_search,
            menu_reload: setup.menu_reload,
            menu_settings: setup.menu_settings,
            menu_quit: setup.menu_quit,
        };
        // Индекс читаем в фоне: первый кадр окна не должен ждать гигабайты index.bin.
        let load_dir = storage::index_dir();
        let load_tx = app.job_tx.clone();
        std::thread::spawn(move || {
            let state = load_index_state(&load_dir);
            let _ = load_tx.send(Job::Loaded(Box::new(state)));
        });
        // Проверка обновлений при запуске — в фоне, чтобы не задерживать окно;
        // ошибки сети/API молча игнорируются.
        let update_tx = app.job_tx.clone();
        let update_ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            if let Ok(Some(info)) = poiskovik::update::check_for_update(APP_VERSION) {
                let _ = update_tx.send(Job::UpdateAvailable(info));
                update_ctx.request_repaint();
            }
        });
        app.status = "Загрузка индекса…".to_string();
        // Первичная настройка: индекса нет и папки не заданы — предлагаем все
        // локальные диски и отдельно папку пользователя (см. default_index_roots).
        let settings = storage::load_settings(&storage::index_dir());
        let has_documents = storage::stats(&storage::index_dir())
            .ok()
            .flatten()
            .is_some_and(|s| s.index_present && s.documents > 0);
        if auto_start && settings.roots.is_empty() && !has_documents {
            let defaults = storage::default_index_roots();
            if !defaults.is_empty() {
                let mut saved = settings;
                saved.roots = defaults.clone();
                let _ = storage::save_settings(&storage::index_dir(), &saved);
                app.settings_text = defaults.join("\n");
                app.request_index(defaults);
                app.status =
                    "Первичная настройка: индексирую диск и папку пользователя…".to_string();
            }
        }
        app
    }

    /// Ставит индексацию в очередь: она начнётся только при простое ≥ 10 минут.
    fn request_index(&mut self, roots: Vec<String>) {
        self.show_settings = false;
        self.forced = false;
        self.pending_roots = Some(roots);
        match idle_seconds() {
            Some(idle) if idle >= idle_threshold_secs() => {
                if let Some(roots) = self.pending_roots.take() {
                    self.begin_index(roots);
                }
            }
            _ => {
                self.status =
                    "Индексация начнётся после 10 минут простоя (сейчас вы работаете)".to_string();
            }
        }
    }

    /// Запускает фоновый вотчер для текущих папок из настроек (если индекс уже
    /// есть и Tantivy включён). Старый поток останавливается снятием флага.
    fn restart_watcher(&mut self) {
        self.watcher = None;
        if self.index_error || self.indexing || self.index.is_none() {
            return;
        }
        if !poiskovik::search::tantivy_engine::enabled() {
            return;
        }
        let index_dir = storage::index_dir();
        let roots = storage::load_settings(&index_dir).roots;
        if roots.is_empty() {
            return;
        }
        self.watcher = Some(watcher::spawn(
            roots,
            index_dir,
            self.job_tx.clone(),
            self.egui_ctx.clone(),
        ));
    }

    /// Запускает фоновую индексацию указанных папок с прогрессом.
    fn begin_index(&mut self, roots: Vec<String>) {
        let index_dir = storage::index_dir();
        // Полный проход сам обновит индекс — вотчер на это время останавливаем.
        self.watcher = None;
        self.show_settings = false;
        self.indexing = true;
        self.index_error = false;
        self.pause_requested = false;
        self.sync_sleep_guard();
        let progress = std::sync::Arc::new(poiskovik::indexer::ScanProgress::default());
        self.progress = Some(std::sync::Arc::clone(&progress));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cancel = Some(std::sync::Arc::clone(&cancel));
        self.status = "Индексация: подготовка…".to_string();
        let tx = self.job_tx.clone();
        std::thread::spawn(move || {
            // Паника в фоновом потоке не должна оставлять GUI в вечном состоянии
            // «Индексация…»: результат (включая ошибку) отправляется всегда.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                index_folders(&index_dir, &roots, &progress, &cancel)
            }));
            let msg = match result {
                Ok(Ok(msg)) => msg,
                Ok(Err(e)) => format!("Ошибка индексации: {e}"),
                Err(_) => "Индексация прервана: внутренняя ошибка".to_string(),
            };
            let _ = tx.send(Job::Indexed(msg));
        });
    }

    /// Принудительный запуск индексации: не ждёт простоя (кнопка «Проиндексировать сейчас»).
    fn force_index(&mut self) {
        if self.indexing {
            return;
        }
        let roots = storage::load_settings(&storage::index_dir()).roots;
        if roots.is_empty() {
            self.status = "Папки не заданы — индексировать нечего.".to_string();
            return;
        }
        self.pending_roots = None;
        self.idle_indexed = true;
        self.forced = true;
        self.begin_index(roots);
        self.status = "Индексация запущена вручную (принудительно)".to_string();
    }

    /// Останавливает индексацию по кнопке пользователя (без автопродолжения в этот простой).
    fn user_cancel_index(&mut self) {
        self.pending_roots = None;
        self.idle_indexed = true;
        self.pause_requested = false;
        self.cancel_index();
        self.status = "Индексация остановлена".to_string();
    }

    /// Просит фоновую индексацию остановиться (частичный результат сохраняется).
    fn cancel_index(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.status = "Индексация: останавливаю…".to_string();
        }
    }

    /// Открывает страницу результатов поиска в браузере (поднимая локальный сервер).
    ///
    /// Всё выполняется в фоне: запуск сервера и браузера не должен подвешивать окно
    /// («Не отвечает»), особенно если сервер поднимается секунду-две.
    fn open_in_browser(&mut self) {
        self.status = "Открываю в браузере…".to_string();
        let query = self.query.clone();
        let tx = self.job_tx.clone();
        std::thread::spawn(move || {
            let Some(port) = ensure_server() else {
                let _ = tx.send(Job::Status(
                    "Не удалось запустить локальный сервер (рядом с GUI нужен poiskovik.exe)"
                        .to_string(),
                ));
                return;
            };
            let mut url = format!(
                "http://127.0.0.1:{port}/?q={}",
                url_encode_component(query.trim())
            );
            if let Ok(token) = std::env::var("GDESKTOP_SERVE_TOKEN")
                && !token.is_empty()
            {
                url.push_str(&format!("&s={}", url_encode_component(&token)));
            }
            open_url(&url);
            let _ = tx.send(Job::Status(format!("Открыто в браузере: {url}")));
        });
    }

    /// Сколько документов индекса относится к каждой папке.
    fn folder_counts(&mut self) -> Vec<(String, usize)> {
        let roots = parse_roots(&self.settings_text);
        if let Some(cached) = &self.counts_cache
            && cached.len() == roots.len()
            && cached
                .iter()
                .zip(&roots)
                .all(|((root, _), cur)| root == cur)
        {
            return cached.clone();
        }
        // Потоковый подсчёт по docs_meta: без загрузки всего манифеста и списка
        // путей в память (на миллионах документов это иначе «подвешивает» настройки).
        let counts = storage::count_meta_by_prefix(&storage::index_dir(), &roots);
        let result: Vec<(String, usize)> = roots.into_iter().zip(counts).collect();
        self.counts_cache = Some(result.clone());
        result
    }

    /// Запускает скачивание и установку доступного обновления.
    fn start_update(&mut self, ctx: &egui::Context) {
        if self.update_downloading || self.pending_update.is_some() {
            return;
        }
        let Some(upd) = self.update.clone() else {
            return;
        };
        if upd.asset_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
            // В релизе нет ссылки на архив — открываем страницу релиза.
            self.status = format!("Открыта страница релиза {} в браузере", upd.version);
            open_url(&upd.url);
            return;
        }
        self.update_downloading = true;
        self.status = format!("Скачивание обновления {}…", upd.version);
        let tx = self.job_tx.clone();
        let egui_ctx = self.egui_ctx.clone();
        ctx.request_repaint();
        std::thread::spawn(move || {
            let result = poiskovik::update::download_update(&upd);
            let _ = tx.send(Job::UpdateDownloaded(result));
            egui_ctx.request_repaint();
        });
    }

    /// Устанавливает подготовленное обновление и перезапускает программу.
    fn handle_pending_update(&mut self, ctx: &egui::Context) {
        let Some(new_exe) = self.pending_update.clone() else {
            return;
        };
        let waited = self
            .pending_update_since
            .is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(5));
        if self.indexing && !waited {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        self.pending_update = None;
        self.pending_update_since = None;
        match poiskovik::update::install_update_and_restart(&new_exe) {
            Ok(()) => {
                self.status = "Обновление установлено — перезапуск…".to_string();
                std::process::exit(0);
            }
            Err(e) => {
                self.status = format!("Не удалось установить обновление: {e}");
            }
        }
    }

    /// Включает/снимает запрет сна, если он нужен для текущей индексации.
    fn sync_sleep_guard(&mut self) {
        let want = self.indexing && self.prevent_sleep;
        if self.sleep_guard_active != want {
            set_prevent_sleep(want);
            self.sleep_guard_active = want;
        }
    }

    /// Обнаруживает пробуждение после сна (большой разрыв во времени между
    /// кадрами update) и возобновляет незавершённую индексацию, не дожидаясь
    /// 10 минут простоя и не ставя её на паузу из-за первого ввода после сна.
    fn check_wake_resume(&mut self, ctx: &egui::Context) {
        let now = std::time::SystemTime::now();
        let gap = self
            .last_wall_tick
            .and_then(|prev| now.duration_since(prev).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.last_wall_tick = Some(now);
        if !is_wake_gap(gap) {
            return;
        }
        self.idle_checked = None;
        if self.indexing {
            // После пробуждения не даём автопаузе остановить продолжение.
            self.forced = true;
            self.status = "Индексация продолжается после пробуждения…".to_string();
        } else if let Some(roots) = self.pending_roots.take()
            && !roots.is_empty()
        {
            self.forced = true;
            self.idle_indexed = true;
            self.pause_requested = false;
            self.begin_index(roots);
            self.status = "Индексация возобновлена после пробуждения…".to_string();
        }
        ctx.request_repaint();
    }

    /// Проверяет простой и при необходимости запускает автоиндексацию.
    ///
    /// Проверка простоя (раз в 30 с и чаще во время индексации).
    ///
    /// Правила:
    /// - задание индексации (ручное или авто) **стартует только при простое** ≥ 10 минут;
    /// - если пользователь вернулся во время индексации — она приостанавливается
    ///   (частичный результат сохраняется) и продолжится при следующем простое;
    /// - автообновление запускается один раз за период простоя.
    fn check_idle_auto_index(&mut self) {
        if self.index_error {
            return;
        }
        let Some(idle) = idle_seconds() else {
            return;
        };
        if idle < active_threshold_secs() {
            self.idle_indexed = false;
            // Пользователь работает — останавливаем текущую индексацию (пауза).
            if self.indexing && !self.pause_requested && !self.forced {
                self.pause_requested = true;
                self.pending_roots = Some(storage::load_settings(&storage::index_dir()).roots);
                self.cancel_index();
                self.status = "Индексация приостановлена (вы работаете) — продолжится при простое"
                    .to_string();
            }
            return;
        }
        // Простой: сначала отложенное задание, потом автообновление.
        if self.indexing || self.show_settings || self.show_info {
            return;
        }
        if let Some(roots) = self.pending_roots.take() {
            if !roots.is_empty() {
                self.forced = false;
                self.begin_index(roots);
                self.status = "Индексация возобновлена при простое…".to_string();
            }
            return;
        }
        if !self.auto_index {
            return;
        }
        let roots = storage::load_settings(&storage::index_dir()).roots;
        if should_auto_index(idle, self.idle_indexed, !roots.is_empty()) {
            self.idle_indexed = true;
            self.forced = false;
            self.begin_index(roots);
            self.status = "Автоиндексация при простое (≥ 10 минут)…".to_string();
        }
    }

    /// Клавиатура палитры: Esc — скрыть, ↑/↓ — выбор, Enter — открыть.
    fn handle_palette_keys(&mut self, ctx: &egui::Context) {
        if self.show_settings {
            return;
        }
        let (up, down, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if self.hits.is_empty() {
            return;
        }
        if down {
            self.selected = (self.selected + 1).min(self.hits.len() - 1);
            self.scroll_to_selected = true;
        }
        if up {
            self.selected = self.selected.saturating_sub(1);
            self.scroll_to_selected = true;
        }
        if enter && let Some(hit) = self.hits.get(self.selected) {
            open_path(&hit.path);
        }
    }

    /// Скрывает окно (Esc / потеря фокуса). На Windows — через тот же путь, что хоткей.
    fn hide_window(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            let _ = ctx;
            blocking_hook::toggle_os_window();
        }
        #[cfg(not(windows))]
        {
            if self.visible {
                self.visible = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
    }

    /// Принудительно скрывает окно (Esc): не зависит от текущего флага видимости.
    fn close_window(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            let _ = ctx;
            blocking_hook::hide_os_window();
        }
        #[cfg(not(windows))]
        {
            self.visible = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }

    /// Ставит окно по центру экрана (один раз) и не даёт ему выйти за пределы монитора.
    fn center_window(&mut self, ctx: &egui::Context) {
        let (want_w, want_h) = (900.0_f32, 600.0_f32);
        // monitor_size уже в логических точках — сравниваем с размером окна напрямую.
        let mon = ctx
            .input(|i| i.viewport().monitor_size)
            .filter(|s| s.x > 1.0 && s.y > 1.0);
        if let Some(mon) = mon {
            let w = want_w.min((mon.x - 48.0).max(640.0));
            let h = want_h.min((mon.y - 80.0).max(420.0));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
            let x = ((mon.x - w) / 2.0).max(0.0);
            let y = ((mon.y - h) / 2.0).max(0.0);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(x, y)));
            return;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
            };
            // SAFETY: GetSystemMetrics — чистый запрос размеров экрана.
            let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            let x = (w - 900).max(0) / 2;
            let y = (h - 600).max(0) / 2;
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                x as f32, y as f32,
            )));
        }
    }

    /// Палитра команд: поиск, фильтры, список результатов и строка статуса.
    fn draw_palette(&mut self, ctx: &egui::Context) {
        if !self.centered {
            self.center_window(ctx);
            self.centered = true;
        }
        // Скрытие при потере фокуса (не мешаем настройкам и диалогам выбора папок).
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if self.was_focused && !focused && !self.show_settings && !self.show_info {
            self.hide_window(ctx);
        }
        self.was_focused = focused;

        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                // Фон окна: плавающая полупрозрачная панель с обводкой и тенью.
                // Светлая тема: мягкая поверхность #F8FAFC, белые карточки и поля.
                let frame = egui::Frame::none()
                    .fill(c_bg())
                    .stroke(egui::Stroke::new(1.0_f32, c_border()))
                    .rounding(egui::Rounding::same(16.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 10.0),
                        blur: 28.0,
                        spread: 0.0,
                        color: egui::Color32::from_black_alpha(30),
                    })
                    .outer_margin(egui::Margin::same(16.0))
                    .inner_margin(egui::Margin::same(16.0));
                // Кнопка «✕», «Настройки» и остальные элементы шапки рисуются
                // поверх фона и обрабатывают клики сами; на пустом месте шапки
                // срабатывает drag фона, и окно можно тянуть за всю шапку.
                let window_bg = ui.interact(
                    ui.available_rect_before_wrap(),
                    ui.id().with("window_bg_drag"),
                    egui::Sense::click_and_drag(),
                );
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.palette_content(ctx, ui);
                });
                if window_bg.drag_started() {
                    begin_window_drag(ctx);
                }
            });
    }

    /// Содержимое палитры (без фона).
    fn palette_content(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Шапка: иконка приложения, название и меню справа.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let brand = ui
                .horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                    // Векторная отрисовка вместо уменьшения 256px-текстуры:
                    // на 30px и при любом DPI иконка остаётся чёткой, без мыла.
                    draw_app_icon(ui.painter(), rect);
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Поисковик")
                            .size(19.0)
                            .strong()
                            .color(c_title()),
                    );
                })
                .response
                .interact(egui::Sense::click_and_drag());
            // Отступ от названия до соседних элементов управления (в т.ч. в компактной шапке).
            ui.add_space(8.0);
            // Окно можно двигать, потянув за иконку/название в шапке.
            // Тянем окно только при настоящем перетаскивании: клик по названию
            // не должен уходить в нативный цикл перемещения (он «съедал» мышь,
            // и следующие клики попадали мимо кнопок).
            if brand.drag_started() {
                begin_window_drag(ctx);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if menu_text(ui, "✕")
                    .on_hover_text("Скрыть в трей (Esc)")
                    .clicked()
                {
                    self.close_window(ctx);
                }
                ui.add_space(4.0);
                if menu_item(ui, MenuIcon::Gear, "Настройки")
                    .on_hover_text("Папки, тема, индекс")
                    .clicked()
                {
                    self.open_settings();
                }
                ui.add_space(4.0);
                if menu_item(ui, MenuIcon::Globe, "Расширенный поиск")
                    .on_hover_text("Результаты в браузере")
                    .clicked()
                {
                    self.open_in_browser();
                }
                ui.add_space(4.0);
                if pill_button(ui, "Индекс")
                    .on_hover_text("Состояние индекса и папки")
                    .clicked()
                {
                    self.show_info = !self.show_info;
                }
                if let Some(upd) = self.update.clone() {
                    ui.add_space(4.0);
                    let label = if self.update_downloading {
                        format!("Загрузка обновления {}…", upd.version)
                    } else {
                        format!("Обновление {}", upd.version)
                    };
                    if menu_text(ui, &label)
                        .on_hover_text("Скачать и установить обновление (программа перезапустится)")
                        .clicked()
                    {
                        self.start_update(ctx);
                    }
                }
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(78.0, 20.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let (dot, _) =
                            ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot.center(), 3.5, c_online());
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new("В сети").color(c_online()).size(13.0));
                    },
                );
            });
        });

        ui.add_space(12.0);

        // Поле поиска: белая карточка со скруглением 14px, мягкой лупой и клавишей Esc.
        egui::Frame::none()
            .fill(c_window())
            .stroke(egui::Stroke::new(1.0_f32, c_border()))
            .rounding(egui::Rounding::same(14.0))
            .shadow(egui::epaint::Shadow {
                offset: egui::vec2(0.0, 2.0),
                blur: 8.0,
                spread: 0.0,
                color: egui::Color32::from_black_alpha(10),
            })
            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    draw_magnifier(ui);
                    let resp = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.query)
                                .hint_text(
                                    egui::RichText::new("Поиск файлов")
                                        .color(egui::Color32::from_rgb(148, 163, 184)),
                                )
                                .font(egui::TextStyle::Heading)
                                .text_color(c_text())
                                .frame(false)
                                .desired_width((ui.available_width() - 60.0).max(120.0)),
                        )
                        .on_hover_text(if self.advanced_query {
                            "Операторы: И/AND, ИЛИ/OR, НЕ/NOT или -слово, \"точная фраза\", \
                             «нестрогая фраза», filetype:dwg, intitle:слово, inurl:папка, \
                             AROUND(5)"
                        } else {
                            "Фразы в кавычках, -слово и filetype: работают и без расширенного синтаксиса"
                        });
                    if resp.changed() {
                        self.pending_search = true;
                        self.last_edit = Some(std::time::Instant::now());
                        ctx.request_repaint_after(std::time::Duration::from_millis(180));
                    }
                    if !resp.has_focus() && self.focus_query {
                        resp.request_focus();
                    }
                    if resp.has_focus() && ctx.input(|i| i.focused) {
                        self.focus_query = false;
                    }
                    let _ = esc_badge(ui);
                });
            });

        ui.add_space(8.0);
        // Фильтры слева, обновление индекса справа.
        ui.horizontal(|ui| {
            for filter in [
                Filter::All,
                Filter::Pdf,
                Filter::Sheets,
                Filter::Docs,
                Filter::Dwg,
            ] {
                if chip(ui, filter.label(), self.filter == filter).clicked() {
                    self.filter = filter;
                    self.run_search();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = "Индексация…";
                if pill_button(ui, label)
                    .on_hover_text(if self.indexing {
                        "Идёт индексация"
                    } else {
                        "Запустить переиндексацию сейчас"
                    })
                    .clicked()
                    && !self.indexing
                {
                    self.force_index();
                }
            });
        });

        ui.add_space(6.0);
        // Фильтр по каталогу и сортировка по дате изменения.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Папка:").color(c_muted()).size(11.5));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.dir_filter)
                    .hint_text(
                        egui::RichText::new("часть пути...")
                            .color(egui::Color32::from_rgb(148, 163, 184)),
                    )
                    .desired_width(250.0)
                    .text_color(c_text()),
            );
            if edit.changed() {
                self.run_search();
            }
            if !self.dir_filter.is_empty()
                && ui
                    .small_button("×")
                    .on_hover_text("Очистить фильтр по папке")
                    .clicked()
            {
                self.dir_filter.clear();
                self.run_search();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = format!("Сортировка: {}", self.sort.short_label());
                let sort_color = if is_dark() {
                    c_text()
                } else {
                    egui::Color32::from_rgb(71, 85, 105)
                };
                ui.menu_button(
                    egui::RichText::new(label).color(sort_color).size(12.0),
                    |ui| {
                        for mode in SortMode::ALL {
                            if ui
                                .selectable_label(self.sort == mode, mode.label())
                                .clicked()
                            {
                                self.sort = mode;
                                self.run_search();
                                ui.close_menu();
                            }
                        }
                    },
                )
                .response
                .on_hover_text("Порядок результатов и период по дате изменения");
            });
        });

        ui.add_space(8.0);
        ui.painter().hline(
            ui.max_rect().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0_f32, c_border()),
        );
        ui.add_space(6.0);

        // Данные строк (сниппеты содержимого для каждой карточки). Пересобираются
        // только при смене результатов или запроса, а не на каждом кадре.
        let query = self.query.clone();
        if self.rows_version != self.hits_version || self.rows_query != query {
            self.rows = build_rows(&self.hits, &query);
            self.rows_version = self.hits_version;
            self.rows_query = query.clone();
        }
        let rows = std::mem::take(&mut self.rows);

        let list_height = (ui.available_height() - 30.0).max(80.0);
        let mut open_selected: Option<String> = None;
        egui::ScrollArea::vertical()
            .max_height(list_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.add_space(14.0);
                    let hint = if self.query.trim().is_empty() {
                        "Начните вводить — поиск по имени и содержимому файлов."
                    } else if !query_ready(&self.query) {
                        "Введите минимум 3 символа."
                    } else {
                        "Ничего не найдено."
                    };
                    ui.label(egui::RichText::new(hint).color(c_muted()));
                    return;
                }
                for (i, row) in rows.iter().enumerate() {
                    let selected = i == self.selected;
                    let fill = if selected { c_selected() } else { c_window() };
                    let card_stroke = if selected {
                        if is_dark() {
                            egui::Color32::from_rgb(59, 130, 246)
                        } else {
                            egui::Color32::from_rgb(191, 219, 254)
                        }
                    } else {
                        c_border()
                    };
                    let card = egui::Frame::none()
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0_f32, card_stroke))
                        .rounding(egui::Rounding::same(14.0))
                        .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                file_badge(ui, &row.name);
                                ui.add_space(8.0);
                                ui.vertical(|ui| {
                                    // Колонка текста не должна заезжать под размер/дату/меню.
                                    ui.set_max_width((ui.available_width() - 280.0).max(160.0));
                                    ui.add(egui::Label::new(row.title_job.clone()).truncate())
                                        .on_hover_text(&row.path);
                                    let mut subtitle = row.dir.clone();
                                    if row.copies > 1 {
                                        subtitle.push_str(&format!(" · копий: {}", row.copies));
                                    }
                                    if row.versions > 1 {
                                        subtitle.push_str(&format!(" · версий: {}", row.versions));
                                    }
                                    if row.thread > 1 {
                                        subtitle.push_str(&format!(" · писем: {}", row.thread));
                                    }
                                    // Путь: полный, с обрезкой по ширине («…» в конце);
                                    // полный путь — во всплывающей подсказке.
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(subtitle)
                                                .color(c_muted())
                                                .size(12.0),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&row.path);
                                    if let Some(job) = row.snippet_job.clone() {
                                        ui.add_space(4.0);
                                        ui.label(job);
                                    }
                                    if selected {
                                        // Команды файла кнопками у выбранного результата.
                                        ui.add_space(5.0);
                                        ui.horizontal(|ui| {
                                            if ui.small_button("Открыть").clicked() {
                                                open_selected = Some(row.path.clone());
                                            }
                                            if ui.small_button("С помощью").clicked() {
                                                open_with(&row.path);
                                            }
                                            if ui.small_button("В папке").clicked() {
                                                reveal_in_folder(&row.path);
                                            }
                                            if ui.small_button("Копировать путь").clicked()
                                            {
                                                ui.ctx().copy_text(row.path.clone());
                                            }
                                            if ui.small_button("Свойства").clicked() {
                                                show_properties(&row.path);
                                            }
                                        });
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Min),
                                    |ui| {
                                        // Кнопка команд файла (как контекстное меню Проводника).
                                        ui.menu_button(
                                            egui::RichText::new("...").color(c_muted()).size(12.0),
                                            |ui| {
                                                hit_actions(ui, &row.path, &mut open_selected);
                                            },
                                        )
                                        .response
                                        .on_hover_text(
                                            "Открыть, «с помощью», показать в папке, \
                                             копировать путь, свойства",
                                        );
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} · {} · {}",
                                                human_size(row.size),
                                                format_mtime_date(row.mtime),
                                                human_age(row.mtime)
                                            ))
                                            .color(c_muted())
                                            .size(11.0),
                                        );
                                        if selected {
                                            ui.add(egui::Label::new(
                                                egui::RichText::new("Enter")
                                                    .color(c_muted())
                                                    .size(10.5),
                                            ));
                                        }
                                    },
                                );
                            });
                        });
                    // Правый клик по карточке — те же команды.
                    card.response
                        .context_menu(|ui| hit_actions(ui, &row.path, &mut open_selected));
                    let card_rect = card.response.rect;
                    if selected {
                        // Акцентная полоса у левого края выбранной карточки.
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                card_rect.left_top() + egui::vec2(0.0, 7.0),
                                egui::vec2(3.0, (card_rect.height() - 14.0).max(8.0)),
                            ),
                            egui::Rounding::same(2.0),
                            c_accent(),
                        );
                    }
                    let frame_resp = card.response.interact(egui::Sense::click());
                    if frame_resp.clicked() {
                        self.selected = i;
                    }
                    if frame_resp.double_clicked() {
                        open_selected = Some(row.path.clone());
                    }
                    if selected && self.scroll_to_selected {
                        frame_resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    ui.add_space(10.0);
                }
            });
        self.rows = rows;
        self.scroll_to_selected = false;
        if let Some(path) = open_selected {
            open_path(&path);
        }

        ui.add_space(4.0);
        ui.painter().hline(
            ui.max_rect().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0_f32, c_border()),
        );
        ui.add_space(4.0);
        // Левая и правая части строки не должны наезжать друг на друга: сначала
        // рисуем подсказку справа, затем левую часть в оставшемся месте с обрезкой
        // (длинное имя файла иначе перекрывает «Стрелки — выбор…»).
        let total = if self.query.trim().is_empty() || !query_ready(&self.query) {
            0
        } else {
            self.hits_total
        };
        let mut left = format!("Найдено {total} файлов");
        if self.indexing {
            left.push(' ');
            left.push_str(&match self.progress.as_ref() {
                Some(p) => match p.fraction() {
                    Some(f) => {
                        let mut text = format!(
                            "· индексация {:.0}% ({} из {})",
                            f * 100.0,
                            p.done(),
                            p.total()
                        );
                        let reused = p.reused();
                        if reused > 0 {
                            text.push_str(&format!(" · переиспользовано {reused}"));
                        }
                        if f < 1.0
                            && let Some(current) = p.current()
                        {
                            text.push_str(&format!(" · {}", short_name(&current)));
                        }
                        text
                    }
                    None => match p.discovered() {
                        0 => "· индексация: обход папок…".to_string(),
                        n => format!("· индексация: найдено {n} файлов"),
                    },
                },
                None => "· индексация: подготовка…".to_string(),
            });
        } else if self.loading {
            left.push_str(" · загрузка индекса…");
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new("Стрелки — выбор   Enter — открыть   Esc — закрыть")
                    .color(c_muted())
                    .size(11.5),
            );
            ui.add_space(4.0);
            draw_arrows(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(left).color(c_muted()).size(11.5))
                        .truncate(),
                );
            });
        });
    }

    /// Полный выход из приложения по пункту трея «Выход».
    ///
    /// Останавливает вотчер/индексацию, убирает иконку трея и завершает процесс,
    /// не полагаясь на доставку `ViewportCommand::Close` скрытому окну.
    fn quit_app(&mut self) -> ! {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.watcher = None;
        if self.indexing {
            // Даём фоновой индексации коротко дописать уже обработанный батч.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            while std::time::Instant::now() < deadline {
                match self.job_rx.try_recv() {
                    Ok(Job::Indexed(_)) => break,
                    Ok(_) => continue,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }
        self.tray = None;
        std::process::exit(0);
    }

    /// Показать окно поиска из трея (пункт «Поиск») и поставить фокус в поле запроса.
    /// В отличие от Ctrl-Ctrl/левого клика по трею не скрывает уже открытое окно.
    fn show_search_from_tray(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            let _ = blocking_hook::force_show_window();
        }
        #[cfg(not(windows))]
        {
            self.visible = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.show_settings = false;
        self.show_info = false;
        self.focus_query = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// Перечитывает индекс с диска и обновляет строку статуса.
    fn reload(&mut self) {
        let state = load_index_state(&storage::index_dir());
        self.apply_index_state(state);
    }

    /// Применяет загруженное состояние индекса (из фонового потока или `reload`).
    fn apply_index_state(&mut self, state: IndexState) {
        self.index = state.index;
        self.index_error = state.index_error;
        self.loading = false;
        self.counts_cache = None;
        if state.status.is_empty() {
            self.refresh_status();
        } else {
            self.status = state.status;
        }
        self.run_search();
    }

    /// Строка статуса: количество документов, время обновления и папки из настроек.
    fn refresh_status(&mut self) {
        let dir = storage::index_dir();
        let settings = storage::load_settings(&dir);
        let roots = if settings.roots.is_empty() {
            "не заданы".to_string()
        } else {
            storage::dedupe_roots(&settings.roots).join("; ")
        };
        // Прогресс индексации показывается отдельно (полоса и нижняя строка), поэтому
        // в статусе его нет: иначе те же числа дублировались с расхождением во времени.
        let stats = storage::stats(&dir).ok().flatten();
        self.status = match stats {
            Some(s) if s.index_present && s.schema != 0 => {
                format!(
                    "Индекс: {} документов · обновлён {} · папки: {}",
                    s.documents,
                    human_age(s.saved_at_ms),
                    roots
                )
            }
            _ if self.indexing => format!("папки: {roots}"),
            _ => format!("Индекс не найден · папки: {roots}"),
        };
    }

    fn run_search(&mut self) {
        self.pending_search = false;
        self.search_generation = self.search_generation.wrapping_add(1);
        let generation = self.search_generation;
        let Some(index) = self.index.clone() else {
            self.apply_search_results(generation, Vec::new(), 0);
            return;
        };
        if !query_ready(&self.query) {
            self.apply_search_results(generation, Vec::new(), 0);
            return;
        }
        // Поиск — в фоновый поток: тяжёлый запрос не должен замораживать окно.
        let query = self.query.clone();
        let filter = self.filter;
        let dir_filter = self.dir_filter.trim().to_lowercase();
        let sort = self.sort;
        let advanced = self.advanced_query;
        let tx = self.job_tx.clone();
        let egui_ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            // Для сортировки по дате нужен запас: после отсева по периоду
            // результатов остаётся меньше, чем отдаёт движок.
            let limit = if sort == SortMode::Relevance {
                200
            } else {
                600
            };
            let mut narrowed = false;
            let (mut hits, total) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                index.search_with_total(
                    &query,
                    &SearchOptions {
                        limit,
                        advanced,
                        ..Default::default()
                    },
                )
            }))
            .unwrap_or_default();
            // Без клиентских фильтров показываем реальный total движка (а не limit),
            // чтобы число найденных файлов совпадало с веб-страницей.
            let mut narrowed_hits: Option<usize> = None;
            if filter != Filter::All {
                hits.retain(|h| filter.matches(&h.file_name));
                narrowed = true;
                narrowed_hits = Some(hits.len());
            }
            if !dir_filter.is_empty() {
                hits.retain(|h| dir_matches(&h.path, &dir_filter));
                narrowed = true;
                narrowed_hits = Some(hits.len());
            }
            if let Some(cutoff) = sort.cutoff_ms(now_ms()) {
                hits.retain(|h| h.mtime_ms >= cutoff);
                hits.sort_by_key(|h| std::cmp::Reverse(h.mtime_ms));
                narrowed = true;
                narrowed_hits = Some(hits.len());
            }
            if narrowed {
                hits.truncate(60);
            }
            let _ = tx.send(Job::Searched {
                generation,
                hits,
                total: reported_found_count(total, narrowed_hits),
            });
            egui_ctx.request_repaint();
        });
    }

    /// Применяет результаты поиска, если они относятся к актуальному запросу.
    fn apply_search_results(&mut self, generation: u64, hits: Vec<SearchHit>, total: usize) {
        if generation != self.search_generation {
            return;
        }
        self.hits = hits;
        self.hits_total = total;
        self.hits_version = self.hits_version.wrapping_add(1);
        self.selected = 0;
        self.scroll_to_selected = true;
    }

    /// Показывает/скрывает окно (по хоткею или пункту меню).
    fn toggle_window(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            let visible = blocking_hook::toggle_os_window();
            if visible {
                self.focus_query = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        #[cfg(not(windows))]
        {
            self.visible = !self.visible;
            if self.visible {
                self.focus_query = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
    }

    fn handle_hotkeys(&mut self, ctx: &egui::Context) {
        // Завершённые фоновые задачи (переиндексация из настроек).
        while let Ok(job) = self.job_rx.try_recv() {
            match job {
                Job::Indexed(msg) => {
                    self.indexing = false;
                    self.progress = None;
                    self.cancel = None;
                    self.forced = false;
                    self.sync_sleep_guard();
                    if self.pause_requested {
                        // Пауза из-за активности пользователя: задание остаётся в очереди.
                        self.pause_requested = false;
                        if self.pending_roots.is_none() {
                            self.pending_roots =
                                Some(storage::load_settings(&storage::index_dir()).roots);
                        }
                        self.status =
                            "Индексация приостановлена — продолжится при простое".to_string();
                        self.restart_watcher();
                        return;
                    }
                    self.reload();
                    self.restart_watcher();
                    // Результат индексации важнее общего статуса — показываем его.
                    self.status = msg;
                }
                Job::Status(msg) => {
                    self.status = msg;
                }
                Job::Loaded(state) => {
                    self.apply_index_state(*state);
                    self.restart_watcher();
                }
                Job::Searched {
                    generation,
                    hits,
                    total,
                } => {
                    self.apply_search_results(generation, hits, total);
                }
                Job::IndexUpdated(msg) => {
                    if !self.indexing {
                        self.reload();
                    }
                    self.status = msg;
                }
                Job::UpdateAvailable(info) => {
                    let version = info.version.clone();
                    self.update = Some(info);
                    if !self.indexing {
                        self.status =
                            format!("Доступно обновление {version} — скачать можно из шапки");
                    }
                }
                Job::UpdateDownloaded(result) => {
                    self.update_downloading = false;
                    match result {
                        Ok(exe) => {
                            self.pending_update = Some(exe);
                            self.pending_update_since = Some(std::time::Instant::now());
                            if self.indexing {
                                if let Some(cancel) = &self.cancel {
                                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                self.pause_requested = false;
                                self.forced = true;
                                self.status = "Завершаем индексацию перед обновлением…".to_string();
                            } else {
                                self.status = "Обновление загружено — перезапуск…".to_string();
                            }
                        }
                        Err(e) => {
                            self.status = format!("Ошибка обновления: {e}");
                        }
                    }
                    ctx.request_repaint();
                }
            }
        }
        #[cfg(not(windows))]
        while self.hotkey_rx.try_recv().is_ok() {
            self.toggle_window(ctx);
        }
        // Клик левой кнопкой по иконке в трее — показать/скрыть окно (как в GDS).
        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            if matches!(
                event,
                tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                }
            ) {
                self.toggle_window(ctx);
            }
        }
        while let Ok(event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
            if Some(&event.id) == self.menu_search.as_ref() {
                self.show_search_from_tray(ctx);
            } else if Some(&event.id) == self.menu_reload.as_ref() {
                self.reload();
            } else if Some(&event.id) == self.menu_settings.as_ref() {
                self.open_settings();
            } else if Some(&event.id) == self.menu_quit.as_ref() {
                // Выход из трея завершает процесс сразу: окно может быть скрыто,
                // и `ViewportCommand::Close` для скрытого окна не доходит до winit.
                self.quit_app();
            }
        }
    }

    /// Открывает панель настроек с текущими папками.
    fn open_settings(&mut self) {
        let settings = storage::load_settings(&storage::index_dir());
        self.settings_text = storage::dedupe_roots(&settings.roots).join("\n");
        self.show_settings = true;
    }

    /// Переключает светлую/тёмную тему и сохраняет выбор.
    fn set_theme(&mut self, ctx: &egui::Context, dark: bool) {
        if self.dark == dark {
            return;
        }
        self.dark = dark;
        install_theme(ctx, dark);
        let dir = storage::index_dir();
        let mut settings = storage::load_settings(&dir);
        settings.dark_theme = dark;
        let _ = storage::save_settings(&dir, &settings);
        #[cfg(windows)]
        {
            // Перекрашиваем acrylic-подложку под новую тему.
            self.glass_ready = false;
        }
        ctx.request_repaint();
    }
}

/// Минимум символов в запросе, после которого начинаем поиск.
const MIN_QUERY_CHARS: usize = 3;

/// Достаточно ли введено для поиска (≥ 3 символов, пробелы не считаются).
fn query_ready(query: &str) -> bool {
    query.chars().filter(|c| !c.is_whitespace()).count() >= MIN_QUERY_CHARS
}

/// Фильтр категорий в окне поиска.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Pdf,
    Sheets,
    Docs,
    Dwg,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Filter::All => "Все",
            Filter::Pdf => "PDF",
            Filter::Sheets => "Таблицы",
            Filter::Docs => "Документы",
            Filter::Dwg => "DWG",
        }
    }

    /// Подходит ли файл под фильтр (по расширению).
    fn matches(self, file_name: &str) -> bool {
        let ext = file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match self {
            Filter::All => true,
            Filter::Pdf => ext == "pdf",
            Filter::Sheets => matches!(
                ext.as_str(),
                "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv"
            ),
            Filter::Docs => matches!(
                ext.as_str(),
                "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "markdown" | "tex" | "fb2"
            ),
            Filter::Dwg => matches!(ext.as_str(), "dwg" | "dxf"),
        }
    }
}

/// Сортировка результатов: по релевантности или по дате изменения с периодом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Relevance,
    Today,
    Days7,
    Days30,
    Days365,
}

impl SortMode {
    const ALL: [SortMode; 5] = [
        SortMode::Relevance,
        SortMode::Today,
        SortMode::Days7,
        SortMode::Days30,
        SortMode::Days365,
    ];

    fn label(self) -> &'static str {
        match self {
            SortMode::Relevance => "По релевантности",
            SortMode::Today => "Изменены сегодня",
            SortMode::Days7 => "Изменены за 7 дней",
            SortMode::Days30 => "Изменены за 30 дней",
            SortMode::Days365 => "Изменены за 365 дней",
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            SortMode::Relevance => "по релевантности",
            SortMode::Today => "сегодня",
            SortMode::Days7 => "7 дней",
            SortMode::Days30 => "30 дней",
            SortMode::Days365 => "365 дней",
        }
    }

    /// Нижняя граница даты изменения (epoch-мс) или `None` для релевантности.
    fn cutoff_ms(self, now_ms: i64) -> Option<i64> {
        let day = 24 * 60 * 60 * 1000;
        match self {
            SortMode::Relevance => None,
            SortMode::Today => Some(now_ms - day),
            SortMode::Days7 => Some(now_ms - 7 * day),
            SortMode::Days30 => Some(now_ms - 30 * day),
            SortMode::Days365 => Some(now_ms - 365 * day),
        }
    }
}

/// Совпадает ли каталог файла с фильтром (подстрока пути без имени файла).
fn dir_matches(path: &str, needle: &str) -> bool {
    let dir = path
        .rsplit_once(['\\', '/'])
        .map(|(d, _)| d)
        .unwrap_or(path);
    dir.to_lowercase().contains(needle)
}

/// Человекочитаемый размер: «2.4 МБ».
/// Дата изменения файла в локальном времени: `дд.мм.гггг`.
fn format_mtime_date(ms: i64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        use windows_sys::Win32::System::Time::FileTimeToSystemTime;
        let ticks = (ms as i128 + 11_644_473_600_000i128) * 10_000i128;
        let ticks = ticks.clamp(0, i64::MAX as i128) as u64;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut local = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: ft/local/st — валидные структуры; вызовы только конвертируют время.
        let ok = unsafe {
            FileTimeToLocalFileTime(&ft, &mut local) != 0
                && FileTimeToSystemTime(&local, &mut st) != 0
        };
        if ok {
            return format!("{:02}.{:02}.{:04}", st.wDay, st.wMonth, st.wYear);
        }
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days_utc(days);
    format!("{d:02}.{m:02}.{y}")
}

fn civil_from_days_utc(days: i64) -> (i64, u32, u32) {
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

fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} Б")
    } else if b < KB * KB {
        format!("{:.1} КБ", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} МБ", b / (KB * KB))
    } else {
        format!("{:.2} ГБ", b / (KB * KB * KB))
    }
}

/// Текст с подсветкой вхождений запроса (без учёта регистра).
fn highlighted_job(text: &str, query: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let q = query.trim().to_lowercase();
    let highlight = c_highlight();
    let base = egui::TextFormat {
        color: c_text(),
        font_id: egui::FontId::proportional(15.0),
        ..Default::default()
    };
    if q.is_empty() {
        job.append(text, 0.0, base);
        return job;
    }
    let hi = egui::TextFormat {
        // Текст на жёлтой подсветке всегда тёмный — и в светлой, и в тёмной теме.
        background: highlight,
        color: C_TEXT,
        font_id: egui::FontId::proportional(15.0),
        ..Default::default()
    };
    push_highlighted(&mut job, text, query, &base, &hi);
    job
}

/// Разбирает текст настроек в список папок (одна в строке, `#` — комментарий):
/// нормализует пути и убирает точные дубликаты; вложенные папки остаются
/// отдельными строками, а обход схлопывает их сам.
fn parse_roots(text: &str) -> Vec<String> {
    let roots: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(storage::normalize_root_path)
        .filter(|line| !line.is_empty())
        .collect();
    storage::dedupe_roots(&roots)
}

/// Число в строке «Найдено N файлов»: без клиентских фильтров — точный total
/// движка (без обрезки limit), с фильтрами — число после фильтрации.
fn reported_found_count(total: usize, narrowed_hits: Option<usize>) -> usize {
    narrowed_hits.unwrap_or(total)
}

/// Короткое имя файла для строки статуса (полный путь не влезает).
fn short_name(path: &str) -> String {
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string());
    if name.chars().count() <= 48 {
        return name;
    }
    let cut: String = name.chars().take(45).collect();
    format!("{cut}…")
}

/// Текущее время в epoch-мс (для фильтров по дате изменения).
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Человекочитаемый возраст по epoch-мс (`saved_at_ms`).
fn human_age(ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    if ms <= 0 {
        return "неизвестно".to_string();
    }
    let delta = (now - ms).max(0) / 1000;
    match delta {
        0..=59 => "только что".to_string(),
        60..=3599 => format!("{} мин назад", delta / 60),
        3600..=86_399 => format!("{} ч назад", delta / 3600),
        _ => format!("{} дн назад", delta / 86_400),
    }
}

/// Ставит глобальный хук клавиатуры и создаёт иконку в трее.
fn setup_hotkeys_and_tray(cc: &eframe::CreationContext<'_>) -> TraySetup {
    #[cfg(not(windows))]
    let (tx, rx) = std::sync::mpsc::channel::<Signal>();
    #[cfg(windows)]
    let _ = cc;
    #[cfg(not(windows))]
    {
        let _ = cc;
        rdev_hook::spawn(tx);
    }

    // Трей-иконка и меню.
    let menu = tray_icon::menu::Menu::new();
    let search_item = tray_icon::menu::MenuItem::new("Поиск (Ctrl-Ctrl)", true, None);
    let reload_item = tray_icon::menu::MenuItem::new("Обновить индекс", true, None);
    let settings_item = tray_icon::menu::MenuItem::new("Настройки…", true, None);
    let quit_item = tray_icon::menu::MenuItem::new("Выход", true, None);
    let _ = menu.append_items(&[&search_item, &reload_item, &settings_item, &quit_item]);

    let tray = match make_tray_icon() {
        Ok(icon) => tray_icon::TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Поисковик — поиск по файлам")
            .with_icon(icon)
            .build()
            .ok(),
        Err(_) => None,
    };

    TraySetup {
        #[cfg(not(windows))]
        hotkey_rx: rx,
        tray,
        menu_search: Some(search_item.id().clone()),
        menu_reload: Some(reload_item.id().clone()),
        menu_settings: Some(settings_item.id().clone()),
        menu_quit: Some(quit_item.id().clone()),
    }
}

/// Блокирующий низкоуровневый хук клавиатуры (Windows): перехваченные нажатия
/// не доходят до активного приложения.
#[cfg(windows)]
mod blocking_hook {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};

    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LCONTROL, VK_RCONTROL};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, FindWindowW, GetMessageW, KBDLLHOOKSTRUCT, MSG, SW_HIDE,
        SW_SHOW, SetForegroundWindow, SetWindowsHookExW, ShowWindow, TranslateMessage,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    use poiskovik::hotkeys::{Detector, Key};

    static STATE: OnceLock<Mutex<Detector>> = OnceLock::new();
    static OS_VISIBLE: AtomicBool = AtomicBool::new(true);
    /// После показа окна (трей/хоткей) нужно вернуть фокус в поле поиска.
    static FOCUS_PENDING: AtomicBool = AtomicBool::new(false);

    pub fn spawn() {
        let _ = STATE.set(Mutex::new(Detector::new()));
        std::thread::spawn(|| {
            // SAFETY: ставим глобальный low-level хук и крутим цикл сообщений в этом же
            // потоке; hook и callback живут до конца потока.
            unsafe {
                let hook =
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), std::ptr::null_mut(), 0);
                if hook.is_null() {
                    eprintln!("не удалось установить блокирующий хук клавиатуры");
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                loop {
                    let result = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                    if result <= 0 {
                        eprintln!("hook message loop ended: {result}");
                        break;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                UnhookWindowsHookEx(hook);
            }
        });
    }

    /// Переключает видимость окна на уровне ОС (работает и для скрытого окна).
    pub fn toggle_os_window() -> bool {
        // SAFETY: FindWindowW только читает строку.
        let hwnd = unsafe { find_window() };
        if hwnd.is_null() {
            // Окно ещё не создано — состояние не трогаем, иначе первый хоткей
            // «перевернёт» его и окно появится скрытым.
            return false;
        }
        let visible = !OS_VISIBLE.load(Ordering::SeqCst);
        OS_VISIBLE.store(visible, Ordering::SeqCst);
        if visible {
            FOCUS_PENDING.store(true, Ordering::SeqCst);
        }
        // SAFETY: ShowWindow меняет видимость переданного окна.
        unsafe {
            ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
            if visible {
                SetForegroundWindow(hwnd);
            }
        }
        visible
    }

    /// Принудительно показать главное окно (пункт трея «Поиск» / повторный запуск)
    /// и запросить фокус в поле поиска.
    pub fn force_show_window() -> bool {
        // SAFETY: FindWindowW только читает строку заголовка.
        let hwnd = unsafe { find_window() };
        if hwnd.is_null() {
            return false;
        }
        OS_VISIBLE.store(true, Ordering::SeqCst);
        FOCUS_PENDING.store(true, Ordering::SeqCst);
        // SAFETY: ShowWindow/SetForegroundWindow работают с найденным главным окном.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
        true
    }

    /// Забирает флаг необходимости сфокусировать поле поиска после показа окна.
    pub fn take_focus_request() -> bool {
        FOCUS_PENDING.swap(false, Ordering::SeqCst)
    }

    /// Показать и поднять на передний план уже открытое окно при повторном
    /// запуске программы (второй экземпляр не создаётся).
    pub fn show_existing_window() {
        let _ = force_show_window();
    }

    /// Гарантированно скрывает окно (Esc), не переключая видимость.
    pub fn hide_os_window() {
        // SAFETY: FindWindowW только читает строку.
        let hwnd = unsafe { find_window() };
        if hwnd.is_null() {
            return;
        }
        OS_VISIBLE.store(false, Ordering::SeqCst);
        FOCUS_PENDING.store(false, Ordering::SeqCst);
        // SAFETY: ShowWindow меняет видимость переданного окна.
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
    }

    /// Дескриптор окна поиска: активное окно своего процесса, иначе — по заголовку.
    ///
    /// SAFETY: вызывающий должен гарантировать, что `FindWindowW` безопасен —
    /// строка заголовка живёт в этой функции и нуль-терминирована.
    unsafe fn find_window() -> windows_sys::Win32::Foundation::HWND {
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        // Сначала ищем именно главное окно по заголовку: при открытом меню трея
        // foreground-окно может принадлежать нашему процессу, но быть попапом меню,
        // и переключение видимости попапа не покажет/не скроет главное окно.
        let title: Vec<u16> = format!("{}\0", super::WINDOW_TITLE)
            .encode_utf16()
            .collect();
        let by_title = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if !by_title.is_null() {
            return by_title;
        }
        let foreground = unsafe { GetForegroundWindow() };
        if !foreground.is_null() {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(foreground, &mut pid) };
            if pid == unsafe { GetCurrentProcessId() } {
                return foreground;
            }
        }
        std::ptr::null_mut()
    }

    fn call_next(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: передаём хук дальше по цепочке; аргументы получены от системы.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code < 0 {
            return call_next(code, wparam, lparam);
        }
        let Some(state) = STATE.get() else {
            return call_next(code, wparam, lparam);
        };
        // SAFETY: lparam — указатель на KBDLLHOOKSTRUCT, валидный во время вызова хука.
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let msg = wparam as u32;
        let vk = kb.vkCode as u16;
        let key = match vk {
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Some(Key::Ctrl),
            _ => None,
        };
        let Some(key) = key else {
            // Любая другая клавиша между двумя Ctrl — это шорткат (Ctrl+C, Ctrl+V),
            // а не двойной Ctrl: сбрасываем пару, иначе окно «перескакивает».
            if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN)
                && let Ok(mut detector) = state.lock()
            {
                detector.reset();
            }
            return call_next(code, wparam, lparam);
        };
        let mut detector = match state.lock() {
            Ok(g) => g,
            Err(_) => return call_next(code, wparam, lparam),
        };
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            if detector.key_down(key) {
                drop(detector);
                toggle_os_window();
                return 1;
            }
        } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
            detector.key_up(key);
        }
        drop(detector);
        call_next(code, wparam, lparam)
    }
}

/// Глобальный хоткей на Linux/macOS через `rdev` (без блокировки: нажатия доходят
/// до активного приложения). На Linux работает под X11; Wayland-сессии требуют
/// разрешения композитора, поэтому остаётся пункт меню трея.
#[cfg(not(windows))]
mod rdev_hook {
    use std::sync::mpsc::Sender;

    use rdev::{Event, EventType, Key as RdevKey};

    use poiskovik::hotkeys::{Detector, Key};

    use super::Signal;

    pub fn spawn(tx: Sender<Signal>) {
        std::thread::spawn(move || {
            let mut detector = Detector::new();
            let callback = move |event: Event| {
                let (key, pressed) = match event.event_type {
                    EventType::KeyPress(k) => (k, true),
                    EventType::KeyRelease(k) => (k, false),
                    _ => return,
                };
                let key = match key {
                    RdevKey::ControlLeft | RdevKey::ControlRight => Key::Ctrl,
                    _ => return,
                };
                if pressed {
                    if detector.key_down(key) {
                        let _ = tx.send(Signal::Toggle);
                    }
                } else {
                    detector.key_up(key);
                }
            };
            // `listen` блокирует поток до завершения процесса.
            if let Err(err) = rdev::listen(callback) {
                eprintln!("глобальные хоткеи недоступны (rdev): {err:?}");
            }
        });
    }
}

/// Простая иконка 32×32 (синий круг) — чтобы не тащить бинарный ресурс.
/// Иконка приложения (256×256 RGBA, сгенерирована из `assets/icon.png`).
const APP_ICON_RGBA: &[u8] = include_bytes!("../../assets/icon_rgba.bin");
const APP_ICON_SIZE: u32 = 256;

fn app_icon_data() -> egui::IconData {
    egui::IconData {
        rgba: APP_ICON_RGBA.to_vec(),
        width: APP_ICON_SIZE,
        height: APP_ICON_SIZE,
    }
}

fn make_tray_icon() -> Result<tray_icon::Icon, tray_icon::BadIcon> {
    tray_icon::Icon::from_rgba(APP_ICON_RGBA.to_vec(), APP_ICON_SIZE, APP_ICON_SIZE)
}

/// Чёткий векторный значок приложения для шапки (не зависит от DPI и не мылится
/// при уменьшении растровой иконки): тёмно-синий скруглённый квадрат со светлым
/// бирюзовым контуром, светлый лист документа и яркая бирюзово-голубая лупа.
fn draw_app_icon(painter: &egui::Painter, rect: egui::Rect) {
    use egui::{Color32, Pos2, Shape, Stroke};

    let s = rect.width().min(rect.height());
    let origin = rect.min;
    let p = |x: f32, y: f32| -> Pos2 { origin + egui::vec2(x * s, y * s) };
    let px = |v: f32| v * s;

    // Сдержанная тёмно-синяя скруглённая плашка с мягким стальным контуром.
    let rounding = egui::Rounding::same(s * 0.22);
    painter.rect_filled(rect, rounding, Color32::from_rgb(32, 56, 90));
    painter.rect_stroke(
        rect.shrink(px(0.015)),
        egui::Rounding::same(s * 0.205),
        Stroke::new(px(0.05).max(1.3), Color32::from_rgb(203, 213, 225)),
    );

    // Мягкий белый лист документа со сгибом.
    let sheet = vec![
        p(0.23, 0.17),
        p(0.45, 0.17),
        p(0.61, 0.33),
        p(0.61, 0.83),
        p(0.23, 0.83),
    ];
    painter.add(Shape::convex_polygon(
        sheet,
        Color32::from_rgb(248, 250, 252),
        Stroke::new(px(0.032).max(0.7), Color32::from_rgb(203, 213, 225)),
    ));
    painter.add(Shape::convex_polygon(
        vec![p(0.45, 0.17), p(0.61, 0.33), p(0.45, 0.33)],
        Color32::from_rgb(226, 232, 240),
        Stroke::new(px(0.028).max(0.6), Color32::from_rgb(203, 213, 225)),
    ));

    // Спокойные серо-стальные строки на листе.
    let line_stroke = Stroke::new(px(0.055).max(1.1), Color32::from_rgb(182, 196, 214));
    for (y, x1) in [(0.39, 0.43), (0.50, 0.40), (0.61, 0.43)] {
        painter.line_segment([p(0.29, y), p(x1, y)], line_stroke);
    }

    // Ручка лупы: тёмно-синяя со стальным оттенком, без неона.
    let center = p(0.61, 0.55);
    let radius = px(0.20);
    let dir = std::f32::consts::FRAC_1_SQRT_2;
    let start = center + egui::vec2(radius * dir * 0.72, radius * dir * 0.72);
    let end = center + egui::vec2(px(0.295), px(0.295));
    let outline = Color32::from_rgb(30, 41, 59);
    let steel_navy = Color32::from_rgb(71, 93, 124);
    let outline_w = px(0.15).max(2.8);
    let handle_w = px(0.095).max(1.8);
    painter.line_segment([start, end], Stroke::new(outline_w, outline));
    painter.circle_filled(start, outline_w * 0.5, outline);
    painter.circle_filled(end, outline_w * 0.5, outline);
    painter.line_segment([start, end], Stroke::new(handle_w, steel_navy));
    painter.circle_filled(start, handle_w * 0.5, steel_navy);
    painter.circle_filled(end, handle_w * 0.5, steel_navy);

    // Классическая сине-стальная линза и серебристый ободок.
    painter.circle_filled(
        center,
        radius,
        Color32::from_rgba_unmultiplied(74, 127, 183, 120),
    );
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(px(0.105).max(2.0), Color32::from_rgb(148, 163, 184)),
    );
    let mut arc = Vec::with_capacity(17);
    for i in 0..=16 {
        let angle = 3.49 + (i as f32 / 16.0) * 1.10; // ~200°..263°
        arc.push(center + egui::vec2(angle.cos() * radius, angle.sin() * radius));
    }
    painter.add(Shape::line(
        arc,
        Stroke::new(px(0.038).max(0.7), Color32::from_rgb(226, 232, 240)),
    ));
}

/// Подбирает системный шрифт с кириллицей (Windows/иначе — по возможности).
/// Цвета светлой темы (по макету).
/// Цвет заголовка «Поисковик» в шапке: тёмно-графитовый на светлой панели,
/// почти белый на тёмной панели/тёмной теме (высокий контраст).
const C_TITLE_ON_LIGHT: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
const C_TITLE_ON_DARK: egui::Color32 = egui::Color32::from_rgb(248, 250, 252);

fn title_color_for(dark: bool) -> egui::Color32 {
    if dark {
        C_TITLE_ON_DARK
    } else {
        C_TITLE_ON_LIGHT
    }
}

fn c_title() -> egui::Color32 {
    title_color_for(is_dark())
}

const C_BG: egui::Color32 = egui::Color32::from_rgb(248, 250, 252);
const C_WINDOW: egui::Color32 = egui::Color32::from_rgb(255, 255, 255);
const C_BORDER: egui::Color32 = egui::Color32::from_rgb(226, 232, 240);
const C_TEXT: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
const C_MUTED: egui::Color32 = egui::Color32::from_rgb(100, 116, 139);
/// Спокойный сине-стальной акцент (активная вкладка, ссылки).
const C_ACCENT: egui::Color32 = egui::Color32::from_rgb(30, 64, 175);
/// Активная вкладка «Все»: нежно-голубая плашка #EFF6FF.
const C_CHIP_ACTIVE_BG: egui::Color32 = egui::Color32::from_rgb(239, 246, 255);
/// Мягкая подсветка выбранной карточки (не спорит с активной вкладкой).
const C_SELECTED: egui::Color32 = egui::Color32::from_rgb(241, 245, 249);
/// Мягкая песочно-жёлтая подсветка совпадений #FEF08A.
const C_HIGHLIGHT: egui::Color32 = egui::Color32::from_rgb(254, 240, 138);
/// Приглушённый зелёный индикатор сети.
const C_ONLINE: egui::Color32 = egui::Color32::from_rgb(74, 124, 94);
/// Естественные приглушённые цвета бейджей типов файлов.
const C_PDF: egui::Color32 = egui::Color32::from_rgb(180, 83, 75);
const C_XLS: egui::Color32 = egui::Color32::from_rgb(79, 138, 107);
const C_DOC: egui::Color32 = egui::Color32::from_rgb(74, 111, 165);

/// Активная тема приложения (переключается кнопкой в шапке).
static DARK_THEME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn is_dark() -> bool {
    DARK_THEME.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_dark(dark: bool) {
    DARK_THEME.store(dark, std::sync::atomic::Ordering::Relaxed);
}

fn c_bg() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(15, 23, 42)
    } else {
        C_BG
    }
}
fn c_window() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(30, 41, 59)
    } else {
        C_WINDOW
    }
}
fn c_border() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(51, 65, 85)
    } else {
        C_BORDER
    }
}
fn c_text() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(226, 232, 240)
    } else {
        C_TEXT
    }
}
fn c_muted() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(148, 163, 184)
    } else {
        C_MUTED
    }
}
fn c_accent() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(96, 165, 250)
    } else {
        C_ACCENT
    }
}
fn c_chip_active_bg() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(30, 58, 95)
    } else {
        C_CHIP_ACTIVE_BG
    }
}
fn c_selected() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(29, 43, 69)
    } else {
        C_SELECTED
    }
}
fn c_hover() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(51, 65, 85)
    } else {
        egui::Color32::from_rgb(241, 245, 249)
    }
}
fn c_highlight() -> egui::Color32 {
    C_HIGHLIGHT
}
fn c_green() -> egui::Color32 {
    C_ONLINE
}
fn c_online() -> egui::Color32 {
    C_ONLINE
}
fn c_chip_active_border() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(59, 130, 246)
    } else {
        egui::Color32::from_rgb(191, 219, 254)
    }
}
fn c_neutral_text() -> egui::Color32 {
    if is_dark() {
        c_text()
    } else {
        egui::Color32::from_rgb(71, 85, 105)
    }
}
fn c_pdf() -> egui::Color32 {
    C_PDF
}
fn c_xls() -> egui::Color32 {
    C_XLS
}
fn c_doc() -> egui::Color32 {
    C_DOC
}

/// Фон панели с заданной прозрачностью (стеклянный эффект) под текущую тему.
fn panel_fill(alpha: u8) -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgba_unmultiplied(30, 41, 59, alpha)
    } else {
        egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha)
    }
}

/// Устанавливает светлую или тёмную тему с мягкими скруглениями.
fn install_theme(ctx: &egui::Context, dark: bool) {
    set_dark(dark);
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = c_bg();
    v.window_fill = c_window();
    v.extreme_bg_color = c_window();
    v.faint_bg_color = c_bg();
    v.override_text_color = Some(c_text());
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.bg_fill = c_window();
        w.weak_bg_fill = c_window();
        w.fg_stroke = egui::Stroke::new(1.0_f32, c_text());
        w.rounding = egui::Rounding::same(10.0);
    }
    v.widgets.hovered.weak_bg_fill = c_hover();
    v.widgets.active.weak_bg_fill = if dark {
        egui::Color32::from_rgb(71, 85, 105)
    } else {
        egui::Color32::from_rgb(226, 232, 240)
    };
    v.selection.bg_fill = c_chip_active_bg();
    v.window_rounding = egui::Rounding::same(16.0);
    ctx.set_visuals(v);
}

fn install_fonts(ctx: &egui::Context) {
    let candidates = [
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    let mut fonts = egui::FontDefinitions::default();
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let name = "system-cyrillic".to_owned();
            fonts
                .font_data
                .insert(name.clone(), egui::FontData::from_owned(bytes));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, name.clone());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push(name);
            break;
        }
    }
    ctx.set_fonts(fonts);
}

/// Рендерит сниппет: подсветка берётся из байтового диапазона `highlight`, а не
/// из литеральных `<b>` в тексте документа (они показываются как есть).
/// Процентное кодирование для параметра URL (оставляет только неразрешённые символы).
fn url_encode_component(value: &str) -> String {
    let mut out = String::new();
    for b in value.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Рисует иконку лупы (в системном шрифте нет эмодзи-глифа).
fn draw_magnifier(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
    let color = egui::Color32::from_rgb(148, 163, 184);
    let center = rect.center() + egui::vec2(-1.5, -1.5);
    ui.painter()
        .circle_stroke(center, 6.0, egui::Stroke::new(1.7_f32, color));
    ui.painter().line_segment(
        [center + egui::vec2(4.4, 4.4), center + egui::vec2(8.5, 8.5)],
        egui::Stroke::new(1.9_f32, color),
    );
}

/// Иконка пункта меню в шапке.
#[derive(Clone, Copy)]
enum MenuIcon {
    Globe,
    Gear,
}

/// Пункт меню с векторной иконкой: вся область (иконка + текст) кликабельна.
fn menu_item(ui: &mut egui::Ui, icon: MenuIcon, text: &str) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), c_text());
    let icon_w = 14.0;
    let gap = 4.0;
    let pad_x = 6.0;
    let w = pad_x * 2.0 + icon_w + gap + galley.size().x;
    let h = (galley.size().y + 12.0).max(26.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(8.0), c_hover());
    }
    let cy = rect.center().y;
    let icon_center = egui::pos2(rect.left() + pad_x + icon_w / 2.0, cy);
    let p = ui.painter();
    match icon {
        MenuIcon::Globe => draw_globe_at(p, icon_center),
        MenuIcon::Gear => draw_gear_at(p, icon_center),
    }
    p.galley(
        egui::pos2(
            rect.left() + pad_x + icon_w + gap,
            cy - galley.size().y / 2.0,
        ),
        galley,
        c_text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Глобус: окружность с меридианом и экватором.
fn draw_globe_at(p: &egui::Painter, c: egui::Pos2) {
    let stroke = egui::Stroke::new(1.2_f32, c_muted());
    p.circle_stroke(c, 5.8, stroke);
    p.line_segment(
        [egui::pos2(c.x, c.y - 5.8), egui::pos2(c.x, c.y + 5.8)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(c.x - 5.8, c.y), egui::pos2(c.x + 5.8, c.y)],
        stroke,
    );
    p.add(egui::Shape::line(
        (0..=16)
            .map(|i| {
                let a = std::f32::consts::TAU * i as f32 / 16.0;
                egui::pos2(c.x + 3.2 * a.sin(), c.y - 5.8 * a.cos())
            })
            .collect(),
        stroke,
    ));
}

/// Шестерёнка: окружность с зубцами.
fn draw_gear_at(p: &egui::Painter, c: egui::Pos2) {
    let stroke = egui::Stroke::new(1.2_f32, c_muted());
    p.circle_stroke(c, 4.6, stroke);
    p.circle_stroke(c, 1.6, stroke);
    for i in 0..8 {
        let a = std::f32::consts::TAU * i as f32 / 8.0;
        let (s, co) = a.sin_cos();
        p.line_segment(
            [
                egui::pos2(c.x + 5.4 * co, c.y + 5.4 * s),
                egui::pos2(c.x + 6.8 * co, c.y + 6.8 * s),
            ],
            stroke,
        );
    }
}

/// Солнце (светлая тема) или месяц (тёмная).
fn draw_theme_at(p: &egui::Painter, c: egui::Pos2, dark: bool) {
    let color = c_muted();
    let stroke = egui::Stroke::new(1.2_f32, color);
    if dark {
        // Месяц: дуга + смещённая дуга внутри.
        p.circle_stroke(c, 5.6, stroke);
        p.circle_filled(c + egui::vec2(2.4, -1.6), 4.4, c_window());
    } else {
        p.circle_stroke(c, 3.4, stroke);
        for i in 0..8 {
            let a = std::f32::consts::TAU * i as f32 / 8.0;
            let (s, co) = a.sin_cos();
            p.line_segment(
                [
                    egui::pos2(c.x + 5.2 * co, c.y + 5.2 * s),
                    egui::pos2(c.x + 7.0 * co, c.y + 7.0 * s),
                ],
                stroke,
            );
        }
    }
}

/// Пара стрелок ↑↓ для подсказки клавиш (глифов в шрифте нет — рисуем).
fn draw_arrows(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(13.0, 12.0), egui::Sense::hover());
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.2_f32, c_muted());
    let c = rect.center();
    let (x1, x2) = (c.x - 3.0, c.x + 3.0);
    // ↑
    p.line_segment(
        [egui::pos2(x1, c.y + 3.2), egui::pos2(x1, c.y - 3.2)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x1, c.y - 3.2), egui::pos2(x1 - 2.0, c.y - 1.0)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x1, c.y - 3.2), egui::pos2(x1 + 2.0, c.y - 1.0)],
        stroke,
    );
    // ↓
    p.line_segment(
        [egui::pos2(x2, c.y - 3.2), egui::pos2(x2, c.y + 3.2)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x2, c.y + 3.2), egui::pos2(x2 - 2.0, c.y + 1.0)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x2, c.y + 3.2), egui::pos2(x2 + 2.0, c.y + 1.0)],
        stroke,
    );
}

/// Пункт меню в шапке — плоский текст с мягким hover; кликабельна вся строка.
fn menu_text(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), c_text());
    let pad_x = 8.0;
    let size = egui::vec2(
        galley.size().x + pad_x * 2.0,
        (galley.size().y + 12.0).max(26.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(10.0), c_hover());
    }
    ui.painter().galley(
        egui::pos2(rect.left() + pad_x, rect.center().y - galley.size().y / 2.0),
        galley,
        c_text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Кнопка-фильтр (чип): активная — нежно-голубая #EFF6FF с текстом #1E40AF,
/// нейтральные — белые с мягкой обводкой; скругление 10px.
fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    let (fill, color, border) = if active {
        (c_chip_active_bg(), c_accent(), c_chip_active_border())
    } else {
        (c_window(), c_neutral_text(), c_border())
    };
    let label = egui::RichText::new(text).color(color).size(12.5);
    let label = if active { label.strong() } else { label };
    egui::Frame::none()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(12.0, 6.0))
        .show(ui, |ui| ui.label(label))
        .response
        .interact(egui::Sense::click())
}

/// Заголовок логического блока настроек («Системные», «Настройки поиска»).
fn settings_section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    ui.label(
        egui::RichText::new(title)
            .size(14.5)
            .strong()
            .color(c_text()),
    );
    ui.add_space(4.0);
}

/// Кнопка «Назад» для панели настроек.
fn back_button(ui: &mut egui::Ui) -> egui::Response {
    egui::Frame::none()
        .fill(c_window())
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(8.0))
        .inner_margin(egui::Margin::symmetric(10.0, 5.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                draw_left_arrow(ui);
                ui.add_space(3.0);
                ui.label(egui::RichText::new("Назад").color(c_text()).size(12.5));
            });
        })
        .response
        .interact(egui::Sense::click())
}

/// Стрелка ← (в шрифте нет — рисуем).
fn draw_left_arrow(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
    let c = rect.center();
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.3_f32, c_text());
    p.line_segment(
        [egui::pos2(c.x + 3.4, c.y), egui::pos2(c.x - 3.4, c.y)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(c.x - 3.4, c.y), egui::pos2(c.x - 1.0, c.y - 2.4)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(c.x - 3.4, c.y), egui::pos2(c.x - 1.0, c.y + 2.4)],
        stroke,
    );
}

/// Клавиша `Esc` в поле поиска: мягкая скруглённая плашка.
fn esc_badge(ui: &mut egui::Ui) -> egui::Response {
    let fill = if is_dark() {
        egui::Color32::from_rgb(30, 41, 59)
    } else {
        egui::Color32::from_rgb(248, 250, 252)
    };
    egui::Frame::none()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(7.0))
        .inner_margin(egui::Margin::symmetric(7.0, 3.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new("Esc").color(c_muted()).size(10.5))
        })
        .response
}

/// Кнопка-пилюля (обновление индекса): белая с обводкой.
fn pill_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    egui::Frame::none()
        .fill(c_window())
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(12.0, 6.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(c_text()).size(12.5))
        })
        .response
        .interact(egui::Sense::click())
}

/// Подпись контекста фрагмента по типу файла (как в макете: Лист/Раздел/Строка).
fn snippet_kind(name: &str, category: Category) -> &'static str {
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
            "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" => "Лист",
            "pdf" | "doc" | "docx" | "odt" | "rtf" | "ppt" | "pptx" | "odp" => "Раздел",
            _ => "Строка",
        },
    }
}

/// Строка сниппета содержимого с подсветкой всех вхождений запроса.
fn snippet_line(row: &RowData, query: &str) -> Option<egui::text::LayoutJob> {
    let (a, b) = row.highlight?;
    if a > b || b > row.snippet.len() {
        return None;
    }
    if !row.snippet.is_char_boundary(a) || !row.snippet.is_char_boundary(b) {
        return None;
    }
    let fmt = egui::TextFormat {
        color: if is_dark() {
            c_muted()
        } else {
            egui::Color32::from_rgb(71, 85, 105)
        },
        font_id: egui::FontId::proportional(12.5),
        ..Default::default()
    };
    let hi = egui::TextFormat {
        background: c_highlight(),
        color: egui::Color32::from_rgb(30, 41, 59),
        font_id: egui::FontId::proportional(12.5),
        ..Default::default()
    };
    // Показываем ~70 символов до вхождения и ~80 после него.
    let start = tail_start(&row.snippet[..a], 70);
    let end = b + head_end(&row.snippet[b..], 80);
    let mut job = egui::text::LayoutJob::default();
    job.append(&format!("{}: ", row.kind), 0.0, fmt.clone());
    push_highlighted(&mut job, &row.snippet[start..end], query, &fmt, &hi);
    Some(job)
}

/// Начало последних `n` символов строки (по границе UTF-8).
fn tail_start(text: &str, n: usize) -> usize {
    let mut start = text.len();
    for (i, _) in text.char_indices().rev().take(n) {
        start = i;
    }
    start
}

/// Конец первых `n` символов строки (по границе UTF-8).
fn head_end(text: &str, n: usize) -> usize {
    text.char_indices()
        .nth(n)
        .map(|(i, _)| i)
        .unwrap_or(text.len())
}

/// Добавляет текст в job, подсвечивая все вхождения запроса (без учёта регистра).
fn push_highlighted(
    job: &mut egui::text::LayoutJob,
    text: &str,
    query: &str,
    base: &egui::TextFormat,
    hi: &egui::TextFormat,
) {
    let q = query.trim().to_lowercase();
    let lower = text.to_lowercase();
    if q.is_empty() || lower.len() != text.len() {
        job.append(text, 0.0, base.clone());
        return;
    }
    let mut pos = 0usize;
    while let Some(found) = lower[pos..].find(&q) {
        let start = pos + found;
        let end = start + q.len();
        if start > pos {
            job.append(&text[pos..start], 0.0, base.clone());
        }
        job.append(&text[start..end], 0.0, hi.clone());
        pos = end;
    }
    if pos < text.len() {
        job.append(&text[pos..], 0.0, base.clone());
    }
}

/// Данные строки результата для отрисовки.
struct RowData {
    dir: String,
    name: String,
    path: String,
    size: u64,
    mtime: i64,
    copies: usize,
    versions: usize,
    thread: usize,
    /// Текст сниппета из содержимого и диапазон подсветки.
    snippet: String,
    highlight: Option<(usize, usize)>,
    /// Подпись контекста фрагмента: Лист/Раздел/Строка/Задача.
    kind: &'static str,
    /// Готовая подсветка заголовка и сниппета (строится один раз на результат).
    title_job: egui::text::LayoutJob,
    snippet_job: Option<egui::text::LayoutJob>,
}

/// Собирает строки результатов и их подсветку (один раз при смене hits/запроса).
fn build_rows(hits: &[SearchHit], query: &str) -> Vec<RowData> {
    hits.iter()
        .take(60)
        .map(|h| {
            let mut row = RowData {
                dir: h
                    .path
                    .rsplit_once(['\\', '/'])
                    .map(|(d, _)| d.to_string())
                    .unwrap_or_default(),
                name: h.file_name.clone(),
                path: h.path.clone(),
                size: h.size,
                mtime: h.mtime_ms,
                copies: h.copies,
                versions: h.versions,
                thread: h.thread,
                snippet: h.snippet_plain.clone(),
                highlight: h.snippet_highlight,
                kind: snippet_kind(&h.file_name, h.category),
                title_job: highlighted_job(&h.title, query),
                snippet_job: None,
            };
            row.snippet_job = snippet_line(&row, query);
            row
        })
        .collect()
}

/// Цветной значок типа файла (PDF/XLS/DOC/TXT и т. п.).
fn file_badge(ui: &mut egui::Ui, name: &str) {
    let (color, label) = badge_style(name);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, egui::Rounding::same(10.0), color);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(9.5),
        egui::Color32::WHITE,
    );
}

fn badge_style(name: &str) -> (egui::Color32, &'static str) {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => (c_pdf(), "PDF"),
        "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" => (c_xls(), "XLSX"),
        "doc" | "docx" | "odt" | "rtf" => (c_doc(), "DOCX"),
        "txt" | "md" | "markdown" | "tex" => (egui::Color32::from_rgb(100, 116, 139), "TXT"),
        "ppt" | "pptx" | "odp" => (egui::Color32::from_rgb(168, 107, 76), "PPTX"),
        "zip" | "7z" | "rar" => (egui::Color32::from_rgb(154, 123, 80), "ZIP"),
        _ => (egui::Color32::from_rgb(100, 116, 139), "FILE"),
    }
}

#[cfg(windows)]
fn open_url(url: &str) {
    // ShellExecuteW с глаголом «open» — правильный способ отдать URL браузеру по
    // умолчанию. `explorer.exe <url>` на Windows 11 открывает Проводник на «Документах».
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let file: Vec<u16> = format!("{url}\0").encode_utf16().collect();
    // SAFETY: строки с завершающим NUL и живут до конца вызова; остальные параметры null.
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
    if (result as isize) > 32 {
        return;
    }
    // Запасной путь, если ассоциации протокола не сработали.
    let _ = std::process::Command::new("rundll32")
        .arg("url.dll,FileProtocolHandler")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(not(windows))]
fn open_url(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Порт веб-страницы для GUI. 4664 занят оригинальным Google Desktop, поэтому
/// используем 4567 (как в макете); если занят — берём следующий.
const WEB_PORT: u16 = 4567;
/// Сколько портов подряд пробовать, начиная с [`WEB_PORT`].
const WEB_PORT_RANGE: u16 = 10;

fn web_port() -> u16 {
    use std::net::TcpListener;
    for port in WEB_PORT..WEB_PORT + WEB_PORT_RANGE {
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    WEB_PORT
}

/// Отвечает ли на порту именно наш сервер (а не чужой, занявший порт).
fn is_our_server(port: u16) -> bool {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(400)));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response.contains("poiskovik-ok")
}

/// Ищет уже запущенный наш локальный сервер на любом из портов диапазона.
fn find_existing_server() -> Option<u16> {
    // Проверяем порты параллельно: раньше занятый «чужой» порт с медленным
    // ответом задерживал поиск на сотни миллисекунд, хотя наш сервер мог
    // висеть на следующем.
    let ports: Vec<u16> = (WEB_PORT..WEB_PORT + WEB_PORT_RANGE).collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = ports
            .iter()
            .map(|&port| scope.spawn(move || is_our_server(port).then_some(port)))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .min()
    })
}

/// Убеждается, что наш локальный сервер запущен, и возвращает его порт.
///
/// Для GUI сервер поднимается в фоновом потоке этого же процесса: отдельная
/// копия `poiskovik.exe --serve` больше не остаётся работать после закрытия окна.
fn ensure_server() -> Option<u16> {
    if let Some(port) = find_existing_server() {
        return Some(port);
    }
    let token = std::env::var("GDESKTOP_SERVE_TOKEN").ok();
    let dir = storage::index_dir();
    match poiskovik::web::start_in_background(WEB_PORT, WEB_PORT_RANGE, token, &dir) {
        Ok(port) => Some(port),
        Err(e) => {
            eprintln!("serve: {e}");
            None
        }
    }
}

/// Запускает сервер отдельным процессом (`--serve`). Нужен только для режима
/// `--open-browser`, когда GUI-процесса нет и текущий процесс сразу завершается.
fn ensure_server_detached() -> Option<u16> {
    if let Some(port) = find_existing_server() {
        return Some(port);
    }
    let port = web_port();
    let exe = std::env::current_exe().ok()?;
    let index_dir = storage::index_dir();
    let mut serve_cmd = std::process::Command::new(exe);
    serve_cmd
        .arg("--serve")
        .arg("--port")
        .arg(port.to_string())
        .env("GDESKTOP_INDEX_DIR", &index_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        // Без отдельного консольного окна при фоновом сервере.
        use std::os::windows::process::CommandExt;
        serve_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let spawned = serve_cmd.spawn().is_ok();
    if !spawned {
        return None;
    }
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(150));
        if is_our_server(port) {
            return Some(port);
        }
    }
    None
}

fn open_path(path: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// Глагол оболочки Windows (`openas` — «Открыть с помощью», `properties` — свойства).
#[cfg(windows)]
fn shell_verb(verb: &str, target: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let verb: Vec<u16> = format!("{verb}\0").encode_utf16().collect();
    let file: Vec<u16> = format!("{target}\0").encode_utf16().collect();
    // SAFETY: строки с завершающим NUL живут до конца вызова, остальные параметры null.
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
}

/// «Открыть с помощью…» — системный диалог выбора программы.
fn open_with(path: &str) {
    #[cfg(windows)]
    {
        if !shell_verb("openas", path) {
            shell_verb("open", path);
        }
    }
    #[cfg(not(windows))]
    open_path(path);
}

/// «Свойства» — системное окно свойств файла.
fn show_properties(path: &str) {
    #[cfg(windows)]
    {
        let _ = shell_verb("properties", path);
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

/// «Показать в папке» — Проводник с выделенным файлом.
fn reveal_in_folder(path: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Важно передать ровно `/select,"путь"`: при обычном arg() Command ставит
        // кавычки вокруг всего аргумента и Проводник открывает «Документы».
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{path}\""))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = std::path::Path::new(path).parent() {
            open_path(&dir.to_string_lossy());
        }
    }
}

/// Пункты меню результата: те же команды, что в контекстном меню Проводника.
fn hit_actions(ui: &mut egui::Ui, path: &str, open_selected: &mut Option<String>) {
    if ui.button("Открыть").clicked() {
        *open_selected = Some(path.to_string());
        ui.close_menu();
    }
    if ui.button("Открыть с помощью…").clicked() {
        open_with(path);
        ui.close_menu();
    }
    if ui.button("Показать в папке").clicked() {
        reveal_in_folder(path);
        ui.close_menu();
    }
    if ui.button("Копировать путь").clicked() {
        ui.ctx().copy_text(path.to_string());
        ui.close_menu();
    }
    if ui.button("Свойства").clicked() {
        show_properties(path);
        ui.close_menu();
    }
}

/// Синхронизирует автозапуск при старте установленной/портативной копии.
///
/// Пропускаем тестовые/упаковочные запуски (`GDESKTOP_INDEX_DIR`, `target`,
/// `dist`), чтобы не прописать в `HKCU\...\Run` временную копию.
#[cfg(windows)]
fn sync_autostart_on_startup(enabled: bool) {
    if std::env::var_os("GDESKTOP_INDEX_DIR").is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let lower = exe.to_string_lossy().to_ascii_lowercase();
    if lower.contains("\\target\\") || lower.contains("\\dist\\") {
        return;
    }
    let result = if enabled {
        poiskovik::autostart::enable_for(&exe)
    } else {
        poiskovik::autostart::disable()
    };
    if let Err(e) = result {
        eprintln!("autostart: {e}");
    }
}

#[cfg(not(windows))]
fn sync_autostart_on_startup(_enabled: bool) {}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_pending_update(ctx);
        self.check_wake_resume(ctx);
        self.handle_hotkeys(ctx);
        // Окно показано хоткеем Ctrl-Ctrl из скрытого состояния: фокусируем поле поиска.
        #[cfg(windows)]
        if blocking_hook::take_focus_request() {
            self.show_settings = false;
            self.show_info = false;
            self.focus_query = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        if self.focus_query {
            // Активируем окно и поле поиска после запуска/показа из трея.
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // Esc всегда закрывает окно (в настройках — тоже), как в оригинальном GDS.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.close_window(ctx);
            return;
        }

        // Живой прогресс индексации: обновляем строку статуса и просим перерисовку,
        // пока скан идёт (иначе проценты «замирают»).
        if self.indexing {
            self.refresh_status();
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            // Во время индексации проверяем простой чаще: пользователь вернулся —
            // индексацию надо приостановить.
            if self
                .idle_checked
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(2))
            {
                self.idle_checked = Some(std::time::Instant::now());
                self.check_idle_auto_index();
            }
        } else if self
            .idle_checked
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(30))
        {
            self.idle_checked = Some(std::time::Instant::now());
            self.check_idle_auto_index();
        }

        self.handle_palette_keys(ctx);
        // Debounce ввода: поиск не на каждое нажатие, а через 180 мс тишины.
        if self.pending_search
            && self
                .last_edit
                .is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(180))
        {
            self.run_search();
        }

        // Панель настроек: папки для индексирования.
        if self.show_settings {
            let index_dir = storage::index_dir();
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(panel_fill(250))
                        .stroke(egui::Stroke::new(1.0_f32, c_border()))
                        .rounding(egui::Rounding::same(16.0))
                        .shadow(egui::epaint::Shadow {
                            offset: egui::vec2(0.0, 12.0),
                            blur: 34.0,
                            spread: 0.0,
                            color: egui::Color32::from_black_alpha(46),
                        })
                        .outer_margin(egui::Margin::same(16.0))
                        .inner_margin(egui::Margin::same(18.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            // Карточка настроек занимает всё окно, а не только высоту текста.
                            ui.set_min_height(ui.available_height());
                            ui.horizontal(|ui| {
                                if back_button(ui).clicked() {
                                    self.show_settings = false;
                                    self.edit_roots = false;
                                }
                            });
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new("Настройки")
                                    .size(20.0)
                                    .strong()
                                    .color(c_text()),
                            );
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .id_salt("settings_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                            // ==== Системные ====
                            settings_section(ui, "Системные");
                            let autostart = ui
                                .checkbox(
                                    &mut self.autostart,
                                    "Запускать при входе в Windows (автозапуск)",
                                )
                                .on_hover_text(
                                    "Автоматически запускать Поисковик после входа в систему",
                                );
                            if autostart.changed() {
                                match poiskovik::autostart::set_enabled(self.autostart) {
                                    Ok(()) => {
                                        let mut settings = storage::load_settings(&index_dir);
                                        settings.autostart = self.autostart;
                                        let _ = storage::save_settings(&index_dir, &settings);
                                        self.status = if self.autostart {
                                            "Автозапуск при входе в Windows включён".to_string()
                                        } else {
                                            "Автозапуск при входе в Windows выключен".to_string()
                                        };
                                    }
                                    Err(e) => {
                                        self.autostart = !self.autostart;
                                        self.status =
                                            format!("Не удалось изменить автозапуск: {e}");
                                    }
                                }
                            }
                            let prevent_sleep = ui
                                .checkbox(
                                    &mut self.prevent_sleep,
                                    "Не переходить в спящий режим до окончания индексации",
                                )
                                .on_hover_text(
                                    "Система не уйдёт в сон, пока идёт индексация; экран может гаснуть",
                                );
                            if prevent_sleep.changed() {
                                let mut settings = storage::load_settings(&index_dir);
                                settings.prevent_sleep = self.prevent_sleep;
                                let _ = storage::save_settings(&index_dir, &settings);
                                self.sync_sleep_guard();
                            }
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::hover(),
                                );
                                draw_theme_at(ui.painter(), rect.center(), self.dark);
                                let mut dark = self.dark;
                                if ui.checkbox(&mut dark, "Тёмная тема").changed() {
                                    self.set_theme(ctx, dark);
                                }
                            });

                            ui.add_space(6.0);
                            ui.separator();

                            // ==== Настройки поиска ====
                            settings_section(ui, "Настройки поиска");
                            ui.label(
                                egui::RichText::new(
                                    "Папки для индексирования. Добавьте их кнопкой или впишите по одной в строке:",
                                )
                                .color(c_muted())
                                .size(12.5),
                            );
                            ui.add_space(4.0);

                            // Список выбранных папок с удалением и статусом индекса.
                            let roots = parse_roots(&self.settings_text);
                            let counts = self.folder_counts();
                            if roots.is_empty() {
                                ui.label(egui::RichText::new("Пока ни одной папки.").weak());
                            } else {
                                egui::ScrollArea::vertical()
                                    .max_height(160.0)
                                    .id_salt("roots_list")
                                    .show(ui, |ui| {
                                        for (root, count) in &counts {
                                            ui.horizontal(|ui| {
                                                if ui
                                                    .small_button("X")
                                                    .on_hover_text("Убрать папку")
                                                    .clicked()
                                                {
                                                    // Убираем эту строку из текста настроек.
                                                    let mut kept: Vec<String> = Vec::new();
                                                    let mut removed = false;
                                                    for line in self.settings_text.lines() {
                                                        let parsed = parse_roots(line);
                                                        let same =
                                                            parsed.first().is_some_and(|p| {
                                                                p.eq_ignore_ascii_case(root)
                                                            });
                                                        if same && !removed {
                                                            removed = true;
                                                            continue;
                                                        }
                                                        kept.push(line.to_string());
                                                    }
                                                    self.settings_text = kept.join("\n");
                                                }
                                                let max_w =
                                                    (ui.available_width() - 130.0).max(120.0);
                                                ui.add_sized(
                                                    [max_w, 18.0],
                                                    egui::Label::new(
                                                        egui::RichText::new(root).monospace(),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(root);
                                                // Статус индекса по этой папке.
                                                if *count == 0 {
                                                    ui.label(
                                                        egui::RichText::new("нет в индексе").weak(),
                                                    );
                                                } else {
                                                    ui.label(
                                            egui::RichText::new(format!("{count} документов"))
                                                .color(c_green()),
                                        );
                                                }
                                            });
                                        }
                                    });
                            }

                            ui.horizontal(|ui| {
                                if ui.button("+ Добавить папку…").clicked()
                                    && let Some(folder) = rfd::FileDialog::new()
                                        .set_title("Папка для индексирования")
                                        .pick_folder()
                                {
                                    let path = storage::normalize_root_path(
                                        &folder.display().to_string(),
                                    );
                                    let already = path.is_empty()
                                        || roots
                                            .iter()
                                            .any(|r| storage::root_covers(r, &path));
                                    if !already {
                                        if !self.settings_text.trim().is_empty() {
                                            self.settings_text.push('\n');
                                        }
                                        self.settings_text.push_str(&path);
                                    } else {
                                        self.status =
                                            "Папка уже добавлена или входит в уже добавленную"
                                                .to_string();
                                    }
                                }
                                if ui.button("Изменить список").clicked() {
                                    self.edit_roots = !self.edit_roots;
                                }
                            });

                            if self.edit_roots {
                                egui::ScrollArea::vertical()
                                    .max_height(140.0)
                                    .id_salt("roots_edit")
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::multiline(&mut self.settings_text)
                                                .desired_width(f32::INFINITY)
                                                .desired_rows(8)
                                                .code_editor(),
                                        );
                                    });
                            }

                            ui.add_space(8.0);
                            ui.checkbox(
                                &mut self.auto_index,
                                "Обновлять индекс при простое компьютера (≥ 10 минут)",
                            );
                            let advanced = ui
                                .checkbox(
                                    &mut self.advanced_query,
                                    "Расширенный запрос: И, ИЛИ, НЕ, кавычки, операторы",
                                )
                                .on_hover_text(
                                    "Например: смета И (ГИП ИЛИ СП) -черновик · \
                                     filetype:dwg intitle:\"план 1\" · \
                                     \"кино\" AROUND(3) \"Москва\" · «нестрогая фраза»",
                                );
                            if advanced.changed() {
                                let mut settings = storage::load_settings(&index_dir);
                                settings.advanced_query = self.advanced_query;
                                let _ = storage::save_settings(&index_dir, &settings);
                                self.run_search();
                            }
                            ui.add_space(6.0);
                            ui.separator();
                            // Прогресс индексации: проценты и счётчики файлов.
                            if self.indexing {
                                ui.label("Индексация:");
                                let (fraction, text) = match self.progress.as_ref() {
                                    Some(p) => match p.fraction() {
                                        Some(f) => {
                                            let mut text = format!(
                                                "{} из {} файлов ({}%)",
                                                p.done(),
                                                p.total(),
                                                (f * 100.0).round() as u32
                                            );
                                            let reused = p.reused();
                                            if reused > 0 {
                                                text.push_str(&format!(" · переиспользовано {reused}"));
                                            }
                                            (f, text)
                                        }
                                        None => (
                                            0.0,
                                            match p.discovered() {
                                                0 => "обход папок…".to_string(),
                                                n => format!("обход папок… найдено {n} файлов"),
                                            },
                                        ),
                                    },
                                    None => (0.0, "подготовка…".to_string()),
                                };
                                ui.add(
                                    egui::ProgressBar::new(fraction)
                                        .show_percentage()
                                        .text(text),
                                );
                            }
                            ui.horizontal(|ui| {
                                if self.indexing {
                                    ui.add(egui::Button::new("Индексация…"));
                                } else {
                                    if ui.button("Сохранить и проиндексировать").clicked()
                                    {
                                        let roots: Vec<String> = parse_roots(&self.settings_text);
                                        let mut settings = storage::load_settings(&index_dir);
                                        settings.roots = roots.clone();
                                        settings.auto_index = self.auto_index;
                                        settings.advanced_query = self.advanced_query;
                                        settings.prevent_sleep = self.prevent_sleep;
                                        settings.autostart = self.autostart;
                                        if let Err(e) =
                                            storage::save_settings(&index_dir, &settings)
                                        {
                                            self.status =
                                                format!("Не удалось сохранить настройки: {e}");
                                            return;
                                        }
                                        self.restart_watcher();
                                        if roots.is_empty() {
                                            self.status = "Папки не заданы — индексировать нечего."
                                                .to_string();
                                            return;
                                        }
                                        self.request_index(roots);
                                    }
                                    if ui
                                        .button("▶ Проиндексировать сейчас")
                                        .on_hover_text("Запустить сразу, не дожидаясь простоя")
                                        .clicked()
                                    {
                                        let roots: Vec<String> = parse_roots(&self.settings_text);
                                        let mut settings = storage::load_settings(&index_dir);
                                        settings.roots = roots.clone();
                                        settings.auto_index = self.auto_index;
                                        settings.advanced_query = self.advanced_query;
                                        settings.prevent_sleep = self.prevent_sleep;
                                        settings.autostart = self.autostart;
                                        if let Err(e) =
                                            storage::save_settings(&index_dir, &settings)
                                        {
                                            self.status =
                                                format!("Не удалось сохранить настройки: {e}");
                                            return;
                                        }
                                        self.force_index();
                                    }
                                }
                                if self.indexing {
                                    if ui.button("Остановить индексацию").clicked()
                                    {
                                        self.user_cancel_index();
                                    }
                                } else if ui.button("Отмена").clicked() {
                                    self.show_settings = false;
                                }
                            });
                            ui.add_space(6.0);
                            if ui.button("Подробнее об индексе").clicked() {
                                self.show_settings = false;
                                self.edit_roots = false;
                                self.show_info = true;
                            }
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&self.status).color(c_muted()).size(12.0),
                                )
                                .wrap(),
                            );
                            ui.label(
                                egui::RichText::new(format!("Поисковик {APP_VERSION}"))
                                    .color(c_muted())
                                    .size(11.0),
                            );
                            if let Some(upd) = self.update.clone() {
                                let label = if self.update_downloading {
                                    format!("Загрузка обновления {}…", upd.version)
                                } else {
                                    format!("Скачать обновление {}", upd.version)
                                };
                                if ui
                                    .add_enabled(
                                        !self.update_downloading,
                                        egui::Button::new(label),
                                    )
                                    .on_hover_text(
                                        "Скачать и установить обновление (программа перезапустится)",
                                    )
                                    .clicked()
                                {
                                    self.start_update(ctx);
                                }
                                if ui
                                    .small_button("Страница релиза")
                                    .on_hover_text(&upd.url)
                                    .clicked()
                                {
                                    open_url(&upd.url);
                                }
                            }
                                });
                        });
                });
            return;
        }

        // Окно «Индекс»: сколько документов, когда обновлён, папки и их статус.
        if self.show_info {
            let mut open = true;
            let stats = storage::stats(&storage::index_dir()).ok().flatten();
            egui::Window::new("Индекс")
                .open(&mut open)
                .resizable(true)
                .default_width(460.0)
                .show(ctx, |ui| {
                    match &stats {
                        Some(s) if s.index_present => {
                            ui.label(format!("Документов: {}", s.documents));
                            ui.label(format!("Обновлён: {}", human_age(s.saved_at_ms)));
                            ui.label(format!("Размер индекса: {} МБ", s.bytes / (1024 * 1024)));
                        }
                        _ => {
                            ui.label("Индекс не найден — укажите папки в настройках.");
                        }
                    }
                    ui.label(
                        egui::RichText::new(format!("Версия: {APP_VERSION}"))
                            .color(c_muted())
                            .size(12.0),
                    );
                    ui.separator();
                    ui.label("Папки:");
                    for (root, count) in self.folder_counts() {
                        if count == 0 {
                            ui.label(egui::RichText::new(format!("{root} — нет в индексе")).weak());
                        } else {
                            ui.label(format!("{root} — {count} документов"));
                        }
                    }
                    ui.separator();
                    if ui.button("🌐 Открыть результаты в браузере").clicked()
                    {
                        self.open_in_browser();
                    }
                    if ui.button("📁 Настройки папок").clicked() {
                        self.show_info = false;
                        self.open_settings();
                    }
                });
            if !open {
                self.show_info = false;
            }
        }

        self.draw_palette(ctx);
        #[cfg(windows)]
        if !self.glass_ready {
            self.glass_ready = apply_acrylic_blur();
        }
    }

    /// Полностью прозрачный фон окна: углы и тень панели ложатся на рабочий стол,
    /// а не на тёмную подложку eframe.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// Включает acrylic blur (полупрозрачное размытие фона) для окна приложения.
/// Возвращает `false`, если окно ещё не найдено или эффект недоступен.
#[cfg(windows)]
fn apply_acrylic_blur() -> bool {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }
    #[repr(C)]
    struct WindowCompositionAttributeData {
        attribute: u32,
        data: *mut c_void,
        size_of_data: usize,
    }
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
    const ACCENT_FLAG_GRADIENT: u32 = 2;
    // AABBGGRR: полупрозрачный оттенок темы (#F8FAFC или #0F172A).
    let tint = if is_dark() { 0x662A_170F } else { 0x66FC_FAF8 };

    let title: Vec<u16> = format!("{WINDOW_TITLE}\0").encode_utf16().collect();
    // SAFETY: FindWindowW — чистый запрос; заголовок передан NUL-терминированным.
    let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if hwnd.is_null() {
        return false;
    }
    // Функция не экспортируется в библиотеке импорта — берём адрес в user32.dll.
    let module_name: Vec<u16> = "user32.dll\0".encode_utf16().collect();
    let proc_name = c"SetWindowCompositionAttribute";
    // SAFETY: user32.dll загружена в процесс; имя функции NUL-терминировано.
    let Some(proc) = (unsafe {
        let module = GetModuleHandleW(module_name.as_ptr());
        if module.is_null() {
            return false;
        }
        GetProcAddress(module, proc_name.as_ptr() as *const u8)
    }) else {
        return false;
    };
    let set_attr: unsafe extern "system" fn(
        *mut c_void,
        *mut WindowCompositionAttributeData,
    ) -> i32 = unsafe { std::mem::transmute(proc) };
    let mut policy = AccentPolicy {
        state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
        flags: ACCENT_FLAG_GRADIENT,
        gradient_color: tint,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttributeData {
        attribute: WCA_ACCENT_POLICY,
        data: &mut policy as *mut AccentPolicy as *mut c_void,
        size_of_data: std::mem::size_of::<AccentPolicy>(),
    };
    // SAFETY: структуры соответствуют ожидаемым Win32; окно принадлежит этому процессу.
    unsafe { set_attr(hwnd, &mut data) != 0 }
}

/// Простой машины: сколько секунд назад был последний ввод пользователя.
///
/// Windows — `GetLastInputInfo`; на других ОС автообновление по простою не включается.
/// Запрещает системе уходить в спящий режим, пока идёт индексация.
/// `ES_SYSTEM_REQUIRED` без `ES_DISPLAY_REQUIRED`: экран может гаснуть.
#[cfg(windows)]
fn set_prevent_sleep(enable: bool) {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    // SAFETY: вызов только меняет флаг питания для текущего потока/процесса.
    unsafe {
        if enable {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        } else {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

#[cfg(not(windows))]
fn set_prevent_sleep(_enable: bool) {}

/// Разрыв между кадрами GUI, считающийся пробуждением после сна.
fn is_wake_gap(gap_secs: u64) -> bool {
    gap_secs >= 30
}

#[cfg(windows)]
fn idle_seconds() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: структура нужного размера и живёт на стеке; вызов только читает.
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return None;
    }
    // SAFETY: GetTickCount не имеет предусловий; счётчик 32-битный, разность — в мс.
    let now = unsafe { GetTickCount() };
    Some(u64::from(now.wrapping_sub(info.dwTime)) / 1000)
}

#[cfg(not(windows))]
fn idle_seconds() -> Option<u64> {
    None
}

/// Порог простоя для запуска/возобновления индексации: 10 минут
/// (`GDESKTOP_IDLE_MINUTES` переопределяет, например для проверки).
const IDLE_THRESHOLD_SECS: u64 = 10 * 60;
/// Простой меньше этого — считаем, что пользователь работает.
const ACTIVE_THRESHOLD_SECS: u64 = 60;

/// Порог «пользователь работает» (`GDESKTOP_ACTIVE_SECONDS` переопределяет, например
/// для проверки: 0 — не ставить индексацию на паузу при активности).
fn active_threshold_secs() -> u64 {
    std::env::var("GDESKTOP_ACTIVE_SECONDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(ACTIVE_THRESHOLD_SECS)
}

fn idle_threshold_secs() -> u64 {
    std::env::var("GDESKTOP_IDLE_MINUTES")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .map(|minutes| (minutes * 60.0) as u64)
        .unwrap_or(IDLE_THRESHOLD_SECS)
}

fn should_auto_index(idle_secs: u64, already_indexed: bool, have_roots: bool) -> bool {
    have_roots && !already_indexed && idle_secs >= idle_threshold_secs()
}

/// Проверяет и занимает именованный мьютекс единственного экземпляра.
///
/// Возвращает `true`, если мьютекс создан этим вызовом; `false`, если такой
/// мьютекс уже существует (другой экземпляр уже запущен) или создать его не удалось.
#[cfg(windows)]
fn acquire_named_mutex(name: &[u16]) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    // SAFETY: SetLastError сбрасывает код перед вызовом; CreateMutexW только
    // читает строку имени, дескриптор намеренно не закрываем — он должен жить
    // до завершения процесса.
    unsafe {
        SetLastError(0);
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// Не даёт запустить второй экземпляр: два трея и два хука мешают друг другу
/// (хоткей срабатывает в обоих процессах).
///
/// Мьютекс живёт до выхода процесса — Windows освобождает его автоматически.
#[cfg(windows)]
fn ensure_single_instance() -> bool {
    use std::hash::{Hash, Hasher};

    // Имя привязано к каталогу индекса: разные профили (и тестовые запуски с
    // GDESKTOP_INDEX_DIR) не мешают друг другу, а второй экземпляр на тот же
    // индекс по-прежнему блокируется.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    storage::index_dir()
        .to_string_lossy()
        .to_lowercase()
        .hash(&mut hasher);
    let name: Vec<u16> = format!("Local\\poiskovik-gui-singleton-{:016x}\0", hasher.finish())
        .encode_utf16()
        .collect();
    acquire_named_mutex(&name)
}

/// Разбирает простой аргумент `--query <текст>` (для запуска с готовым запросом).
fn initial_query() -> String {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--query"
            && let Some(value) = args.next()
        {
            return value;
        }
        if let Some(value) = arg.strip_prefix("--query=") {
            return value.to_string();
        }
    }
    String::new()
}

/// Открывать ли сразу панель настроек (`--settings`).
fn initial_show_settings() -> bool {
    std::env::args().skip(1).any(|arg| arg == "--settings")
}

/// Запускать ли индексацию сохранённых папок сразу при старте (`--index-now`).
fn initial_index_now() -> bool {
    std::env::args().skip(1).any(|arg| arg == "--index-now")
}

/// HTTP-сервер в отдельном процессе `poiskovik --serve`: без окна и без mutex GUI.
fn serve_mode() -> ! {
    let args: Vec<String> = std::env::args().collect();
    let port = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(WEB_PORT);
    let token = std::env::var("GDESKTOP_SERVE_TOKEN").ok();
    match poiskovik::web::serve(port, token.as_deref(), &storage::index_dir()) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("serve: {e}");
            std::process::exit(1);
        }
    }
}

fn main() -> eframe::Result<()> {
    poiskovik::panic_log::install(&storage::index_dir());
    // Служебный режим извлечения текста DWG в дочернем процессе (таймаут/изоляция).
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // Постоянный воркер разбора DWG: читает пути из stdin, пишет текст в stdout.
    if args.iter().any(|a| a == "--extract-dwg-worker") {
        poiskovik::indexer::parsers::dwg_worker_loop();
        std::process::exit(0);
    }
    if args.iter().any(|a| a == "--extract-worker") {
        poiskovik::indexer::parsers::parser_worker_loop();
        std::process::exit(0);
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
        std::process::exit(0);
    }
    // Скрытый режим HTTP-сервера: `poiskovik --serve --port N`. Запускается
    // самим GUI для «Расширенного поиска», отдельный poiskovik.exe не нужен.
    if std::env::args().any(|a| a == "--serve") {
        serve_mode();
    }
    // Тест/быстрый запуск: открыть страницу результатов и выйти (без окна GUI).
    if let Some(pos) = std::env::args().position(|a| a == "--open-browser") {
        let query = std::env::args().nth(pos + 1).unwrap_or_default();
        match ensure_server_detached() {
            Some(port) => {
                let url = format!(
                    "http://127.0.0.1:{port}/?q={}",
                    url_encode_component(&query)
                );
                open_url(&url);
                println!("{url}");
            }
            None => {
                eprintln!("не удалось запустить локальный сервер");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // Диагностика: сколько секунд машина простаивает (для проверки автоиндексации).
    if std::env::args().skip(1).any(|a| a == "--print-idle") {
        match idle_seconds() {
            Some(secs) => println!("idle_seconds={secs}"),
            None => println!("idle_seconds=unknown (платформа без GetLastInputInfo)"),
        }
        return Ok(());
    }
    #[cfg(windows)]
    if !ensure_single_instance() {
        eprintln!("Поисковик уже запущен (окно уже открыто)");
        blocking_hook::show_existing_window();
        std::process::exit(0);
    }
    let query = initial_query();
    let show_settings = initial_show_settings();
    let index_now = initial_index_now();
    // Первичная автоиндексация диска/профиля — только при обычном запуске: при
    // `--settings`/`--query` пользователь явно пришёл за другим.
    let auto_start = !show_settings && !index_now && query.is_empty();
    // Хук ставим до создания окна: глобальные хоткеи должны работать сразу, не
    // дожидаясь инициализации eframe/OpenGL (иначе первые нажатия теряются).
    #[cfg(windows)]
    blocking_hook::spawn();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 600.0])
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_clamp_size_to_monitor_size(true)
            .with_icon(std::sync::Arc::new(app_icon_data()))
            .with_title(WINDOW_TITLE),
        ..Default::default()
    };
    eframe::run_native(
        "poiskovik",
        options,
        Box::new(move |cc| {
            let mut app = App::new(cc, query, show_settings, auto_start);
            if index_now {
                let mut roots = storage::load_settings(&storage::index_dir()).roots;
                if roots.is_empty() {
                    roots = storage::default_index_roots();
                }
                if !roots.is_empty() {
                    app.request_index(roots);
                }
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use poiskovik::core::Document;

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
    fn app_icon_has_soft_document_steel_lens_and_light_outline() {
        let icon = app_icon_data();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        assert_eq!(icon.rgba[3], 0, "прозрачное поле вокруг скруглённой иконки");
        let mut opaque = 0usize;
        let mut steel = 0usize;
        let mut light = 0usize;
        for px in icon.rgba.as_chunks::<4>().0 {
            let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
            if a > 180 {
                opaque += 1;
                if b > r.saturating_add(30) && g > 90 && b > 130 {
                    steel += 1;
                }
                if r > 190 && g > 200 && b > 210 {
                    light += 1;
                }
            }
        }
        assert!(opaque > 20_000, "иконка должна быть плотной: {opaque}");
        assert!(
            steel > 3_000,
            "нужна спокойная сине-стальная лупа/плашка: {steel}"
        );
        assert!(
            light > 5_000,
            "нужен мягкий светлый лист документа/контур: {light}"
        );
        // Верхняя кромка скруглённой плашки — светлый серебристый контур,
        // не сливающийся со светлым фоном и не неоновый.
        let edge = &icon.rgba[(10 * 256 + 128) * 4..(10 * 256 + 128) * 4 + 4];
        assert!(edge[3] > 200, "контур должен быть непрозрачным");
        assert!(
            edge[0] > 180 && edge[1] > 200 && edge[2] > 220,
            "верхний контур должен быть мягким светло-серым: {edge:?}"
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
        assert!(Filter::All.matches("a.docx"));
        assert!(Filter::Pdf.matches("Схема.PDF"));
        assert!(Filter::Sheets.matches("смета.xlsx"));
        assert!(Filter::Sheets.matches("выгрузка.csv"));
        assert!(!Filter::Sheets.matches("письмо.docx"));
        assert!(Filter::Docs.matches("отчёт.docx"));
        assert!(Filter::Docs.matches("readme.md"));
        assert!(!Filter::Docs.matches("схема.pdf"));
    }

    #[test]
    fn dwg_filter_matches_cad_files() {
        assert!(Filter::Dwg.matches("план.dwg"));
        assert!(Filter::Dwg.matches("ПЛАН2.DXF"));
        assert!(!Filter::Dwg.matches("план.pdf"));
        assert!(!Filter::Dwg.matches("dwg.txt"));
        assert!(!Filter::Dwg.matches("чертёж"));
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
    fn human_size_is_readable() {
        assert_eq!(human_size(512), "512 Б");
        assert_eq!(human_size(2048), "2.0 КБ");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 МБ");
    }

    #[test]
    fn modification_date_is_formatted_for_cards() {
        assert_eq!(format_mtime_date(0), "—");
        let s = format_mtime_date(1_700_000_000_000);
        let parts: Vec<&str> = s.split('.').collect();
        assert_eq!(parts.len(), 3, "ожидается дд.мм.гггг: {s}");
        assert_eq!(parts[0].len(), 2);
        assert_eq!(parts[1], "11");
        assert_eq!(parts[2].len(), 4);
        assert!(parts[2].parse::<u32>().unwrap() >= 2023);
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
        let summary = poiskovik::indexer::streaming::index_folders_streaming(
            &index, &roots, &progress, &cancel,
        )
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
        let summary2 = poiskovik::indexer::streaming::index_folders_streaming(
            &index, &roots, &progress2, &cancel,
        )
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
    fn snippet_kind_matches_extension_and_category() {
        assert_eq!(snippet_kind("a.xlsx", Category::Office), "Лист");
        assert_eq!(snippet_kind("a.csv", Category::Text), "Лист");
        assert_eq!(snippet_kind("a.docx", Category::Office), "Раздел");
        assert_eq!(snippet_kind("a.pdf", Category::File), "Раздел");
        assert_eq!(snippet_kind("a.txt", Category::Text), "Строка");
        assert_eq!(snippet_kind("mail.eml", Category::Email), "Письмо");
        assert_eq!(snippet_kind("todo", Category::Task), "Задача");
    }

    #[test]
    fn light_palette_matches_mockup() {
        assert_eq!(C_BG, egui::Color32::from_rgb(248, 250, 252));
        assert_eq!(C_WINDOW, egui::Color32::from_rgb(255, 255, 255));
        assert_eq!(C_BORDER, egui::Color32::from_rgb(226, 232, 240));
        assert_eq!(C_TEXT, egui::Color32::from_rgb(30, 41, 59));
        assert_eq!(C_MUTED, egui::Color32::from_rgb(100, 116, 139));
        assert_eq!(C_CHIP_ACTIVE_BG, egui::Color32::from_rgb(239, 246, 255));
        assert_eq!(C_ACCENT, egui::Color32::from_rgb(30, 64, 175));
        assert_eq!(C_SELECTED, egui::Color32::from_rgb(241, 245, 249));
        assert_eq!(C_HIGHLIGHT, egui::Color32::from_rgb(254, 240, 138));
        assert_eq!(C_ONLINE, egui::Color32::from_rgb(74, 124, 94));
        assert_eq!(C_PDF, egui::Color32::from_rgb(180, 83, 75));
        assert_eq!(C_XLS, egui::Color32::from_rgb(79, 138, 107));
        assert_eq!(C_DOC, egui::Color32::from_rgb(74, 111, 165));
    }
}
