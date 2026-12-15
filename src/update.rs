//! Проверка обновлений приложения по последнему GitHub-релизу.
//!
//! Используется GUI при запуске: в фоновом потоке запрашивается
//! `releases/latest` репозитория `cherneyivan-cloud/poiskovik`, версия
//! сравнивается с `CARGO_PKG_VERSION`, и при наличии более новой показывается
//! кнопка скачивания. Сетевые ошибки не влияют на работу приложения.

use serde::Deserialize;

/// Репозиторий, в котором публикуются релизы приложения.
pub const RELEASE_OWNER: &str = "cherneyivan-cloud";
pub const RELEASE_REPO: &str = "poiskovik";
pub const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/cherneyivan-cloud/poiskovik/releases/latest";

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
    Ok(Some(UpdateInfo {
        version,
        tag: release.tag_name,
        url,
        published_at: release.published_at,
        notes: release.body.unwrap_or_default(),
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

#[cfg(windows)]
fn http_get_latest_release() -> Result<String, String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
        WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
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

    let agent = wide(concat!("Poiskovik/", env!("CARGO_PKG_VERSION")));
    let host = wide("api.github.com");
    let verb = wide("GET");
    let path = wide("/repos/cherneyivan-cloud/poiskovik/releases/latest");

    // SAFETY: все строки — валидные NUL-терминированные UTF-16 массивы, живущие
    // до конца соответствующих вызовов; WinHTTP-дескрипторы закрываются RAII.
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
        // Не даём проверке обновлений подвешивать фоновый поток при плохой сети.
        let _ = WinHttpSetTimeouts(session.0, 3000, 5000, 5000, 8000);
        let connect = Handle(WinHttpConnect(
            session.0,
            host.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if connect.0.is_null() {
            return Err("WinHttpConnect не удался".into());
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err("WinHttpOpenRequest не удался".into());
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n\0"
            .encode_utf16()
            .collect();
        if WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            u32::MAX,
            std::ptr::null(),
            0,
            0,
            0,
        ) == 0
        {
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
        let mut body: Vec<u8> = Vec::new();
        const MAX_BODY: usize = 512 * 1024;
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
            body.extend_from_slice(&buf[..read as usize]);
            if body.len() > MAX_BODY {
                return Err("ответ GitHub слишком большой".into());
            }
        }
        String::from_utf8(body).map_err(|e| format!("ответ GitHub не UTF-8: {e}"))
    }
}

#[cfg(not(windows))]
fn http_get_latest_release() -> Result<String, String> {
    Err("проверка обновлений по сети доступна в Windows-сборке".into())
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
            "body": "Исправления"
        }"#;
        let newer = parse_latest_release(json, "0.2.18").unwrap().unwrap();
        assert_eq!(newer.version, "0.2.19");
        assert_eq!(newer.tag, "v0.2.19");
        assert_eq!(
            newer.url,
            "https://github.com/cherneyivan-cloud/poiskovik/releases/tag/v0.2.19"
        );
        assert_eq!(newer.notes, "Исправления");
        assert!(parse_latest_release(json, "0.2.19").unwrap().is_none());
        assert!(parse_latest_release(json, "0.2.20").unwrap().is_none());
        assert!(parse_latest_release("{broken", "0.2.18").is_err());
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
}
