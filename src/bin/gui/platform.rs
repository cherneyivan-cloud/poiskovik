//! Платформенная интеграция GUI: запуск URL/папок, локальный веб-сервер,
//! acrylic, запрет сна, простой/пробуждение, автозапуск и singleton.

use super::*;

#[cfg(windows)]
pub(super) fn open_url(url: &str) {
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
pub(super) fn open_url(url: &str) {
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
pub(super) const WEB_PORT: u16 = 4567;
/// Сколько портов подряд пробовать, начиная с [`WEB_PORT`].
pub(super) const WEB_PORT_RANGE: u16 = 10;

pub(super) fn web_port() -> u16 {
    use std::net::TcpListener;
    for port in WEB_PORT..WEB_PORT + WEB_PORT_RANGE {
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    WEB_PORT
}

/// Отвечает ли на порту именно наш сервер (а не чужой, занявший порт).
pub(super) fn is_our_server(port: u16) -> bool {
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
pub(super) fn find_existing_server() -> Option<u16> {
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
pub(super) fn ensure_server() -> Option<u16> {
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
pub(super) fn ensure_server_detached() -> Option<u16> {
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

pub(super) fn open_path(path: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// Глагол оболочки Windows (`openas` — «Открыть с помощью», `properties` — свойства).
#[cfg(windows)]
pub(super) fn shell_verb(verb: &str, target: &str) -> bool {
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
pub(super) fn open_with(path: &str) {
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
pub(super) fn show_properties(path: &str) {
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
pub(super) fn reveal_in_folder(path: &str) {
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

/// Синхронизирует автозапуск при старте установленной/портативной копии.
///
/// Пропускаем тестовые/упаковочные запуски (`GDESKTOP_INDEX_DIR`, `target`,
/// `dist`), чтобы не прописать в `HKCU\...\Run` временную копию.
#[cfg(windows)]
pub(super) fn sync_autostart_on_startup(enabled: bool) {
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
pub(super) fn sync_autostart_on_startup(_enabled: bool) {}

/// Включает acrylic blur (полупрозрачное размытие фона) для окна приложения.
/// Возвращает `false`, если окно ещё не найдено или эффект недоступен.
#[cfg(windows)]
pub(super) fn apply_acrylic_blur() -> bool {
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

/// Не даёт Windows уйти в автоматический сон, пока идёт полная индексация.
///
/// Помимо классического `SetThreadExecutionState` (S3/рабочий стол), на
/// Windows 8+ создаётся power request с `PowerRequestSystemRequired` и
/// `PowerRequestExecutionRequired`: это удерживает систему в рабочем состоянии
/// и не даёт Modern Standby/диспетчеру процесса приостановить фоновую
/// индексацию. Ручной сон из меню «Пуск» Windows всё равно разрешён.
#[cfg(windows)]
pub(super) fn set_prevent_sleep(enable: bool) -> bool {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, PowerClearRequest, PowerCreateRequest,
        PowerRequestExecutionRequired, PowerRequestSystemRequired, PowerSetRequest,
        SetThreadExecutionState,
    };
    use windows_sys::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };

    static REQUEST_HANDLE: AtomicIsize = AtomicIsize::new(0);
    static REASON_WIDE: OnceLock<Vec<u16>> = OnceLock::new();

    // SAFETY: вызовы Win32 с валидными указателями/дескрипторами; причину
    // запроса держим в статическом буфере на всё время жизни процесса.
    unsafe {
        if enable {
            let thread_ok = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) != 0;
            let mut request_ok = REQUEST_HANDLE.load(Ordering::Relaxed) != 0;
            if !request_ok {
                let reason = REASON_WIDE.get_or_init(|| {
                    "Поисковик: полная индексация\0"
                        .encode_utf16()
                        .collect::<Vec<u16>>()
                });
                let context = REASON_CONTEXT {
                    Version: 0,
                    Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                    Reason: REASON_CONTEXT_0 {
                        SimpleReasonString: reason.as_ptr() as *mut u16,
                    },
                };
                let handle = PowerCreateRequest(&context);
                if !handle.is_null() {
                    let _ = PowerSetRequest(handle, PowerRequestSystemRequired);
                    let _ = PowerSetRequest(handle, PowerRequestExecutionRequired);
                    REQUEST_HANDLE.store(handle as isize, Ordering::Relaxed);
                    request_ok = true;
                }
            }
            thread_ok && request_ok
        } else {
            let raw = REQUEST_HANDLE.swap(0, Ordering::Relaxed);
            if raw != 0 {
                let handle = raw as *mut std::ffi::c_void;
                let _ = PowerClearRequest(handle, PowerRequestExecutionRequired);
                let _ = PowerClearRequest(handle, PowerRequestSystemRequired);
                CloseHandle(handle);
            }
            SetThreadExecutionState(ES_CONTINUOUS) != 0
        }
    }
}

#[cfg(not(windows))]
pub(super) fn set_prevent_sleep(_enable: bool) -> bool {
    true
}

/// Разрыв между кадрами GUI, считающийся пробуждением после сна.
pub(super) fn is_wake_gap(gap_secs: u64) -> bool {
    gap_secs >= 30
}

#[cfg(windows)]
pub(super) fn idle_seconds() -> Option<u64> {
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
pub(super) fn idle_seconds() -> Option<u64> {
    None
}

/// Порог простоя для запуска/возобновления индексации: 10 минут
/// (`GDESKTOP_IDLE_MINUTES` переопределяет, например для проверки).
pub(super) const IDLE_THRESHOLD_SECS: u64 = 10 * 60;
/// Простой меньше этого — считаем, что пользователь работает.
pub(super) const ACTIVE_THRESHOLD_SECS: u64 = 60;

/// Порог «пользователь работает» (`GDESKTOP_ACTIVE_SECONDS` переопределяет, например
/// для проверки: 0 — не ставить индексацию на паузу при активности).
pub(super) fn active_threshold_secs() -> u64 {
    std::env::var("GDESKTOP_ACTIVE_SECONDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(ACTIVE_THRESHOLD_SECS)
}

pub(super) fn idle_threshold_secs() -> u64 {
    std::env::var("GDESKTOP_IDLE_MINUTES")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .map(|minutes| (minutes * 60.0) as u64)
        .unwrap_or(IDLE_THRESHOLD_SECS)
}

pub(super) fn should_auto_index(idle_secs: u64, already_indexed: bool, have_roots: bool) -> bool {
    have_roots && !already_indexed && idle_secs >= idle_threshold_secs()
}

/// Проверяет и занимает именованный мьютекс единственного экземпляра.
///
/// Возвращает `true`, если мьютекс создан этим вызовом; `false`, если такой
/// мьютекс уже существует (другой экземпляр уже запущен) или создать его не удалось.
#[cfg(windows)]
pub(super) fn acquire_named_mutex(name: &[u16]) -> bool {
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
pub(super) fn ensure_single_instance() -> bool {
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
