//! Диагностика памяти (Windows): сколько занимает процесс, для отладки индексации.

/// Занятая память процесса в мегабайтах (WorkingSet). `None` на других ОС.
#[cfg(windows)]
pub fn working_set_mb() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: структура инициализирована и её размер передан в cb; вызов только читает.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (ok != 0).then_some(counters.WorkingSetSize as u64 / (1024 * 1024))
}

#[cfg(not(windows))]
pub fn working_set_mb() -> Option<u64> {
    None
}

/// Всего физической памяти машины в мегабайтах (Windows; иначе — `None`).
#[cfg(windows)]
pub fn total_ram_mb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: структура инициализирована и её размер передан в dwLength.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    (ok != 0).then_some(status.ullTotalPhys / (1024 * 1024))
}

#[cfg(not(windows))]
pub fn total_ram_mb() -> Option<u64> {
    None
}

/// Печатает фазу и занятую память, если включён `GDESKTOP_MEM_DEBUG=1`.
///
/// Пишет в stderr и в файл `%TEMP%/poiskovik-mem.log` — GUI-сборка без консоли, и
/// stderr там теряется.
pub fn debug(stage: &str) {
    if std::env::var_os("GDESKTOP_MEM_DEBUG").is_none() {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = match working_set_mb() {
        Some(mb) => format!("[{now}] [mem] {stage}: {mb} MB"),
        None => format!("[{now}] [mem] {stage}: n/a"),
    };
    eprintln!("{line}");
    let path = std::env::temp_dir().join("poiskovik-mem.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write as _;
        let _ = writeln!(f, "{line}");
    }
}
