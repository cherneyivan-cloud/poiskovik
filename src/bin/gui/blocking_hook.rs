//! Низкоуровневый хук клавиатуры (Windows): двойной Ctrl -> показать/скрыть окно.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LCONTROL, VK_RCONTROL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, FindWindowW, GetMessageW, HWND_NOTOPMOST, HWND_TOPMOST,
    KBDLLHOOKSTRUCT, MSG, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetForegroundWindow, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use poiskovik::hotkeys::{Detector, Key};

static STATE: OnceLock<Mutex<Detector>> = OnceLock::new();
static OS_VISIBLE: AtomicBool = AtomicBool::new(true);
/// После показа окна (трей/хоткей) нужно вернуть фокус в поле поиска.
static FOCUS_PENDING: AtomicBool = AtomicBool::new(false);
/// Контекст egui для пробуждения UI из хоткея/трея, когда окно скрыто.
static REPAINT_CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

/// Запоминает контекст для `request_repaint()` из системных событий.
pub fn set_repaint_context(ctx: &eframe::egui::Context) {
    let _ = REPAINT_CTX.set(ctx.clone());
}

fn wake_ui() {
    if let Some(ctx) = REPAINT_CTX.get() {
        ctx.request_repaint();
    }
}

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
    wake_ui();
    visible
}

/// Временно снимает/возвращает окно поверх всех окон.
///
/// Нужно на время системного диалога выбора папки: иначе always-on-top окно
/// приложения перекрывает диалог и выбрать каталог невозможно.
pub fn set_topmost(topmost: bool) {
    // SAFETY: FindWindowW только читает строку; SetWindowPos меняет z-order.
    let hwnd = unsafe { find_window() };
    if hwnd.is_null() {
        return;
    }
    unsafe {
        SetWindowPos(
            hwnd,
            if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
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
    wake_ui();
    true
}

/// Показать окно из трея, не запрашивая сброс открытой панели настроек/индекса
/// (в отличие от хоткея/пункта «Поиск»).
pub fn show_window_preserve_panel() -> bool {
    // SAFETY: FindWindowW только читает строку заголовка.
    let hwnd = unsafe { find_window() };
    if hwnd.is_null() {
        return false;
    }
    OS_VISIBLE.store(true, Ordering::SeqCst);
    FOCUS_PENDING.store(false, Ordering::SeqCst);
    // SAFETY: ShowWindow/SetForegroundWindow работают с найденным главным окном.
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
    wake_ui();
    true
}

/// Забирает флаг необходимости сфокусировать поле поиска после показа окна.
pub fn take_focus_request() -> bool {
    FOCUS_PENDING.swap(false, Ordering::SeqCst)
}

/// Текущая видимость OS-окна (для остановки перерисовки скрытого окна).
pub fn is_os_window_visible() -> bool {
    OS_VISIBLE.load(Ordering::SeqCst)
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
    wake_ui();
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
