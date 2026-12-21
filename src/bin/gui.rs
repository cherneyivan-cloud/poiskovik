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

use poiskovik::format::{format_date_ms, human_age, human_size, now_ms, snippet_kind};
use poiskovik::search::{Engine, Index, SearchHit, SearchOptions};
use poiskovik::storage;
use poiskovik::update::UpdateInfo;
#[path = "gui/index_job.rs"]
mod index_job;
#[path = "gui/watcher.rs"]
mod watcher;

#[path = "gui/app_impl.rs"]
mod app_impl;
#[cfg(windows)]
#[path = "gui/blocking_hook.rs"]
mod blocking_hook;
#[path = "gui/palette.rs"]
mod palette;
#[path = "gui/panels.rs"]
mod panels;
#[path = "gui/platform.rs"]
mod platform;
#[cfg(test)]
#[path = "gui/tests.rs"]
mod tests;
#[path = "gui/theme.rs"]
mod theme;
#[path = "gui/widgets.rs"]
mod widgets;

#[cfg(test)]
use index_job::index_folders;
use index_job::index_folders_preserving;
use platform::*;
use theme::*;
use watcher::WatcherHandle;
use widgets::*;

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
    /// Индекс перечитан в фоне (после индексации/вотчера/меню), UI не блокируется.
    Reloaded {
        state: Box<IndexState>,
        status: Option<String>,
    },
    /// Фоновый подсчёт документов по папкам для окна настроек/индекса.
    FolderCounts {
        roots: Vec<String>,
        counts: Vec<usize>,
        rev: u64,
    },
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
    /// Фоновое удаление документов папки из индекса завершено.
    FolderPurged {
        root: String,
        result: Result<usize, String>,
    },
}

/// Действие над результатом поиска (меню «⋯», контекстное меню, кнопки строки).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileAction {
    Open,
    OpenFolder,
    CopyPath,
    CopyFile,
    OpenWith,
    Properties,
}

impl FileAction {
    /// Пункты меню результата; основные четыре — первыми, затем существующие
    /// команды оболочки. Индекс 4 отделён разделителем.
    const MENU: [FileAction; 6] = [
        FileAction::Open,
        FileAction::OpenFolder,
        FileAction::CopyPath,
        FileAction::CopyFile,
        FileAction::OpenWith,
        FileAction::Properties,
    ];
    const SEPARATOR_AT: usize = 4;

    fn label(self) -> &'static str {
        match self {
            FileAction::Open => "Открыть",
            FileAction::OpenFolder => "Открыть каталог",
            FileAction::CopyPath => "Копировать путь",
            FileAction::CopyFile => "Копировать файл",
            FileAction::OpenWith => "Открыть с помощью…",
            FileAction::Properties => "Свойства",
        }
    }

    fn error_prefix(self) -> &'static str {
        match self {
            FileAction::Open => "Не удалось открыть",
            FileAction::OpenFolder => "Не удалось открыть каталог",
            FileAction::CopyPath => "Не удалось скопировать путь",
            FileAction::CopyFile => "Не удалось скопировать файл",
            FileAction::OpenWith => "Не удалось открыть с помощью",
            FileAction::Properties => "Не удалось открыть свойства",
        }
    }
}

/// Краткое уведомление о результате действия (в нижней строке главного окна).
#[derive(Debug, Clone)]
struct ActionNotice {
    text: String,
    error: bool,
    shown_at: std::time::Instant,
}

/// Открытое меню действий строки результата (общее для «⋯», правого клика и
/// Shift+F10). Позиция — в экранных координатах egui.
#[derive(Debug, Clone)]
struct RowMenu {
    path: String,
    anchor: egui::Pos2,
    selected: usize,
    /// Время кадра, в котором меню открыли: клик открытия не должен сразу его закрывать.
    opened_time: f64,
}

/// Действие в меню папки (в настройках).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderAction {
    OpenFolder,
    PurgeFolder,
}

impl FolderAction {
    const MENU: [FolderAction; 2] = [FolderAction::OpenFolder, FolderAction::PurgeFolder];

    fn label(self) -> &'static str {
        match self {
            FolderAction::OpenFolder => "Открыть папку",
            FolderAction::PurgeFolder => "Удалить папку из списка и индекса…",
        }
    }
}

/// Открытое меню папки в настройках.
#[derive(Debug, Clone)]
struct FolderMenu {
    root: String,
    anchor: egui::Pos2,
    selected: usize,
    opened_time: f64,
}

/// Раздел окна настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Folders,
    Search,
    Appearance,
    About,
}

impl SettingsTab {
    const ALL: [SettingsTab; 5] = [
        SettingsTab::General,
        SettingsTab::Folders,
        SettingsTab::Search,
        SettingsTab::Appearance,
        SettingsTab::About,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "Общие",
            SettingsTab::Folders => "Папки и индексация",
            SettingsTab::Search => "Поиск",
            SettingsTab::Appearance => "Внешний вид",
            SettingsTab::About => "О программе",
        }
    }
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
    menu_toggle_index: Option<tray_icon::menu::MenuId>,
    menu_quit: Option<tray_icon::menu::MenuId>,
    tray_rx: std::sync::mpsc::Receiver<tray_icon::TrayIconEvent>,
    menu_rx: std::sync::mpsc::Receiver<tray_icon::menu::MenuEvent>,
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
    /// Выполняется фоновый поиск по текущему запросу.
    searching: bool,
    /// Индекс ещё читается с диска в фоне (окно уже показано).
    loading: bool,
    /// Пока идёт фоновое чтение индекса, пришёл ещё один запрос перечитать:
    /// выполним его следом (последний статус сохраняем).
    reload_pending: Option<Option<String>>,
    /// Кэш «папка → документов» (считается в фоне, UI не блокируется).
    counts_cache: Option<Vec<(String, usize)>>,
    /// Идёт ли фоновый подсчёт и для каких корней.
    counts_pending: Option<Vec<String>>,
    /// Поколение запроса счётчиков: устаревшие результаты отбрасываются.
    counts_rev: u64,
    /// Папки, выключенные из обновления (поиск по старым документам остаётся).
    disabled_roots: Vec<String>,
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
    /// Активный раздел окна настроек.
    settings_tab: SettingsTab,
    /// Уведомление о действии с результатом (в нижней строке главного окна).
    notice: Option<ActionNotice>,
    /// Открытое меню действий строки результата.
    row_menu: Option<RowMenu>,
    /// Прямоугольник выбранной строки (для привязки меню по Shift+F10).
    selected_row_rect: Option<egui::Rect>,
    /// Папка, ожидающая подтверждения удаления из списка и индекса.
    confirm_purge: Option<String>,
    /// Идёт фоновое удаление документов папки из индекса.
    purge_running: bool,
    /// Открытое меню действий папки в настройках.
    folder_menu: Option<FolderMenu>,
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
    /// Приостанавливать скан при активности пользователя (по умолчанию false).
    pause_on_active: bool,
    /// Одноразовый запрос фокуса OS-окна (не повторять каждый кадр).
    os_focus_pending: bool,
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
    menu_toggle_index: Option<tray_icon::menu::MenuId>,
    menu_quit: Option<tray_icon::menu::MenuId>,
    tray_rx: std::sync::mpsc::Receiver<tray_icon::TrayIconEvent>,
    menu_rx: std::sync::mpsc::Receiver<tray_icon::menu::MenuEvent>,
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
            searching: false,
            loading: true,
            reload_pending: None,
            counts_cache: None,
            counts_pending: None,
            counts_rev: 0,
            disabled_roots: storage::dedupe_roots(&settings.disabled_roots),
            status: String::new(),
            show_settings,
            dark: settings.dark_theme,
            focus_query: true,
            settings_text: storage::dedupe_roots(&settings.roots).join("\n"),
            edit_roots: false,
            settings_tab: SettingsTab::Folders,
            notice: None,
            row_menu: None,
            selected_row_rect: None,
            confirm_purge: None,
            purge_running: false,
            folder_menu: None,
            indexing: false,
            progress: None,
            cancel: None,
            pending_roots: None,
            pause_requested: false,
            forced: false,
            idle_indexed: false,
            idle_checked: None,
            auto_index: settings.auto_index,
            pause_on_active: settings.pause_on_active,
            os_focus_pending: true,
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
            menu_toggle_index: setup.menu_toggle_index,
            menu_quit: setup.menu_quit,
            tray_rx: setup.tray_rx,
            menu_rx: setup.menu_rx,
        };
        // Индекс читаем в фоне: первый кадр окна не должен ждать гигабайты index.bin.
        let load_dir = storage::index_dir();
        let load_tx = app.job_tx.clone();
        let load_ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let state = load_index_state(&load_dir);
            let _ = load_tx.send(Job::Loaded(Box::new(state)));
            load_ctx.request_repaint();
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
        let disabled = storage::dedupe_roots(&self.disabled_roots);
        let active = storage::active_roots(&roots, &disabled);
        if active.is_empty() {
            self.pending_roots = None;
            self.sync_sleep_guard();
            self.status =
                "Все папки выключены из обновления — включите папку в настройках.".to_string();
            return;
        }
        self.pending_roots = Some(active);
        self.sync_sleep_guard();
        if !self.pause_on_active {
            // Режим по умолчанию: индексация в фоне стартует сразу и не
            // отменяется при активности пользователя.
            if let Some(roots) = self.pending_roots.take() {
                self.begin_index(roots);
            }
            return;
        }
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
        let settings = storage::load_settings(&index_dir);
        // Глобальный выключатель обновлений: снятая галочка останавливает и
        // автоиндексацию по простою, и слежение за изменениями папок.
        if !settings.auto_index {
            return;
        }
        // Следим только за включёнными папками: выключенные не обновляются.
        let roots = storage::active_roots(&settings.roots, &settings.disabled_roots);
        if roots.is_empty() && poiskovik::indexer::pst::outlook_data_files().is_empty() {
            return;
        }
        self.watcher = Some(watcher::spawn(
            roots,
            storage::dedupe_roots(&settings.disabled_roots),
            index_dir,
            self.job_tx.clone(),
            self.egui_ctx.clone(),
        ));
    }

    /// Запускает фоновую индексацию указанных папок с прогрессом.
    fn begin_index(&mut self, roots: Vec<String>) {
        let index_dir = storage::index_dir();
        let settings = storage::load_settings(&index_dir);
        let disabled = storage::dedupe_roots(&settings.disabled_roots);
        let active = storage::active_roots(&roots, &disabled);
        if active.is_empty() {
            self.pending_roots = None;
            self.indexing = false;
            self.sync_sleep_guard();
            self.status =
                "Все папки выключены из обновления — включите папку в настройках.".to_string();
            return;
        }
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
        let egui_ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            // Паника в фоновом потоке не должна оставлять GUI в вечном состоянии
            // «Индексация…»: результат (включая ошибку) отправляется всегда.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                index_folders_preserving(&index_dir, &active, &disabled, &progress, &cancel)
            }));
            let msg = match result {
                Ok(Ok(msg)) => msg,
                Ok(Err(e)) => format!("Ошибка индексации: {e}"),
                Err(_) => "Индексация прервана: внутренняя ошибка".to_string(),
            };
            let _ = tx.send(Job::Indexed(msg));
            egui_ctx.request_repaint();
        });
    }

    /// Принудительный запуск индексации: не ждёт простоя (кнопка «Проиндексировать сейчас»).
    fn force_index(&mut self) {
        if self.indexing {
            return;
        }
        let settings = storage::load_settings(&storage::index_dir());
        if settings.roots.is_empty() {
            self.status = "Папки не заданы — индексировать нечего.".to_string();
            return;
        }
        let roots = storage::active_roots(&settings.roots, &settings.disabled_roots);
        if roots.is_empty() {
            self.status =
                "Все папки выключены из обновления — включите папку в настройках.".to_string();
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
        let egui_ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            let Some(port) = ensure_server() else {
                let _ = tx.send(Job::Status(
                    "Не удалось запустить локальный сервер (рядом с GUI нужен poiskovik.exe)"
                        .to_string(),
                ));
                egui_ctx.request_repaint();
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
            egui_ctx.request_repaint();
        });
    }

    /// Сколько документов индекса относится к каждой папке.
    ///
    /// Никогда не читает `docs_meta` на UI-потоке: при первом открытии настроек
    /// запускает фоновый подсчёт и сразу возвращает `None` («подсчёт…»).
    fn folder_counts(&mut self) -> Vec<(String, Option<usize>)> {
        let roots = parse_roots(&self.settings_text);
        if roots.is_empty() {
            return Vec::new();
        }
        if let Some(cached) = &self.counts_cache
            && cached.len() == roots.len()
            && cached
                .iter()
                .zip(&roots)
                .all(|((root, _), cur)| root == cur)
        {
            return cached
                .iter()
                .map(|(root, count)| (root.clone(), Some(*count)))
                .collect();
        }
        if !self.edit_roots && self.counts_pending.as_ref() != Some(&roots) {
            self.counts_pending = Some(roots.clone());
            self.counts_rev = self.counts_rev.wrapping_add(1);
            let rev = self.counts_rev;
            let dir = storage::index_dir();
            let roots_bg = roots.clone();
            let tx = self.job_tx.clone();
            let ctx = self.egui_ctx.clone();
            std::thread::spawn(move || {
                let counts = storage::count_meta_by_prefix(&dir, &roots_bg);
                let _ = tx.send(Job::FolderCounts {
                    roots: roots_bg,
                    counts,
                    rev,
                });
                ctx.request_repaint();
            });
        }
        roots.into_iter().map(|root| (root, None)).collect()
    }

    fn invalidate_folder_counts(&mut self) {
        self.counts_cache = None;
        self.counts_pending = None;
        self.counts_rev = self.counts_rev.wrapping_add(1);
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
                // Снимаем иконку из трея до выхода: process::exit не запускает Drop.
                drop(self.tray.take());
                std::process::exit(0);
            }
            Err(e) => {
                self.status = format!("Не удалось установить обновление: {e}");
            }
        }
    }

    /// Включает/снимает запрет сна, если он нужен для текущей индексации.
    fn sync_sleep_guard(&mut self) {
        let pending_job = self
            .pending_roots
            .as_ref()
            .is_some_and(|roots| !roots.is_empty());
        let want = (self.indexing || pending_job) && self.prevent_sleep;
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
        // После выхода из сна перезапрашиваем удержание системы, чтобы
        // продолжение полной индексации снова не прервалось сном.
        if self.sleep_guard_active && self.indexing && self.prevent_sleep {
            set_prevent_sleep(true);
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
            if self.pause_on_active && self.indexing && !self.pause_requested && !self.forced {
                self.pause_requested = true;
                self.pending_roots = Some(storage::load_settings(&storage::index_dir()).roots);
                self.sync_sleep_guard();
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
            let settings = storage::load_settings(&storage::index_dir());
            let active = storage::active_roots(&roots, &settings.disabled_roots);
            if !active.is_empty() {
                self.forced = false;
                self.begin_index(active);
                self.status = "Индексация возобновлена при простое…".to_string();
            }
            return;
        }
        if !self.auto_index {
            return;
        }
        let settings = storage::load_settings(&storage::index_dir());
        let roots = storage::active_roots(&settings.roots, &settings.disabled_roots);
        if should_auto_index(idle, self.idle_indexed, !roots.is_empty()) {
            self.idle_indexed = true;
            self.forced = false;
            self.begin_index(roots);
            self.status = "Автоиндексация при простое (≥ 10 минут)…".to_string();
        }
    }

    /// Уведомление в нижней строке главного окна.
    fn set_notice(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(ActionNotice {
            text: text.into(),
            error,
            shown_at: std::time::Instant::now(),
        });
    }

    /// Убирает устаревшее уведомление и планирует перерисовку к его истечению.
    fn sync_notice(&mut self, ctx: &egui::Context) {
        let Some(notice) = &self.notice else {
            return;
        };
        let ttl = if notice.error { 12 } else { 6 };
        let elapsed = notice.shown_at.elapsed();
        let total = std::time::Duration::from_secs(ttl);
        if elapsed >= total {
            self.notice = None;
        } else {
            ctx.request_repaint_after(total - elapsed);
        }
    }

    /// Выполняет действие над файлом результата и показывает понятный итог/ошибку.
    fn perform_file_action(&mut self, action: FileAction, path: &str, ctx: &egui::Context) {
        let is_outlook = path.starts_with("pst://");
        let index_dir = storage::index_dir();
        let outlook_source = || {
            poiskovik::indexer::pst::outlook_source_path(path)
                .ok_or_else(|| format!("некорректный путь Outlook: {path}"))
        };
        let outlook_eml = || poiskovik::indexer::pst::materialize_outlook_eml(&index_dir, path);
        let result = match action {
            FileAction::Open => {
                if is_outlook {
                    outlook_eml().and_then(|eml| open_path(&eml.to_string_lossy()))
                } else {
                    open_path(path)
                }
            }
            FileAction::OpenFolder => {
                if is_outlook {
                    outlook_source().and_then(|source| reveal_in_folder(&source))
                } else {
                    reveal_in_folder(path)
                }
            }
            FileAction::CopyPath => {
                #[cfg(windows)]
                {
                    copy_text_to_clipboard(path)
                }
                #[cfg(not(windows))]
                {
                    ctx.copy_text(path.to_string());
                    Ok(())
                }
            }
            FileAction::CopyFile => {
                if is_outlook {
                    outlook_eml().and_then(|eml| copy_file_to_clipboard(&eml.to_string_lossy()))
                } else {
                    copy_file_to_clipboard(path)
                }
            }
            FileAction::OpenWith => {
                if is_outlook {
                    outlook_eml().and_then(|eml| open_with(&eml.to_string_lossy()))
                } else {
                    open_with(path)
                }
            }
            FileAction::Properties => {
                if is_outlook {
                    outlook_eml().and_then(|eml| show_properties(&eml.to_string_lossy()))
                } else {
                    show_properties(path)
                }
            }
        };
        match result {
            Ok(()) => match action {
                FileAction::CopyPath => self.set_notice("Путь скопирован в буфер обмена", false),
                FileAction::CopyFile => self.set_notice(
                    "Файл скопирован в буфер обмена — можно вставить в другую папку",
                    false,
                ),
                _ => {}
            },
            Err(e) => self.set_notice(format!("{}: {e}", action.error_prefix()), true),
        }
        ctx.request_repaint();
    }

    /// Клавиатура палитры: Esc — скрыть, ↑/↓ — выбор, Enter — открыть,
    /// Shift+F10 — меню действий выбранного результата (↑/↓/Enter внутри меню).
    fn handle_palette_keys(&mut self, ctx: &egui::Context) {
        if self.show_settings || self.show_info {
            return;
        }
        // Открытое меню действий перехватывает клавиатуру.
        if let Some(menu) = self.row_menu.clone() {
            let (up, down, home, end, enter) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::Home),
                    i.key_pressed(egui::Key::End),
                    i.key_pressed(egui::Key::Enter),
                )
            });
            let count = FileAction::MENU.len();
            if let Some(menu) = self.row_menu.as_mut() {
                if down {
                    menu.selected = (menu.selected + 1) % count;
                }
                if up {
                    menu.selected = (menu.selected + count - 1) % count;
                }
                if home {
                    menu.selected = 0;
                }
                if end {
                    menu.selected = count - 1;
                }
            }
            if down || up || home || end {
                ctx.request_repaint();
            }
            if enter {
                let action = FileAction::MENU[menu.selected.min(count - 1)];
                self.row_menu = None;
                self.perform_file_action(action, &menu.path, ctx);
            }
            return;
        }
        let (up, down, enter, shift_f10) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::Enter),
                i.modifiers.shift && i.key_pressed(egui::Key::F10),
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
        if shift_f10 {
            if let Some(hit) = self.hits.get(self.selected) {
                let anchor = self
                    .selected_row_rect
                    .map(|r| egui::pos2(r.right() - 244.0, r.top() + 34.0))
                    .unwrap_or_else(|| ctx.screen_rect().center());
                self.row_menu = Some(RowMenu {
                    path: hit.path.clone(),
                    anchor,
                    selected: 0,
                    opened_time: ctx.input(|i| i.time),
                });
                ctx.request_repaint();
            }
            return;
        }
        if enter && let Some(hit) = self.hits.get(self.selected) {
            let path = hit.path.clone();
            self.perform_file_action(FileAction::Open, &path, ctx);
        }
    }

    /// Скрывает окно (Esc / потеря фокуса). На Windows — через тот же путь, что хоткей.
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
        let (want_w, want_h) = (1140.0_f32, 710.0_f32);
        // monitor_size уже в логических точках — сравниваем с размером окна напрямую.
        let mon = ctx
            .input(|i| i.viewport().monitor_size)
            .filter(|s| s.x > 1.0 && s.y > 1.0);
        if let Some(mon) = mon {
            let w = want_w.min((mon.x - 48.0).max(760.0));
            let h = want_h.min((mon.y - 80.0).max(540.0));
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
            let x = (w - 1140).max(0) / 2;
            let y = (h - 710).max(0) / 2;
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                x as f32, y as f32,
            )));
        }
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
        drop(self.tray.take());
        std::process::exit(0);
    }

    /// Показать окно из трея для пункта меню, не сбрасывая открытую панель.
    fn show_window_from_tray(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            let _ = blocking_hook::show_window_preserve_panel();
        }
        #[cfg(not(windows))]
        {
            self.visible = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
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

    /// Перечитывает индекс с диска в фоне: открытие Tantivy/чтение `index.bin`
    /// не должно замораживать UI (меню «Обновить индекс», вотчер, конец прохода).
    fn reload_async(&mut self, ctx: &egui::Context, status: Option<String>) {
        if self.loading {
            match (&mut self.reload_pending, status) {
                (slot, Some(msg)) => *slot = Some(Some(msg)),
                (slot @ None, None) => *slot = Some(None),
                _ => {}
            }
            return;
        }
        self.loading = true;
        self.status = "Обновление индекса…".to_string();
        let dir = storage::index_dir();
        let tx = self.job_tx.clone();
        let egui_ctx = ctx.clone();
        std::thread::spawn(move || {
            let state = load_index_state(&dir);
            let _ = tx.send(Job::Reloaded {
                state: Box::new(state),
                status,
            });
            egui_ctx.request_repaint();
        });
    }

    /// Применяет загруженное состояние индекса (из фонового потока).
    fn apply_index_state(&mut self, state: IndexState) {
        self.index = state.index;
        self.index_error = state.index_error;
        self.loading = false;
        self.invalidate_folder_counts();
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
        self.row_menu = None;
        self.search_generation = self.search_generation.wrapping_add(1);
        let generation = self.search_generation;
        let Some(index) = self.index.clone() else {
            self.searching = false;
            self.apply_search_results(generation, Vec::new(), 0);
            return;
        };
        if !query_ready(&self.query) {
            self.searching = false;
            self.apply_search_results(generation, Vec::new(), 0);
            return;
        }
        self.searching = true;
        // Поиск — в фоновый поток: тяжёлый запрос не должен замораживать окно.
        let query = self.query.clone();
        let filter = self.filter;
        let outlook_only = filter == Filter::Outlook;
        let dir_filter = self.dir_filter.trim().to_lowercase();
        let dir_filter = if dir_filter.is_empty() {
            None
        } else {
            Some(dir_filter)
        };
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
                        dir_filter: dir_filter.clone(),
                        outlook_only,
                        ..Default::default()
                    },
                )
            }))
            .unwrap_or_default();
            // Без клиентских фильтров показываем реальный total движка (а не limit),
            // чтобы число найденных файлов совпадало с веб-страницей.
            let mut narrowed_hits: Option<usize> = None;
            if filter != Filter::All {
                hits.retain(|h| filter.matches(&h.path, &h.file_name));
                if !outlook_only {
                    // Остальные фильтры клиентские: точное число считаем после отсева.
                    // Для Outlook фильтр уже применён движком, total движка точен.
                    narrowed = true;
                    narrowed_hits = Some(hits.len());
                }
            }
            if dir_filter.is_some() {
                narrowed = true;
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
        self.searching = false;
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
                        self.sync_sleep_guard();
                        self.status =
                            "Индексация приостановлена — продолжится при простое".to_string();
                        self.restart_watcher();
                        return;
                    }
                    // Перечитываем индекс в фоне, чтобы не подвешивать окно после
                    // многоминутной индексации. Статус msg сохраняем после reload.
                    self.reload_async(ctx, Some(msg));
                }
                Job::Status(msg) => {
                    self.status = msg;
                }
                Job::Loaded(state) => {
                    self.apply_index_state(*state);
                    self.restart_watcher();
                    if let Some(next) = self.reload_pending.take() {
                        self.reload_async(ctx, next);
                    }
                }
                Job::Reloaded { state, status } => {
                    self.apply_index_state(*state);
                    self.restart_watcher();
                    if let Some(next) = self.reload_pending.take() {
                        self.reload_async(ctx, next);
                    } else if let Some(msg) = status {
                        self.status = msg;
                    }
                }
                Job::FolderCounts { roots, counts, rev } => {
                    if rev == self.counts_rev && self.counts_pending.as_ref() == Some(&roots) {
                        self.counts_pending = None;
                        let pairs: Vec<(String, usize)> = roots.into_iter().zip(counts).collect();
                        let current = parse_roots(&self.settings_text);
                        if current.len() == pairs.len()
                            && pairs
                                .iter()
                                .zip(&current)
                                .all(|((root, _), cur)| root == cur)
                        {
                            self.counts_cache = Some(pairs);
                        }
                    }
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
                        self.reload_async(ctx, Some(msg));
                    } else {
                        self.status = msg;
                    }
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
                Job::FolderPurged { root, result } => {
                    self.purge_running = false;
                    self.invalidate_folder_counts();
                    let msg = match result {
                        Ok(n) => format!("Удалено из индекса: {n} документов · папка {root}"),
                        Err(e) => format!("Не удалось удалить папку из индекса: {e}"),
                    };
                    self.status = msg.clone();
                    if !self.indexing {
                        self.reload_async(ctx, Some(msg));
                    }
                }
            }
        }
        #[cfg(not(windows))]
        while self.hotkey_rx.try_recv().is_ok() {
            self.toggle_window(ctx);
        }
        // Клик левой кнопкой по иконке в трее — показать/скрыть окно (как в GDS).
        while let Ok(event) = self.tray_rx.try_recv() {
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
        while let Ok(event) = self.menu_rx.try_recv() {
            if Some(&event.id) == self.menu_search.as_ref() {
                self.show_search_from_tray(ctx);
            } else if Some(&event.id) == self.menu_reload.as_ref() {
                self.show_window_from_tray(ctx);
                self.reload_async(ctx, None);
            } else if Some(&event.id) == self.menu_settings.as_ref() {
                self.show_window_from_tray(ctx);
                self.open_settings();
            } else if Some(&event.id) == self.menu_toggle_index.as_ref() {
                if self.indexing {
                    self.user_cancel_index();
                } else {
                    self.force_index();
                }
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
        self.disabled_roots = storage::dedupe_roots(&settings.disabled_roots);
        self.pause_on_active = settings.pause_on_active;
        self.auto_index = settings.auto_index;
        self.advanced_query = settings.advanced_query;
        self.prevent_sleep = settings.prevent_sleep;
        self.autostart = settings.autostart;
        self.row_menu = None;
        self.folder_menu = None;
        self.confirm_purge = None;
        self.show_info = false;
        self.show_settings = true;
        self.settings_tab = SettingsTab::Folders;
    }

    /// Сохраняет все настройки из панели в `settings.json` (без запуска индексации).
    fn save_all_settings_ui(&mut self) -> bool {
        let index_dir = storage::index_dir();
        let roots: Vec<String> = parse_roots(&self.settings_text);
        let mut settings = storage::load_settings(&index_dir);
        settings.roots = roots;
        settings.auto_index = self.auto_index;
        settings.pause_on_active = self.pause_on_active;
        settings.advanced_query = self.advanced_query;
        settings.prevent_sleep = self.prevent_sleep;
        settings.autostart = self.autostart;
        settings.disabled_roots = storage::dedupe_roots(&self.disabled_roots);
        if let Err(e) = storage::save_settings(&index_dir, &settings) {
            self.status = format!("Не удалось сохранить настройки: {e}");
            return false;
        }
        true
    }

    /// Кнопки «Сохранить и проиндексировать» / «Проиндексировать сейчас»:
    /// сохраняют настройки и ставят индексацию (сразу — при force).
    fn save_and_index_ui(&mut self, force: bool) {
        if !self.save_all_settings_ui() {
            return;
        }
        self.restart_watcher();
        let roots = parse_roots(&self.settings_text);
        if roots.is_empty() {
            self.status = "Папки не заданы — индексировать нечего.".to_string();
            return;
        }
        if force {
            self.force_index();
        } else {
            self.request_index(roots);
        }
    }

    /// Удаляет папку из списка настроек и запускает фоновое удаление её
    /// документов из индекса (файлы на диске не трогаются).
    fn request_purge_folder(&mut self, root: String) {
        if self.purge_running {
            return;
        }
        if self.indexing {
            self.status =
                "Дождитесь окончания индексации, затем удалите папку из индекса.".to_string();
            return;
        }
        if self.index_error {
            self.status = "Индекс повреждён — удаление документов недоступно.".to_string();
            return;
        }
        let key = storage::root_key(&root);
        let kept_lines: Vec<String> = self
            .settings_text
            .lines()
            .filter(|line| {
                !parse_roots(line)
                    .first()
                    .is_some_and(|p| storage::root_key(p) == key)
            })
            .map(str::to_string)
            .collect();
        self.settings_text = kept_lines.join("\n");
        self.disabled_roots.retain(|r| storage::root_key(r) != key);
        let remaining = parse_roots(&self.settings_text);
        let index_dir = storage::index_dir();
        let mut settings = storage::load_settings(&index_dir);
        settings.roots = remaining.clone();
        settings.disabled_roots = self.disabled_roots.clone();
        if let Err(e) = storage::save_settings(&index_dir, &settings) {
            self.status = format!("Не удалось сохранить настройки: {e}");
            return;
        }
        self.purge_running = true;
        // Вотчер не должен конкурировать за IndexLock с удалением документов;
        // после перечитывания индекса он перезапустится сам.
        self.watcher = None;
        self.invalidate_folder_counts();
        self.status = format!("Удаление документов папки из индекса: {root}");
        let tx = self.job_tx.clone();
        let ctx = self.egui_ctx.clone();
        let dir = index_dir;
        let root_bg = root.clone();
        std::thread::spawn(move || {
            let result = poiskovik::indexer::incremental::remove_documents_under_roots(
                &dir,
                std::slice::from_ref(&root_bg),
                &remaining,
            );
            let _ = tx.send(Job::FolderPurged {
                root: root_bg,
                result,
            });
            ctx.request_repaint();
        });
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
    /// Элементы Outlook PST/OST (`pst://…`) — отдельная кнопка в главном окне.
    Outlook,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Filter::All => "Все",
            Filter::Pdf => "PDF",
            Filter::Sheets => "Таблицы",
            Filter::Docs => "Документы",
            Filter::Dwg => "DWG",
            Filter::Outlook => "Outlook",
        }
    }

    /// Подходит ли результат под фильтр (по пути/имени файла).
    fn matches(self, path: &str, file_name: &str) -> bool {
        if self == Filter::Outlook {
            return path.starts_with("pst://");
        }
        let ext = file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match self {
            Filter::All | Filter::Outlook => true,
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

fn tray_disabled(no_tray: Option<&std::ffi::OsStr>) -> bool {
    let Some(value) = no_tray else {
        return false;
    };
    let text = value.to_string_lossy();
    let text = text.trim();
    !(text.is_empty()
        || text == "0"
        || text.eq_ignore_ascii_case("false")
        || text.eq_ignore_ascii_case("no"))
}

fn tray_icon_owner_available() -> bool {
    #[cfg(windows)]
    {
        // Один владелец иконки трея на пользовательскую сессию: второй
        // экземпляр (например, с другим GDESKTOP_INDEX_DIR) не добавит копию.
        let name: Vec<u16> = "Local\\poiskovik-tray-icon-singleton\0"
            .encode_utf16()
            .collect();
        acquire_named_mutex(&name)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Ставит глобальный хук клавиатуры и создаёт иконку в трее.
///
/// События трея/меню пересылаются через каналы и будят egui через
/// `request_repaint()` — без постоянного фонового таймера перерисовки.
fn setup_hotkeys_and_tray(cc: &eframe::CreationContext<'_>) -> TraySetup {
    #[cfg(not(windows))]
    let (tx, rx) = std::sync::mpsc::channel::<Signal>();
    #[cfg(not(windows))]
    {
        rdev_hook::spawn(tx, cc.egui_ctx.clone());
    }
    #[cfg(windows)]
    blocking_hook::set_repaint_context(&cc.egui_ctx);

    let (tray_tx, tray_rx) = std::sync::mpsc::channel();
    let tray_ctx = cc.egui_ctx.clone();
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| {
        // Скрытое окно на Windows не получает RedrawRequested от
        // request_repaint(), поэтому левый клик обрабатываем сразу, напрямую
        // переключая видимость окна (как это делает глобальный хоткей).
        #[cfg(windows)]
        if matches!(
            event,
            tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            }
        ) {
            let _ = blocking_hook::toggle_os_window();
            tray_ctx.request_repaint();
            return;
        }
        let _ = tray_tx.send(event);
        tray_ctx.request_repaint();
    }));
    let (menu_tx, menu_rx) = std::sync::mpsc::channel();
    let menu_ctx = cc.egui_ctx.clone();
    tray_icon::menu::MenuEvent::set_event_handler(Some(move |event| {
        // Пункт меню должен сработать и при скрытом окне: показываем окно
        // (сохраняя открытую панель), чтобы eframe выполнил update() и забрал
        // событие из menu_rx; иначе скрытое окно его не обработает.
        #[cfg(windows)]
        let _ = blocking_hook::show_window_preserve_panel();
        let _ = menu_tx.send(event);
        menu_ctx.request_repaint();
    }));

    // Трей-иконка и меню.
    let menu = tray_icon::menu::Menu::new();
    let search_item = tray_icon::menu::MenuItem::new("Поиск (Ctrl-Ctrl)", true, None);
    let reload_item = tray_icon::menu::MenuItem::new("Обновить индекс", true, None);
    let settings_item = tray_icon::menu::MenuItem::new("Настройки…", true, None);
    let quit_item = tray_icon::menu::MenuItem::new("Выход", true, None);
    let toggle_item = tray_icon::menu::MenuItem::new("Пауза / Продолжить индексацию", true, None);
    let _ = menu.append_items(&[
        &search_item,
        &toggle_item,
        &reload_item,
        &settings_item,
        &quit_item,
    ]);

    let want_tray = !tray_disabled(std::env::var_os("GDESKTOP_NO_TRAY").as_deref());
    let tray = if want_tray && tray_icon_owner_available() {
        match make_tray_icon() {
            Ok(icon) => tray_icon::TrayIconBuilder::new()
                // Без with_guid: tray-icon 0.26.1 проверяет результат
                // Shell_NotifyIconGetRect только как S_OK, а при использовании
                // GUID Windows может вернуть S_FALSE — тогда клики/меню трея
                // полностью перестают приходить. Единственность иконки
                // обеспечивается мьютексом владельца трея выше.
                .with_menu_on_left_click(false)
                .with_menu(Box::new(menu))
                .with_tooltip("Поисковик — поиск по файлам")
                .with_icon(icon)
                .build()
                .ok(),
            Err(_) => None,
        }
    } else {
        None
    };

    TraySetup {
        #[cfg(not(windows))]
        hotkey_rx: rx,
        tray,
        menu_search: Some(search_item.id().clone()),
        menu_reload: Some(reload_item.id().clone()),
        menu_settings: Some(settings_item.id().clone()),
        menu_toggle_index: Some(toggle_item.id().clone()),
        menu_quit: Some(quit_item.id().clone()),
        tray_rx,
        menu_rx,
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

    pub fn spawn(tx: Sender<Signal>, ctx: eframe::egui::Context) {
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
                        ctx.request_repaint();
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
            .with_inner_size([1140.0, 710.0])
            .with_min_inner_size([760.0, 540.0])
            .with_decorations(false)
            .with_resizable(true)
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
