//! Почта Outlook из PST/OST через `pst-markdown` (чистый Rust, без MAPI).
//!
//! Тестовый режим включается переменной `GDESKTOP_OUTLOOK=1`: только тогда
//! расширения `pst`/`ost` перестают пропускаться сканером (см.
//! `indexer::ScanConfig::with_defaults`). По умолчанию PST/OST не индексируются.
//!
//! Разбор выполняется в отдельном процессе-воркере (`--extract-outlook`), потому
//! что `pst_markdown::Pst` не `Send` и повреждённый/огромный файл не должен
//! ронять или подвешивать индексатор. Если воркер недоступен (unit-тесты,
//! нестандартный бинарник), разбор идёт на месте в том же потоке.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::core::{Category, Document, EmailMeta};

/// Письмо из PST.
#[derive(Debug, Clone)]
pub struct PstMessage {
    pub subject: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub body: String,
    /// Дата в RFC 3339, если разобралась.
    pub date: Option<String>,
}

/// Сведения о контейнере PST/OST (для диагностики пустых/неподдерживаемых файлов).
#[derive(Debug, Clone, Default)]
pub struct PstInfo {
    pub display_name: Option<String>,
    pub format: String,
    /// Сколько всего элементов в контейнере (до фильтрации).
    pub entries: usize,
}

/// Тестовый режим Outlook: `GDESKTOP_OUTLOOK=1|true|on|yes`.
///
/// По умолчанию выключен — `pst`/`ost` остаются в списке пропускаемых расширений.
pub fn outlook_test_mode() -> bool {
    outlook_test_mode_value(std::env::var("GDESKTOP_OUTLOOK").ok().as_deref())
}

fn outlook_test_mode_value(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Максимум элементов из одного PST/OST (`GDESKTOP_OUTLOOK_MAX_ITEMS`, 0 — без лимита).
fn outlook_max_items() -> usize {
    std::env::var("GDESKTOP_OUTLOOK_MAX_ITEMS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(usize::MAX)
}

/// Таймаут разбора одного PST/OST в воркере (`GDESKTOP_OUTLOOK_TIMEOUT_SECS`, по умолчанию 1800 с).
fn outlook_timeout() -> Duration {
    let secs = std::env::var("GDESKTOP_OUTLOOK_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(1800);
    Duration::from_secs(secs)
}

/// Исполняемый файл для воркера Outlook (тот же, что у тяжёлых парсеров DWG/PDF).
fn outlook_worker_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("GDESKTOP_WORKER_EXE") {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_string_lossy().to_ascii_lowercase();
    matches!(stem.as_str(), "poiskovik" | "poiskovik-cli").then_some(exe)
}

/// Описывает контейнер PST/OST, не читая письма целиком.
pub fn describe_pst(path: &Path) -> Result<PstInfo, String> {
    let pst = pst_markdown::Pst::open(path)
        .map_err(|e| format!("не удалось открыть PST/OST: {e} (занят Outlook?)"))?;
    Ok(PstInfo {
        display_name: pst.display_name().map(|n| n.to_string()),
        format: format!("{:?}", pst.format()),
        entries: pst.entries().count(),
    })
}

/// Читает до `limit` элементов из PST/OST (письма и прочие элементы с текстом).
///
/// Ошибка открытия возвращается наружу (например, файл занят запущенным Outlook —
/// он держит PST эксклюзивно; тогда закройте Outlook).
pub fn read_pst(path: &Path, limit: usize) -> Result<Vec<PstMessage>, String> {
    let pst = pst_markdown::Pst::open(path)
        .map_err(|e| format!("не удалось открыть PST/OST: {e:?} (занят Outlook?)"))?;
    let mut out = Vec::new();
    for entry in pst.entries() {
        if out.len() >= limit {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(item) = pst.read(&entry) else {
            continue;
        };
        let mail = &item.mail;
        let subject = mail.subject.clone().unwrap_or_default();
        let from = mail
            .from
            .iter()
            .map(|m| m.display())
            .collect::<Vec<_>>()
            .join(", ");
        let to = mail
            .to
            .iter()
            .map(|m| m.display())
            .collect::<Vec<_>>()
            .join(", ");
        let cc = mail
            .cc
            .iter()
            .map(|m| m.display())
            .collect::<Vec<_>>()
            .join(", ");
        if subject.trim().is_empty() && mail.body.trim().is_empty() {
            continue;
        }
        out.push(PstMessage {
            subject,
            from,
            to,
            cc,
            body: mail.body.clone(),
            date: item.sent_at.clone().or_else(|| mail.date_rfc3339.clone()),
        });
    }
    Ok(out)
}

/// Категория документа по `message_class` элемента Outlook.
pub fn category_for_message_class(class: Option<&str>) -> Category {
    let class = class.unwrap_or_default().trim();
    if class.starts_with("IPM.Contact") || class.starts_with("IPM.DistList") {
        Category::Contact
    } else if class.starts_with("IPM.Appointment") || class.starts_with("IPM.Schedule") {
        Category::Calendar
    } else if class.starts_with("IPM.Task") {
        Category::Task
    } else if class.starts_with("IPM.StickyNote") {
        Category::Note
    } else if class.starts_with("IPM.Journal") {
        Category::Journal
    } else if class.starts_with("IPM.Chat") {
        Category::Chat
    } else {
        // IPM.Note и нестандартные элементы почтового хранилища — почта.
        Category::Email
    }
}

/// Путь документа Outlook: `pst://<нормализованный путь>#<Entry.id>`.
///
/// `Entry.id` стабилен для жизни элемента и уникален в файле — повторный проход
/// по тому же PST/OST даёт те же ключи, поэтому обновление и prune работают без дублей.
pub fn outlook_doc_prefix(source: &Path) -> String {
    let normalized = crate::storage::normalize_root_path(&source.to_string_lossy());
    format!("pst://{normalized}#")
}

/// Разбор PST/OST на месте (в текущем потоке). `Pst` не `Send`, поэтому все
/// обращения к нему остаются в одном потоке/процессе.
pub(crate) fn parse_outlook_inline(
    path: &Path,
    mtime_fallback: i64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Document>, String> {
    let pst = pst_markdown::Pst::open(path).map_err(|e| {
        format!(
            "не удалось открыть PST/OST {}: {e} (занят Outlook? закройте Outlook или используйте теневую копию VSS)",
            path.display()
        )
    })?;
    let prefix = outlook_doc_prefix(path);
    let max_items = outlook_max_items();
    let mut docs = Vec::new();
    for entry in pst.entries() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("разбор Outlook отменён".to_string());
        }
        if docs.len() >= max_items {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(item) = pst.read(&entry) else {
            continue;
        };
        if let Some(doc) = document_from_item(&prefix, &item, mtime_fallback) {
            docs.push(doc);
        }
    }
    Ok(docs)
}

fn document_from_item(
    prefix: &str,
    item: &pst_markdown::Item,
    file_mtime_ms: i64,
) -> Option<Document> {
    let entry = &item.entry;
    let mail = &item.mail;
    let subject = mail
        .subject
        .clone()
        .or_else(|| entry.subject.clone())
        .unwrap_or_default()
        .trim()
        .to_string();
    let body = mail.body.trim().to_string();
    let attachments = mail.attachments.join(", ");
    if subject.is_empty() && body.is_empty() && attachments.trim().is_empty() {
        return None;
    }
    let from = mail
        .from
        .iter()
        .map(|m| m.display())
        .collect::<Vec<_>>()
        .join(", ");
    let to = mail
        .to
        .iter()
        .map(|m| m.display())
        .collect::<Vec<_>>()
        .join(", ");
    let cc = mail
        .cc
        .iter()
        .map(|m| m.display())
        .collect::<Vec<_>>()
        .join(", ");
    let class = item
        .entry
        .message_class
        .as_deref()
        .or(entry.message_class.as_deref());
    let folder = entry.folder.join(" / ");
    let date = item
        .sent_at
        .as_deref()
        .or(entry.modified_at.as_deref())
        .or(entry.delivered_at.as_deref())
        .or(mail.date_rfc3339.as_deref())
        .or(mail.date.as_deref())
        .map(str::to_string);
    let mtime_ms = date
        .as_deref()
        .and_then(parse_rfc3339_ms)
        .unwrap_or(file_mtime_ms);

    let mut content = String::new();
    if !folder.is_empty() {
        content.push_str("folder: ");
        content.push_str(&folder);
        content.push('\n');
    }
    if let Some(class) = class
        && !class.trim().is_empty()
    {
        content.push_str("message-class: ");
        content.push_str(class.trim());
        content.push('\n');
    }
    for (field, value) in [
        ("from", &from),
        ("to", &to),
        ("cc", &cc),
        ("subject", &subject),
    ] {
        if !value.trim().is_empty() {
            content.push_str(field);
            content.push_str(": ");
            content.push_str(value);
            content.push('\n');
        }
    }
    if !attachments.trim().is_empty() {
        content.push_str("attachments: ");
        content.push_str(&attachments);
        content.push('\n');
    }
    if let Some(date) = &date {
        content.push_str("date: ");
        content.push_str(date);
        content.push('\n');
    }
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(&body);

    let title = (!subject.is_empty()).then(|| subject.clone());
    let file_name = if subject.is_empty() {
        "message".to_string()
    } else {
        subject.clone()
    };
    Some(Document {
        id: 0,
        path: format!("{prefix}{}", entry.id),
        file_name,
        category: category_for_message_class(class),
        size: body.len() as u64,
        mtime_ms,
        title,
        content,
        email: Some(Box::new(EmailMeta {
            from,
            to,
            cc,
            bcc: String::new(),
            subject,
        })),
    })
}

/// RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) → epoch-миллисекунды.
fn parse_rfc3339_ms(input: &str) -> Option<i64> {
    let s = input.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = &s[19..];
    let mut millis = 0i64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        let frac = &after_dot[..digits.min(3)];
        let mut value: i64 = frac.parse().ok()?;
        for _ in frac.len()..3 {
            value *= 10;
        }
        millis = value;
        rest = &after_dot[digits..];
    }
    let offset_seconds = if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        0
    } else if let Some((sign, hhmm)) = rest.split_at_checked(1) {
        let sign = match sign {
            "+" => 1,
            "-" => -1,
            _ => return None,
        };
        let (hh, mm) = if let Some((h, m)) = hhmm.split_once(':') {
            (h, m)
        } else if hhmm.len() == 4 {
            hhmm.split_at(2)
        } else {
            return None;
        };
        let oh: i64 = hh.parse().ok()?;
        let om: i64 = mm.parse().ok()?;
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second.min(59) - offset_seconds;
    Some(seconds * 1000 + millis)
}

/// Дней от 1970-01-01 до гражданской даты (алгоритм Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Читает документы Outlook из PST/OST: через отдельный воркер-процесс
/// (с таймаутом и отменой) или на месте, если воркер недоступен.
pub fn read_outlook_documents(
    path: &Path,
    mtime_fallback: i64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Document>, String> {
    if let Some(exe) = outlook_worker_exe() {
        match read_via_worker(&exe, path, mtime_fallback, cancel) {
            WorkerResult::Ok(docs) => return Ok(docs),
            WorkerResult::SpawnFailed => {
                // Воркер не запустился (например, неожиданный формат бинаря) —
                // разбираем на месте, чтобы файл не потерялся.
            }
            WorkerResult::Error(err) => return Err(err),
        }
    }
    parse_outlook_inline(path, mtime_fallback, cancel)
}

enum WorkerResult {
    Ok(Vec<Document>),
    SpawnFailed,
    Error(String),
}

fn read_via_worker(
    exe: &Path,
    path: &Path,
    mtime_fallback: i64,
    cancel: Option<&AtomicBool>,
) -> WorkerResult {
    use std::process::{Command, Stdio};

    let mut child = match Command::new(exe)
        .arg("--extract-outlook")
        .arg(path)
        .arg(mtime_fallback.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return WorkerResult::SpawnFailed,
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return WorkerResult::Error("воркер Outlook: нет stdout".to_string());
    };
    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<u8>, String>>();
    std::thread::spawn(move || {
        let mut len_bytes = [0u8; 8];
        if stdout.read_exact(&mut len_bytes).is_err() {
            let _ = tx.send(Err("канал закрыт".to_string()));
            return;
        }
        let len = u64::from_le_bytes(len_bytes) as usize;
        if len == 0 || len > 512 * 1024 * 1024 {
            let _ = tx.send(Err("слишком большой ответ воркера Outlook".to_string()));
            return;
        }
        let mut buf = vec![0u8; len];
        if stdout.read_exact(&mut buf).is_err() {
            let _ = tx.send(Err("обрыв ответа воркера Outlook".to_string()));
            return;
        }
        let _ = tx.send(Ok(buf));
    });

    let deadline = Instant::now() + outlook_timeout();
    let kill_and_wait = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            kill_and_wait(&mut child);
            return WorkerResult::Error("разбор Outlook отменён".to_string());
        }
        let now = Instant::now();
        if now >= deadline {
            kill_and_wait(&mut child);
            return WorkerResult::Error(format!(
                "таймаут разбора Outlook ({} с): {}",
                outlook_timeout().as_secs(),
                path.display()
            ));
        }
        let wait = Duration::from_millis(50).min(deadline.saturating_duration_since(now));
        match rx.recv_timeout(wait) {
            Ok(Ok(payload)) => {
                let _ = child.wait();
                return match bincode::deserialize::<Result<Vec<Document>, String>>(&payload) {
                    Ok(Ok(docs)) => WorkerResult::Ok(docs),
                    Ok(Err(err)) => WorkerResult::Error(err),
                    Err(err) => WorkerResult::Error(format!("ответ воркера Outlook: {err}")),
                };
            }
            Ok(Err(err)) => {
                let status = child.try_wait().ok().flatten();
                if status.is_none() {
                    kill_and_wait(&mut child);
                }
                return WorkerResult::Error(format!("воркер Outlook: {err}"));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(_status)) = child.try_wait() {
                    // Процесс завершился, но, возможно, ответ ещё в канале.
                    match rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(Ok(payload)) => {
                            return match bincode::deserialize::<Result<Vec<Document>, String>>(
                                &payload,
                            ) {
                                Ok(Ok(docs)) => WorkerResult::Ok(docs),
                                Ok(Err(err)) => WorkerResult::Error(err),
                                Err(err) => {
                                    WorkerResult::Error(format!("ответ воркера Outlook: {err}"))
                                }
                            };
                        }
                        Ok(Err(err)) => {
                            return WorkerResult::Error(format!("воркер Outlook: {err}"));
                        }
                        Err(_) => {
                            return WorkerResult::Error(
                                "воркер Outlook завершился без ответа".to_string(),
                            );
                        }
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let status = child.try_wait().ok().flatten();
                if status.is_none() {
                    kill_and_wait(&mut child);
                }
                return WorkerResult::Error("воркер Outlook завершился без ответа".to_string());
            }
        }
    }
}

/// Точка входа воркера (`--extract-outlook <путь> <mtime>`): разбирает один
/// файл и пишет в stdout `[u64 длина][bincode(Result<Vec<Document>, String>)]`.
pub fn outlook_worker(path: &str, mtime_ms: i64) {
    let result = std::panic::catch_unwind(|| parse_outlook_inline(Path::new(path), mtime_ms, None))
        .unwrap_or_else(|_| Err("паника при разборе Outlook".to_string()));
    let Ok(payload) = bincode::serialize(&result) else {
        eprintln!("outlook worker: не удалось сериализовать результат");
        return;
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = out.write_all(&(payload.len() as u64).to_le_bytes());
    let _ = out.write_all(&payload);
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_pst_is_reported() {
        let dir = std::env::temp_dir().join("poiskovik_pst_bad");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.pst");
        std::fs::write(&path, b"not a pst file").unwrap();
        assert!(read_pst(&path, 10).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outlook_test_mode_values() {
        assert!(outlook_test_mode_value(Some("1")));
        assert!(outlook_test_mode_value(Some(" TRUE ")));
        assert!(outlook_test_mode_value(Some("on")));
        assert!(outlook_test_mode_value(Some("yes")));
        assert!(!outlook_test_mode_value(None));
        assert!(!outlook_test_mode_value(Some("0")));
        assert!(!outlook_test_mode_value(Some("false")));
    }

    #[test]
    fn rfc3339_parses_utc_fraction_and_offset() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2001-10-24T17:07:37Z"),
            Some(1_003_943_257_000)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-09-24T12:00:00.250Z"),
            Some(1_790_251_200_250)
        );
        // +03:00 — то же мгновение, что 09:00Z.
        assert_eq!(
            parse_rfc3339_ms("2026-09-24T12:00:00+03:00"),
            parse_rfc3339_ms("2026-09-24T09:00:00Z")
        );
        assert_eq!(parse_rfc3339_ms("not a date"), None);
    }

    #[test]
    fn message_class_to_category() {
        assert_eq!(
            category_for_message_class(Some("IPM.Note")),
            Category::Email
        );
        assert_eq!(
            category_for_message_class(Some("IPM.Appointment")),
            Category::Calendar
        );
        assert_eq!(
            category_for_message_class(Some("IPM.Contact")),
            Category::Contact
        );
        assert_eq!(
            category_for_message_class(Some("IPM.DistList")),
            Category::Contact
        );
        assert_eq!(category_for_message_class(Some("IPM.Task")), Category::Task);
        assert_eq!(category_for_message_class(None), Category::Email);
    }

    #[test]
    fn doc_path_uses_pst_scheme_and_entry_id() {
        let prefix = outlook_doc_prefix(Path::new("C:\\Mail\\mail.pst"));
        assert!(prefix.starts_with("pst://"));
        assert!(prefix.ends_with("#"));
        assert!(prefix.contains("mail.pst"));
    }
}
