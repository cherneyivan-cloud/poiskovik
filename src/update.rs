//! Проверка и установка обновлений приложения по последнему GitHub-релизу.
//!
//! Используется GUI при запуске: в фоновом потоке запрашивается
//! `releases/latest` репозитория `cherneyivan-cloud/poiskovik`, версия
//! сравнивается с `CARGO_PKG_VERSION`, и при наличии более новой показывается
//! кнопка скачивания. По нажатию архив обновления скачивается через WinHTTP,
//! из него извлекается `poiskovik.exe`, а затем вспомогательный скрипт
//! заменяет текущий файл после выхода программы и перезапускает её.
//! Сетевые ошибки не влияют на работу приложения.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Репозиторий, в котором публикуются релизы приложения.
pub const RELEASE_OWNER: &str = "cherneyivan-cloud";
pub const RELEASE_REPO: &str = "poiskovik";
pub const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/cherneyivan-cloud/poiskovik/releases/latest";

/// Максимальный размер JSON-ответа GitHub API.
const MAX_RELEASE_JSON: usize = 512 * 1024;
/// Максимальный размер скачиваемого архива обновления.
const MAX_UPDATE_BYTES: usize = 256 * 1024 * 1024;

/// Найденное более новое обновление.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Нормализованная версия без ведущего `v` (например, `0.2.19`).
    pub version: String,
    /// Исходный тег релиза (`v0.2.19`).
    pub tag: String,
    /// Страница релиза на GitHub.
    pub url: String,
    /// Дата публикации (если есть).
    pub published_at: Option<String>,
    /// Описание изменений (тело релиза).
    pub notes: String,
    /// Имя файла обновления во вложениях релиза (обычно zip).
    pub asset_name: Option<String>,
    /// Прямая ссылка на скачивание файла обновления.
    pub asset_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReleaseJson {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Debug, Deserialize)]
struct AssetJson {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
}

/// Убирает ведущие `v`/`V` и хвостовой мусор из тега версии.
pub fn normalize_version(tag: &str) -> String {
    tag.trim()
        .trim_start_matches(['v', 'V'])
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

fn version_parts(version: &str) -> Option<Vec<u64>> {
    let v = normalize_version(version);
    if v.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for raw in v.split('.') {
        let digits: String = raw.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        parts.push(digits.parse::<u64>().ok()?);
    }
    Some(parts)
}

/// Сравнивает версии: `latest` строго новее `current` (числовые компоненты).
pub fn is_newer(current: &str, latest: &str) -> bool {
    let Some(cur) = version_parts(current) else {
        return false;
    };
    let Some(lat) = version_parts(latest) else {
        return false;
    };
    let len = cur.len().max(lat.len());
    for i in 0..len {
        let a = cur.get(i).copied().unwrap_or(0);
        let b = lat.get(i).copied().unwrap_or(0);
        if b != a {
            return b > a;
        }
    }
    false
}

fn select_asset<'a>(assets: &'a [AssetJson], version: &str) -> Option<&'a AssetJson> {
    let usable = |a: &&AssetJson| !a.browser_download_url.trim().is_empty();
    let exact_zip = format!("poiskovik-{version}-win64.zip");
    assets
        .iter()
        .filter(usable)
        .find(|a| a.name.eq_ignore_ascii_case(&exact_zip))
        .or_else(|| {
            assets.iter().filter(usable).find(|a| {
                let low = a.name.to_ascii_lowercase();
                low.ends_with("-win64.zip")
            })
        })
        .or_else(|| {
            assets
                .iter()
                .filter(usable)
                .find(|a| a.name.eq_ignore_ascii_case("poiskovik.exe"))
        })
}

/// Разбирает JSON последнего релиза GitHub и возвращает обновление, если оно новее `current`.
pub fn parse_latest_release(json: &str, current: &str) -> Result<Option<UpdateInfo>, String> {
    let release: ReleaseJson =
        serde_json::from_str(json).map_err(|e| format!("некорректный ответ GitHub: {e}"))?;
    let version = normalize_version(&release.tag_name);
    if version.is_empty() {
        return Ok(None);
    }
    if !is_newer(current, &version) {
        return Ok(None);
    }
    let url = if release.html_url.trim().is_empty() {
        format!("https://github.com/{RELEASE_OWNER}/{RELEASE_REPO}/releases/latest")
    } else {
        release.html_url
    };
    let (asset_name, asset_url) = match select_asset(&release.assets, &version) {
        Some(asset) => (
            Some(asset.name.clone()),
            Some(asset.browser_download_url.clone()),
        ),
        None => {
            // Если API не вернул вложения, пробуем стандартное имя архива релиза.
            let name = format!("poiskovik-{version}-win64.zip");
            let download = format!(
                "https://github.com/{RELEASE_OWNER}/{RELEASE_REPO}/releases/download/{}/{name}",
                release.tag_name.trim()
            );
            (Some(name), Some(download))
        }
    };
    Ok(Some(UpdateInfo {
        version,
        tag: release.tag_name,
        url,
        published_at: release.published_at,
        notes: release.body.unwrap_or_default(),
        asset_name,
        asset_url,
    }))
}

/// Проверяет наличие обновления (сетевой запрос к GitHub).
///
/// `GDESKTOP_NO_UPDATE_CHECK=1` отключает проверку (например, для тестов/офлайна).
pub fn check_for_update(current: &str) -> Result<Option<UpdateInfo>, String> {
    if std::env::var_os("GDESKTOP_NO_UPDATE_CHECK").is_some_and(|v| v != "0" && !v.is_empty()) {
        return Ok(None);
    }
    let body = http_get_latest_release()?;
    parse_latest_release(&body, current)
}

/// Папка для скачанных файлов обновления: `%LOCALAPPDATA%\poiskovik\update`.
pub fn update_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("poiskovik")
        .join("update")
}

/// Скачивает архив обновления и извлекает из него `poiskovik.exe`.
///
/// Возвращает путь к подготовленному exe во временной папке обновления.
pub fn download_update(info: &UpdateInfo) -> Result<PathBuf, String> {
    let url = info
        .asset_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "в релизе нет ссылки на файл обновления".to_string())?;
    let dir = update_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("не удалось создать {}: {e}", dir.display()))?;
    let zip_name = info
        .asset_name
        .as_deref()
        .and_then(|n| Path::new(n).file_name())
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && n.to_ascii_lowercase().ends_with(".zip"))
        .unwrap_or("poiskovik-update.zip")
        .to_string();
    let zip_path = dir.join(&zip_name);
    let _ = std::fs::remove_file(&zip_path);
    let result = (|| {
        http_download(url, &zip_path, MAX_UPDATE_BYTES)?;
        extract_update_exe(&zip_path, &dir)
    })();
    let _ = std::fs::remove_file(&zip_path);
    result
}

/// Извлекает `poiskovik.exe` из zip-архива обновления.
pub fn extract_update_exe(zip_path: &Path, dir: &Path) -> Result<PathBuf, String> {
    use std::io::{Read as _, Write as _};

    let file = std::fs::File::open(zip_path)
        .map_err(|e| format!("не удалось открыть архив обновления: {e}"))?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| format!("некорректный архив обновления: {e}"))?;
    let mut found = None;
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            let name = entry.name().replace('\\', "/");
            let base = name.rsplit('/').next().unwrap_or("");
            if base.eq_ignore_ascii_case("poiskovik.exe") {
                found = Some(i);
                break;
            }
        }
    }
    let index = found.ok_or_else(|| "в архиве обновления нет poiskovik.exe".to_string())?;
    let entry = archive
        .by_index(index)
        .map_err(|e| format!("не удалось прочитать poiskovik.exe из архива: {e}"))?;
    let tmp = dir.join("poiskovik.exe.tmp");
    let target = dir.join("poiskovik.exe");
    {
        let mut out = std::fs::File::create(&tmp)
            .map_err(|e| format!("не удалось создать {}: {e}", tmp.display()))?;
        let mut limited = entry.take(MAX_UPDATE_BYTES as u64 + 1);
        let copied = std::io::copy(&mut limited, &mut out)
            .map_err(|e| format!("ошибка распаковки обновления: {e}"))?;
        out.flush()
            .map_err(|e| format!("ошибка записи обновления: {e}"))?;
        if copied == 0 || copied > MAX_UPDATE_BYTES as u64 {
            let _ = std::fs::remove_file(&tmp);
            return Err("недопустимый размер poiskovik.exe в архиве".to_string());
        }
    }
    let mut head = [0u8; 2];
    if std::fs::File::open(&tmp)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_err()
        || &head != b"MZ"
    {
        let _ = std::fs::remove_file(&tmp);
        return Err("файл обновления не является исполняемым файлом Windows".to_string());
    }
    let _ = std::fs::remove_file(&target);
    std::fs::rename(&tmp, &target)
        .map_err(|e| format!("не удалось подготовить {}: {e}", target.display()))?;
    Ok(target)
}

/// Создаёт текст PowerShell-скрипта, который дожидается выхода программы,
/// заменяет её exe на `new_exe` и запускает обновлённую программу.
pub fn build_update_script(current_exe: &Path, new_exe: &Path) -> String {
    fn ps_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }
    let current = ps_quote(&current_exe.display().to_string());
    let new = ps_quote(&new_exe.display().to_string());
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         Start-Sleep -Milliseconds 800\r\n\
         $src = {new}\r\n\
         $dst = {current}\r\n\
         $ok = $false\r\n\
         for ($i = 0; $i -lt 80; $i++) {{\r\n\
         \x20   try {{\r\n\
         \x20       Copy-Item -LiteralPath $src -Destination $dst -Force -ErrorAction Stop\r\n\
         \x20       $ok = $true\r\n\
         \x20       break\r\n\
         \x20   }} catch {{\r\n\
         \x20       Start-Sleep -Milliseconds 250\r\n\
         \x20   }}\r\n\
         }}\r\n\
         if ($ok) {{\r\n\
         \x20   Start-Process -FilePath $dst\r\n\
         \x20   Remove-Item -LiteralPath $src -Force -ErrorAction SilentlyContinue\r\n\
         }}\r\n\
         Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue\r\n"
    )
}

/// Запускает фоновый скрипт замены текущего exe и перезапуска.
///
/// Вызывающий должен сразу завершить процесс (`std::process::exit(0)`),
/// иначе скрипт не сможет перезаписать запущенный файл.
#[cfg(windows)]
pub fn install_update_and_restart(new_exe: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let current_exe = std::env::current_exe()
        .map_err(|e| format!("не удалось определить путь программы: {e}"))?;
    if !new_exe.is_file() {
        return Err("скачанный файл обновления не найден".to_string());
    }
    let dir = update_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("не удалось создать {}: {e}", dir.display()))?;
    let script_path = dir.join(format!("apply-update-{}.ps1", std::process::id()));
    let script = build_update_script(&current_exe, new_exe);
    // BOM нужен Windows PowerShell 5.1, чтобы корректно читать кириллицу в путях.
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(script.as_bytes());
    std::fs::write(&script_path, bytes)
        .map_err(|e| format!("не удалось записать скрипт обновления: {e}"))?;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("не удалось запустить установку обновления: {e}"))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn install_update_and_restart(_new_exe: &Path) -> Result<(), String> {
    Err("автоматическая установка обновлений поддерживается только в Windows-сборке".to_string())
}

#[cfg(windows)]
fn http_get_latest_release() -> Result<String, String> {
    http_get_to_string(
        LATEST_RELEASE_URL,
        Some("Accept: application/vnd.github+json\r\n"),
        MAX_RELEASE_JSON,
    )
}

#[cfg(not(windows))]
fn http_get_latest_release() -> Result<String, String> {
    Err("проверка обновлений доступна только в Windows-сборке".into())
}

#[cfg(windows)]
fn http_get_to_string(
    url: &str,
    headers: Option<&str>,
    max_bytes: usize,
) -> Result<String, String> {
    let mut body: Vec<u8> = Vec::new();
    http_get(url, headers, max_bytes, &mut |chunk| {
        body.extend_from_slice(chunk);
        Ok(())
    })?;
    String::from_utf8(body).map_err(|e| format!("ответ GitHub не UTF-8: {e}"))
}

#[cfg(windows)]
fn http_download(url: &str, dest: &Path, max_bytes: usize) -> Result<(), String> {
    use std::io::Write as _;

    let file = std::fs::File::create(dest)
        .map_err(|e| format!("не удалось создать {}: {e}", dest.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    let result = http_get(url, None, max_bytes, &mut |chunk| {
        writer
            .write_all(chunk)
            .map_err(|e| format!("ошибка записи {}: {e}", dest.display()))
    });
    let flush = writer
        .flush()
        .map_err(|e| format!("ошибка записи {}: {e}", dest.display()));
    match result.and(flush) {
        Ok(()) => Ok(()),
        Err(e) => {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            Err(e)
        }
    }
}

#[cfg(not(windows))]
fn http_download(_url: &str, _dest: &Path, _max_bytes: usize) -> Result<(), String> {
    Err("загрузка обновлений доступна только в Windows-сборке".into())
}

#[cfg(windows)]
fn http_get(
    url: &str,
    headers: Option<&str>,
    max_bytes: usize,
    on_chunk: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTP_PORT, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
        WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
        WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
        WinHttpSetTimeouts,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle создан WinHttp* и закрывается один раз в Drop.
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("неподдерживаемый URL: {url}"));
    };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let default_port = if secure {
        INTERNET_DEFAULT_HTTPS_PORT
    } else {
        INTERNET_DEFAULT_HTTP_PORT
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => match p.parse::<u16>() {
            Ok(port) => (h, port),
            Err(_) => (host_port, default_port),
        },
        None => (host_port, default_port),
    };
    if host.is_empty() {
        return Err(format!("некорректный URL: {url}"));
    }

    let agent = wide(concat!("Poiskovik/", env!("CARGO_PKG_VERSION")));
    let verb = wide("GET");
    let host_w = wide(host);
    let path_w = wide(path);

    // SAFETY: все строки — валидные NUL-терминированные UTF-16 буферы; WinHTTP-дескрипторы
    // закрываются RAII-обёрткой Handle.
    unsafe {
        let session = Handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen не удался".into());
        }
        let _ = WinHttpSetTimeouts(session.0, 5000, 8000, 8000, 15000);
        // GitHub отдаёт вложения релиза через редирект на objects.githubusercontent.com.
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&policy as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
        let connect = Handle(WinHttpConnect(session.0, host_w.as_ptr(), port, 0));
        if connect.0.is_null() {
            return Err("WinHttpConnect не удался".into());
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            if secure { WINHTTP_FLAG_SECURE } else { 0 },
        ));
        if request.0.is_null() {
            return Err("WinHttpOpenRequest не удался".into());
        }
        let header_w = headers.map(wide);
        let (header_ptr, header_len) = match &header_w {
            Some(h) => (h.as_ptr(), u32::MAX),
            None => (std::ptr::null(), 0),
        };
        if WinHttpSendRequest(request.0, header_ptr, header_len, std::ptr::null(), 0, 0, 0) == 0 {
            return Err("WinHttpSendRequest не удался".into());
        }
        if WinHttpReceiveResponse(request.0, std::ptr::null_mut()) == 0 {
            return Err("WinHttpReceiveResponse не удался".into());
        }
        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast::<c_void>(),
            &mut status_len,
            std::ptr::null_mut(),
        );
        if status != 200 {
            return Err(format!("GitHub API ответил HTTP {status}"));
        }
        let mut total = 0usize;
        loop {
            let mut available: u32 = 0;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 {
                return Err("WinHttpQueryDataAvailable не удался".into());
            }
            if available == 0 {
                break;
            }
            let want = (available as usize).min(64 * 1024);
            let mut buf = vec![0u8; want];
            let mut read: u32 = 0;
            if WinHttpReadData(
                request.0,
                buf.as_mut_ptr().cast::<c_void>(),
                want as u32,
                &mut read,
            ) == 0
            {
                return Err("WinHttpReadData не удался".into());
            }
            if read == 0 {
                break;
            }
            total += read as usize;
            if total > max_bytes {
                return Err("ответ GitHub слишком большой".into());
            }
            on_chunk(&buf[..read as usize])?;
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn http_get_to_string(
    _url: &str,
    _headers: Option<&str>,
    _max_bytes: usize,
) -> Result<String, String> {
    Err("проверка обновлений доступна только в Windows-сборке".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_handles_v_prefix_and_padding() {
        assert!(is_newer("0.2.18", "0.2.19"));
        assert!(is_newer("0.2.18", "v0.3.0"));
        assert!(is_newer("0.2.18", "0.2.18.1"));
        assert!(!is_newer("0.2.18", "0.2.18"));
        assert!(!is_newer("0.2.18", "v0.2.18"));
        assert!(!is_newer("0.2.18", "0.2.17"));
        assert!(!is_newer("0.2.18", "not-a-version"));
        assert_eq!(normalize_version(" V0.2.19 "), "0.2.19");
    }

    #[test]
    fn parse_release_json_reports_only_newer() {
        let json = r#"{
            "tag_name": "v0.2.19",
            "html_url": "https://github.com/cherneyivan-cloud/poiskovik/releases/tag/v0.2.19",
            "published_at": "2026-12-16T10:00:00Z",
            "body": "исправления"
        }"#;
        let newer = parse_latest_release(json, "0.2.18").unwrap().unwrap();
        assert_eq!(newer.version, "0.2.19");
        assert_eq!(newer.tag, "v0.2.19");
        assert_eq!(
            newer.url,
            "https://github.com/cherneyivan-cloud/poiskovik/releases/tag/v0.2.19"
        );
        assert_eq!(newer.notes, "исправления");
        assert_eq!(
            newer.asset_url.as_deref(),
            Some(
                "https://github.com/cherneyivan-cloud/poiskovik/releases/download/v0.2.19/poiskovik-0.2.19-win64.zip"
            )
        );
        assert!(parse_latest_release(json, "0.2.19").unwrap().is_none());
        assert!(parse_latest_release(json, "0.2.20").unwrap().is_none());
        assert!(parse_latest_release("{broken", "0.2.18").is_err());
    }

    #[test]
    fn parse_release_json_picks_zip_asset() {
        let json = r#"{
            "tag_name": "v0.2.22",
            "html_url": "https://github.com/cherneyivan-cloud/poiskovik/releases/tag/v0.2.22",
            "assets": [
                {"name": "poiskovik-0.2.22.msi", "browser_download_url": "https://example.com/a.msi"},
                {"name": "poiskovik-0.2.22-win64.zip", "browser_download_url": "https://example.com/a.zip"}
            ]
        }"#;
        let info = parse_latest_release(json, "0.2.21").unwrap().unwrap();
        assert_eq!(
            info.asset_name.as_deref(),
            Some("poiskovik-0.2.22-win64.zip")
        );
        assert_eq!(info.asset_url.as_deref(), Some("https://example.com/a.zip"));
    }

    #[test]
    fn parse_release_json_falls_back_to_releases_latest_url() {
        let json = r#"{"tag_name":"0.3.0"}"#;
        let info = parse_latest_release(json, "0.2.18").unwrap().unwrap();
        assert_eq!(
            info.url,
            "https://github.com/cherneyivan-cloud/poiskovik/releases/latest"
        );
    }

    #[test]
    fn extract_update_exe_reads_zip_archive() {
        use std::io::Write as _;

        let dir = std::env::temp_dir().join("poiskovik_update_extract_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("update.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
            zw.start_file("docs/README.md", opts).unwrap();
            zw.write_all(b"readme").unwrap();
            zw.start_file("poiskovik.exe", opts).unwrap();
            zw.write_all(b"MZ fake exe payload").unwrap();
            zw.finish().unwrap();
        }
        let exe = extract_update_exe(&zip_path, &dir).unwrap();
        assert_eq!(exe, dir.join("poiskovik.exe"));
        assert!(std::fs::read(&exe).unwrap().starts_with(b"MZ"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_script_quotes_paths_and_restarts_target() {
        let script = build_update_script(
            Path::new(r"C:\Users\O'Brien\AppData\Local\poiskovik\poiskovik.exe"),
            Path::new(r"C:\Users\O'Brien\AppData\Local\poiskovik\update\poiskovik.exe"),
        );
        assert!(
            script.contains(r"$dst = 'C:\Users\O''Brien\AppData\Local\poiskovik\poiskovik.exe'")
        );
        assert!(
            script.contains(
                r"$src = 'C:\Users\O''Brien\AppData\Local\poiskovik\update\poiskovik.exe'"
            )
        );
        assert!(script.contains("Copy-Item -LiteralPath $src -Destination $dst -Force"));
        assert!(script.contains("Start-Process -FilePath $dst"));
    }
}
