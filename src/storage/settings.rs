//! Пользовательские настройки и корни индексации.
//!
//! Вынесено из `storage/mod.rs`: модель настроек, legacy `roots.json`, нормализация
//! и дедупликация путей, корни по умолчанию.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::tmp_path;

pub(super) const ROOTS_FILE: &str = "roots.json";
pub(super) const SETTINGS_FILE: &str = "settings.json";

/// Пользовательские настройки (папки для индексирования).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    /// Каталоги, которые индексируются (`poiskovik-cli index` без аргументов, GUI).
    #[serde(default)]
    pub roots: Vec<String>,
    /// Обновлять индекс автоматически при простое машины (GUI). По умолчанию — да.
    #[serde(default = "default_true")]
    pub auto_index: bool,
    /// Приостанавливать идущую индексацию при активности пользователя.
    /// По умолчанию выключено: скан идёт в фоне и не отменяется при работе.
    #[serde(default)]
    pub pause_on_active: bool,
    /// Тёмная тема интерфейса (GUI).
    #[serde(default)]
    pub dark_theme: bool,
    /// Расширенный синтаксис запроса: `И/ИЛИ/НЕ`, кавычки, операторы (GUI/веб).
    #[serde(default = "default_true")]
    pub advanced_query: bool,
    /// Не давать системе уходить в спящий режим, пока идёт индексация (GUI).
    #[serde(default = "default_true")]
    pub prevent_sleep: bool,
    /// Запускать приложение при входе в Windows (GUI/CLI autostart).
    #[serde(default = "default_true")]
    pub autostart: bool,
    /// Папки, выключенные из автоматического обновления (поиск по уже
    /// проиндексированным документам сохраняется).
    #[serde(default)]
    pub disabled_roots: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            auto_index: true,
            pause_on_active: false,
            dark_theme: false,
            advanced_query: true,
            prevent_sleep: true,
            autostart: true,
            disabled_roots: Vec::new(),
        }
    }
}

/// Корень выключен из обновления: сравниваем именно этот корень, без
/// наследования вложенным папкам — вложенные корни отключаются независимо.
pub fn root_is_disabled(disabled: &[String], root: &str) -> bool {
    let key = root_key(root);
    !key.is_empty() && disabled.iter().any(|d| root_key(d) == key)
}

/// Активные (обновляемые) корни: настройки минус выключенные папки.
///
/// Сравнение точное: выключение родительской папки не выключает отдельно
/// настроенный вложенный корень. Документы выключенных папок остаются в
/// индексе, но не пересканируются и не удаляются как пропавшие (см.
/// `streaming::index_folders_streaming_preserving`).
pub fn active_roots(roots: &[String], disabled: &[String]) -> Vec<String> {
    dedupe_roots(roots)
        .into_iter()
        .filter(|root| !root_is_disabled(disabled, root))
        .collect()
}

fn deepest_covering_root_len(roots: &[String], path: &str) -> Option<usize> {
    roots
        .iter()
        .filter(|root| root_covers(root, path))
        .map(|root| root_key(root).len())
        .max()
}

/// Путь относится к выключенной из обновления папке.
///
/// Учитывает вложенность: если внутри выключенного родителя отдельно включён
/// дочерний корень, файлы дочернего корня обновляются, а остальное содержимое
/// выключенного родителя сохраняется как есть. Если внутри активного родителя
/// выключен дочерний корень, его файлы не обновляются и сохраняются в индексе.
pub fn path_is_preserved(path: &str, active_roots: &[String], disabled_roots: &[String]) -> bool {
    let Some(disabled_len) = deepest_covering_root_len(disabled_roots, path) else {
        return false;
    };
    match deepest_covering_root_len(active_roots, path) {
        Some(active_len) => disabled_len > active_len,
        None => true,
    }
}

/// Время изменения `settings.json` (`None` — файла нет). Для кэша настроек в веб-сервере.
pub fn settings_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|m| m.modified().ok())
}

/// Читает настройки; при отсутствии/повреждении — пустые.
pub fn load_settings(dir: &Path) -> Settings {
    let Ok(bytes) = fs::read(dir.join(SETTINGS_FILE)) else {
        return Settings::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Сохраняет настройки атомарно.
pub fn save_settings(dir: &Path, settings: &Settings) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, SETTINGS_FILE);
    let payload = serde_json::to_vec_pretty(settings)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, payload)?;
    fs::rename(&tmp, dir.join(SETTINGS_FILE))?;
    Ok(())
}

/// Каталоги для индексации: настройки → legacy `roots.json`.
/// Выключенные из обновления папки (`Settings.disabled_roots`) не входят.
pub fn indexing_roots(dir: &Path) -> Vec<String> {
    let settings = load_settings(dir);
    if !settings.roots.is_empty() {
        return active_roots(&settings.roots, &settings.disabled_roots);
    }
    active_roots(&load_roots(dir), &settings.disabled_roots)
}

/// Корни локальных дисков (фиксированных и съёмных) без сетевых и CD-приводов.
#[cfg(windows)]
pub(super) fn local_drive_roots() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDriveStringsW};
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

    let mut buf: Vec<u16> = vec![0; 256];
    let len = loop {
        // SAFETY: buf — валидный буфер; API пишет NUL-разделённые строки.
        let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
        if len == 0 {
            return Vec::new();
        }
        let len = len as usize;
        if len < buf.len() {
            break len;
        }
        buf.resize(len + 1, 0);
    };
    let mut roots = Vec::new();
    for raw in buf[..len].split(|&c| c == 0) {
        if raw.is_empty() {
            continue;
        }
        let name = String::from_utf16_lossy(raw);
        let mut wide: Vec<u16> = raw.to_vec();
        wide.push(0);
        // SAFETY: wide — NUL-терминированная строка вида `C:\`.
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if (kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE) && Path::new(&name).is_dir() {
            roots.push(name);
        }
    }
    roots
}

/// Нормализует корень сканирования: убирает пробелы/кавычки и лишние хвостовые
/// разделители, заменяет `/` на `\` в Windows, а `C:` и `C:\` приводит к `C:\`.
pub fn normalize_root_path(path: &str) -> String {
    let mut s = path.trim().trim_matches('"').trim().to_string();
    if s.is_empty() || s.contains("://") {
        return s;
    }
    #[cfg(windows)]
    {
        let replaced = s.replace('/', "\\");
        let unc = replaced.starts_with("\\\\");
        let mut collapsed = String::with_capacity(replaced.len());
        let mut prev_sep = false;
        for (idx, ch) in replaced.chars().enumerate() {
            if ch == '\\' {
                if prev_sep && !(unc && idx < 2) {
                    continue;
                }
                prev_sep = true;
            } else {
                prev_sep = false;
            }
            collapsed.push(ch);
        }
        s = collapsed;
        while s.len() > 1 && s.ends_with('\\') && !(s.len() == 3 && s.as_bytes()[1] == b':') {
            s.pop();
        }
        let b = s.as_bytes();
        if s.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            s.push('\\');
        }
    }
    #[cfg(not(windows))]
    {
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
    }
    s
}

/// Ключ сравнения корней: нормализованный путь в нижнем регистре в Windows.
pub fn root_key(path: &str) -> String {
    let norm = normalize_root_path(path);
    if cfg!(windows) {
        norm.to_lowercase()
    } else {
        norm
    }
}

/// Убирает пустые и точные дубликаты корней (с учётом регистра, `/` и `\`,
/// хвостовых разделителей и `C:`/`C:\`), сохраняя порядок первого вхождения.
/// Вложенные корни не схлопываются: это делает обход (`crawl`).
pub fn dedupe_roots(roots: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(roots.len());
    for root in roots {
        let norm = normalize_root_path(root);
        if norm.is_empty() {
            continue;
        }
        let key = if cfg!(windows) {
            norm.to_lowercase()
        } else {
            norm.clone()
        };
        if seen.insert(key) {
            out.push(norm);
        }
    }
    out
}

/// [`root_covers`] для документа Outlook `pst://<путь>#<id>` проверяет
/// покрытие по исходному файлу PST/OST.
fn strip_outlook_document_path(path: &str) -> &str {
    let Some(rest) = path.strip_prefix("pst://") else {
        return path;
    };
    match rest.rsplit_once('#') {
        Some((file, id)) if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => file,
        _ => rest,
    }
}

/// `parent` совпадает с `child` или является его родительским каталогом.
pub fn root_covers(parent: &str, child: &str) -> bool {
    let child = strip_outlook_document_path(child);
    let p = root_key(parent);
    let c = root_key(child);
    if p.is_empty() || c.is_empty() {
        return false;
    }
    if p == c {
        return true;
    }
    if !c.starts_with(&p) {
        return false;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    if p.ends_with(sep) {
        c.len() > p.len()
    } else {
        c[p.len()..].starts_with(sep)
    }
}

/// Корни по умолчанию для первой настройки: все локальные диски (без сетевых
/// и CD-приводов) и отдельно папка пользователя.
///
/// Системные каталоги Windows (`Windows`, `Program Files`, `ProgramData` и т. п.)
/// пропускаются сканером (`DEFAULT_SKIP_DIRS` + скрытые системные объекты).
/// Папка пользователя вложена в системный диск и при обходе схлопывается
/// (`crawl::dedupe_nested_roots`), чтобы не сканировать дважды, но в списке
/// настроек показывается отдельным пунктом.
pub fn default_index_roots() -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();

    #[cfg(windows)]
    {
        roots.extend(local_drive_roots());
        // Если перечисление дисков недоступно — хотя бы системный диск.
        if roots.is_empty() {
            if let Some(drive) = std::env::var_os("SystemDrive") {
                let mut root = drive
                    .to_string_lossy()
                    .trim_end_matches(['\\', '/'])
                    .to_string();
                root.push('\\');
                if Path::new(&root).is_dir() {
                    roots.push(root);
                }
            } else if Path::new("C:\\").is_dir() {
                roots.push("C:\\".to_string());
            }
        }
    }

    if let Some(home) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
        })
        && home.is_dir()
    {
        roots.push(home.display().to_string());
    }
    dedupe_roots(&roots)
}

/// Документы внешних источников (веб/почта), а не файлового скана.
pub fn is_external_source(path: &str) -> bool {
    path.contains("://")
}

/// Сохраняет список корней последней индексации (legacy; новые коды пишут settings).
pub fn save_roots(dir: &Path, roots: &[String]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = tmp_path(dir, ROOTS_FILE);
    let payload =
        serde_json::to_vec(roots).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, payload)?;
    fs::rename(&tmp, dir.join(ROOTS_FILE))?;
    Ok(())
}

/// Загружает список корней последней индексации (пусто, если нет).
pub fn load_roots(dir: &Path) -> Vec<String> {
    let path = dir.join(ROOTS_FILE);
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}
