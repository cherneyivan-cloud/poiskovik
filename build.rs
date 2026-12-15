//! Встраивает иконку и сведения о версии в `.exe` (Windows).
//!
//! Использует `winresource` (обёртка над `rc.exe`); на не-Windows хостах и при
//! отсутствии SDK просто пропускается — сборка не ломается.

fn main() {
    println!("cargo:rerun-if-changed=assets/poiskovik.ico");

    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let host = std::env::var("HOST").unwrap_or_default();
    if target != "windows" || !host.contains("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/poiskovik.ico");
    res.set("ProductName", "Поисковик");
    res.set("FileDescription", "Поисковик — поиск по файлам");
    res.set("LegalCopyright", "Поисковик");
    // Ошибки ресурсов не должны валить сборку (нет rc.exe и т. п.).
    let _ = res.compile();
}
