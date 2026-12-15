//! Запись паник в лог: `<индекс>/panic.log`.
//!
//! Нужна, чтобы «программа упала при индексации» можно было разобрать: в лог попадают
//! сообщение, место и стек. Индексатор ловит паники парсеров (`guarded`), поэтому сюда
//! пишут только необработанные — те, что действительно роняют процесс.

use std::io::Write;
use std::path::Path;

/// Ставит хук паники, пишущий в `dir/panic.log` (дописывает, не перезаписывает).
///
/// Вызывать один раз при старте процесса; повторный вызов просто заменит хук.
pub fn install(dir: &Path) {
    let path = dir.join("panic.log");
    let _ = std::fs::create_dir_all(dir);
    std::panic::set_hook(Box::new(move |info| {
        // Не паникуем внутри хука: любые ошибки записи игнорируем.
        let backtrace = std::backtrace::Backtrace::force_capture();
        let mut text = String::new();
        text.push_str("=== panic ===\n");
        text.push_str(&format!("thread: {:?}\n", std::thread::current().name()));
        text.push_str(&format!("info:   {info}\n"));
        text.push_str(&format!("time:   {:?}\n", std::time::SystemTime::now()));
        text.push_str("backtrace:\n");
        text.push_str(&format!("{backtrace}\n\n"));
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = file.write_all(text.as_bytes());
            let _ = file.flush();
        }
        // Стандартный вывод тоже оставляем (консоль/лог IDE).
        eprintln!("{info}");
    }));
}
