//! Автозапуск «Поисковика» при входе в Windows (`HKCU\...\CurrentVersion\Run`).
//!
//! Используется GUI (настройки и синхронизация при старте установленной копии)
//! и CLI (`poiskovik-cli autostart on|off|status`).

use std::path::{Path, PathBuf};

/// Имя значения в ключе `Run`.
pub const VALUE_NAME: &str = "poiskovik";

/// Исполняемый файл, который нужно прописать в автозапуск.
///
/// Если запущен `poiskovik-cli.exe`, рядом ищется GUI `poiskovik.exe`.
pub fn launch_executable() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("не удалось определить путь программы: {e}"))?;
    let stem = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem == "poiskovik-cli"
        && let Some(dir) = exe.parent()
    {
        let gui = dir.join("poiskovik.exe");
        if gui.is_file() {
            return Ok(gui);
        }
    }
    Ok(exe)
}

/// Команда для значения `Run`: путь к exe всегда в кавычках (пути с пробелами).
pub fn command_for_exe(exe: &Path) -> String {
    let s = exe.display().to_string();
    if s.starts_with('"') && s.ends_with('"') {
        s
    } else {
        format!("\"{s}\"")
    }
}

/// Включает автозапуск для указанного exe.
pub fn enable_for(exe: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        win::set_value(VALUE_NAME, &command_for_exe(exe))
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("автозапуск поддерживается только в Windows".to_string())
    }
}

/// Включает автозапуск текущего приложения (для CLI — соседнего GUI).
pub fn enable() -> Result<(), String> {
    let exe = launch_executable()?;
    enable_for(&exe)
}

/// Выключает автозапуск (удаляет значение из `Run`).
pub fn disable() -> Result<(), String> {
    #[cfg(windows)]
    {
        win::delete_value(VALUE_NAME)
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

/// Включает или выключает автозапуск текущего приложения.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    if enabled { enable() } else { disable() }
}

/// Команда, прописанная в `Run` для `poiskovik`, если автозапуск включён.
pub fn stored_command() -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        win::query_value(VALUE_NAME)
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// Включён ли автозапуск «Поисковика».
pub fn is_enabled() -> bool {
    stored_command().ok().flatten().is_some()
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
        RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: ключ открыт RegOpenKeyExW и закрывается один раз.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open_run(access: u32) -> Result<Key, String> {
        let sub = wide(RUN_SUBKEY);
        let mut hkey: HKEY = std::ptr::null_mut();
        // SAFETY: sub — валидная NUL-терминированная строка; hkey получает открытый ключ.
        let status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, access, &mut hkey) };
        if status != ERROR_SUCCESS {
            return Err(format!(
                "не удалось открыть HKCU\\{RUN_SUBKEY} (код {status})"
            ));
        }
        Ok(Key(hkey))
    }

    pub(super) fn set_value(name: &str, command: &str) -> Result<(), String> {
        let key = open_run(KEY_SET_VALUE | KEY_QUERY_VALUE)?;
        let name_w = wide(name);
        let data = wide(command);
        let bytes: &[u8] = unsafe {
            // SAFETY: data — непрерывный буфер u16; байтовое представление читается
            // только на время вызова RegSetValueExW.
            std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2)
        };
        // SAFETY: ключ и строки валидны; bytes — UTF-16LE с завершающим NUL.
        let status = unsafe {
            RegSetValueExW(
                key.0,
                name_w.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("RegSetValueExW: код {status}"))
        }
    }

    pub(super) fn query_value(name: &str) -> Result<Option<String>, String> {
        let key = open_run(KEY_QUERY_VALUE)?;
        let name_w = wide(name);
        let mut ty: u32 = 0;
        let mut len: u32 = 0;
        // SAFETY: первый вызов узнаёт размер буфера; указатель данных null допустим.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name_w.as_ptr(),
                std::ptr::null(),
                &mut ty,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(format!("RegQueryValueExW (размер): код {status}"));
        }
        let mut buf = vec![0u8; len as usize + 2];
        let mut len2 = buf.len() as u32;
        // SAFETY: буфер достаточного размера; ключ и имя валидны.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name_w.as_ptr(),
                std::ptr::null(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut len2,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(format!("RegQueryValueExW (чтение): код {status}"));
        }
        if len2 == 0 {
            return Ok(Some(String::new()));
        }
        let mut units: Vec<u16> = Vec::with_capacity(len2 as usize / 2);
        for pair in buf[..len2 as usize].as_chunks::<2>().0 {
            let c = u16::from_le_bytes(*pair);
            if c == 0 {
                break;
            }
            units.push(c);
        }
        Ok(Some(String::from_utf16_lossy(&units)))
    }

    pub(super) fn delete_value(name: &str) -> Result<(), String> {
        let key = open_run(KEY_SET_VALUE)?;
        let name_w = wide(name);
        // SAFETY: ключ открыт с KEY_SET_VALUE, имя — валидная строка.
        let status = unsafe { RegDeleteValueW(key.0, name_w.as_ptr()) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW: код {status}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_quotes_exe_path() {
        assert_eq!(
            command_for_exe(Path::new(r"C:\Program Files\Poiskovik\poiskovik.exe")),
            r#""C:\Program Files\Poiskovik\poiskovik.exe""#
        );
        assert_eq!(
            command_for_exe(Path::new(r"C:\Poiskovik\poiskovik.exe")),
            r#""C:\Poiskovik\poiskovik.exe""#
        );
    }

    #[cfg(windows)]
    #[test]
    fn registry_value_roundtrip() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let name = format!("poiskovik-test-{}-{unique}", std::process::id());
        let cmd = r#""C:\Program Files\Poiskovik\poiskovik.exe""#;
        win::set_value(&name, cmd).expect("запись тестового значения автозапуска");
        let got = win::query_value(&name).expect("чтение тестового значения");
        assert_eq!(got.as_deref(), Some(cmd));
        win::delete_value(&name).expect("удаление тестового значения");
        assert_eq!(
            win::query_value(&name).expect("повторное чтение"),
            None,
            "после удаления значения быть не должно"
        );
    }
}
