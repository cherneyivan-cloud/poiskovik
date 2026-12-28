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

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use encoding_rs::{IBM866, KOI8_R, UTF_8, WINDOWS_1251, WINDOWS_1252};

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

/// Индексация Outlook (PST/OST) включена по умолчанию.
///
/// Отключить можно переменной `GDESKTOP_OUTLOOK=0|false|off|no` (например,
/// для тестов или если не нужно индексировать переписку). Явное `1/true/on`
/// оставляет индексацию включённой.
pub fn outlook_index_enabled() -> bool {
    outlook_index_enabled_value(std::env::var("GDESKTOP_OUTLOOK").ok().as_deref())
}

fn outlook_index_enabled_value(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Каталоги Outlook по умолчанию: `%LOCALAPPDATA%\Microsoft\Outlook` (OST/PST)
/// и `%USERPROFILE%\Documents\Outlook Files` (личные PST). `GDESKTOP_OUTLOOK_DIR`
/// (один или несколько путей через `;`) заменяет стандартные каталоги.
fn outlook_source_dirs() -> Vec<PathBuf> {
    if let Some(raw) = std::env::var_os("GDESKTOP_OUTLOOK_DIR") {
        return std::env::split_paths(&raw)
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
            .collect();
    }
    #[cfg(windows)]
    {
        let mut dirs = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Microsoft").join("Outlook"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            dirs.push(
                PathBuf::from(profile)
                    .join("Documents")
                    .join("Outlook Files"),
            );
        }
        dirs.retain(|d| d.is_dir());
        dirs
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn outlook_files_in_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if ext == "pst" || ext == "ost" {
                files.push(path);
            }
        }
    }
    files.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    files.dedup_by(|a, b| a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase());
    files
}

/// Найденные PST/OST для автоматической индексации Outlook.
pub fn outlook_data_files() -> Vec<PathBuf> {
    if !outlook_index_enabled() {
        return Vec::new();
    }
    outlook_files_in_dirs(&outlook_source_dirs())
}

/// Каталоги, за которыми должен следить watcher для обновления Outlook-индекса.
pub fn outlook_watch_dirs() -> Vec<PathBuf> {
    if !outlook_index_enabled() {
        return Vec::new();
    }
    outlook_source_dirs()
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

/// Возвращает путь к исходному PST/OST для виртуального пути `pst://<путь>#<id>`.
pub fn outlook_source_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("pst://")?;
    let (source, id) = rest.rsplit_once('#')?;
    if source.is_empty() || id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(source.to_string())
}

fn stable_path_hash(path: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Делит сохранённый текст Outlook-документа на заголовки и тело.
fn split_outlook_content(content: &str) -> (Vec<(String, String)>, &str) {
    let mut headers = Vec::new();
    let mut offset = 0usize;
    for line in content.split_inclusive('\n') {
        let raw = line.trim_end_matches(['\r', '\n']);
        if raw.trim().is_empty() {
            offset = (offset + line.len()).min(content.len());
            break;
        }
        let Some((key, value)) = raw.split_once(':') else {
            break;
        };
        let key = key.trim().to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "folder"
                | "message-class"
                | "from"
                | "to"
                | "cc"
                | "bcc"
                | "subject"
                | "attachments"
                | "date"
        ) {
            headers.push((key, value.trim().to_string()));
            offset = (offset + line.len()).min(content.len());
        } else {
            break;
        }
    }
    (headers, &content[offset.min(content.len())..])
}

fn single_line(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Кодирует не-ASCII текст в MIME encoded-words (`=?UTF-8?B?...?=`) по RFC 2047,
/// разбивая на слова не длиннее 42 байт UTF-8 (чтобы строка заголовка не
/// превышала лимит RFC 2047 и корректно читалась Outlook/почтовыми клиентами).
fn push_mime_word(text: &str, start: usize, end: usize, out: &mut String) {
    use base64::Engine as _;
    if end <= start {
        return;
    }
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str("=?UTF-8?B?");
    out.push_str(&base64::engine::general_purpose::STANDARD.encode(&text.as_bytes()[start..end]));
    out.push_str("?=");
}

fn encode_mime_words(text: &str) -> String {
    const MAX_BYTES: usize = 42;
    let mut out = String::new();
    let mut chunk_start = 0usize;
    for (idx, ch) in text.char_indices() {
        let next = idx + ch.len_utf8();
        if next - chunk_start > MAX_BYTES && idx > chunk_start {
            push_mime_word(text, chunk_start, idx, &mut out);
            chunk_start = idx;
        }
    }
    push_mime_word(text, chunk_start, text.len(), &mut out);
    out
}

/// Заголовок (Subject и др.): ASCII оставляем как есть, остальное — RFC 2047.
fn encode_header_value(value: &str) -> String {
    let cleaned = single_line(value);
    if cleaned.is_ascii() {
        cleaned
    } else {
        encode_mime_words(&cleaned)
    }
}

fn encode_address_list(value: &str) -> String {
    let cleaned = single_line(value);
    if cleaned.is_ascii() {
        return cleaned;
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut angle_depth = 0i32;
    let mut in_quote = false;
    for (idx, ch) in cleaned.char_indices() {
        match ch {
            '"' => in_quote = !in_quote,
            '<' if !in_quote => angle_depth += 1,
            '>' if !in_quote => angle_depth -= 1,
            ',' if !in_quote && angle_depth == 0 => {
                parts.push(&cleaned[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&cleaned[start..]);
    parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let part = part.trim();
            if part.is_ascii() {
                return part.to_string();
            }
            if let Some(lt) = part.rfind('<') {
                let name = part[..lt].trim();
                let addr = part[lt..].trim();
                if name.is_empty() {
                    return addr.to_string();
                }
                return format!("{} {}", encode_mime_words(name), addr);
            }
            encode_mime_words(part)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Готовит временный `.eml` для найденного письма Outlook из сохранённого
/// текста индекса. Нужен для открытия/копирования виртуальных `pst://…`
/// документов, которые нельзя передать напрямую в ShellExecute.
pub fn materialize_outlook_eml(index_dir: &Path, path: &str) -> Result<PathBuf, String> {
    if outlook_source_path(path).is_none() {
        return Err(format!("некорректный путь Outlook: {path}"));
    }
    let content = crate::search::tantivy_engine::fetch_stored_content(index_dir, path)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "письмо не найдено в индексе (текст недоступен)".to_string())?;
    let (headers, body) = split_outlook_content(&content);
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or("")
    };
    let mut eml = String::new();
    for (label, value) in [
        ("From", header("from")),
        ("To", header("to")),
        ("Cc", header("cc")),
        ("Subject", header("subject")),
        ("Date", header("date")),
    ] {
        let value = single_line(&repair_legacy_text(value));
        if !value.is_empty() {
            let encoded = match label {
                "From" | "To" | "Cc" => encode_address_list(&value),
                _ => encode_header_value(&value),
            };
            let _ = writeln!(eml, "{label}: {encoded}");
        }
    }
    let _ = writeln!(
        eml,
        "X-Poiskovik-Outlook-Path: {}",
        encode_header_value(path)
    );
    let _ = writeln!(eml, "MIME-Version: 1.0");
    let _ = writeln!(eml, "Content-Type: text/plain; charset=utf-8");
    let _ = writeln!(eml, "Content-Transfer-Encoding: 8bit");
    let _ = writeln!(eml);
    eml.push_str(&repair_legacy_text(body));
    let dir = std::env::temp_dir().join("poiskovik-mail");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("не удалось создать временный каталог писем: {e}"))?;
    let dest = dir.join(format!("outlook-{:016x}.eml", stable_path_hash(path)));
    std::fs::write(&dest, eml.as_bytes())
        .map_err(|e| format!("не удалось сохранить письмо во временный файл: {e}"))?;
    Ok(dest)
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
    let subject = repair_legacy_text(
        mail.subject
            .as_deref()
            .or(entry.subject.as_deref())
            .unwrap_or_default()
            .trim(),
    );
    let body = repair_legacy_text(mail.body.trim());
    let attachments = repair_legacy_text(&mail.attachments.join(", "));
    if subject.is_empty() && body.is_empty() && attachments.trim().is_empty() {
        return None;
    }
    let from = repair_legacy_text(
        &mail
            .from
            .iter()
            .map(|m| m.display())
            .collect::<Vec<_>>()
            .join(", "),
    );
    let to = repair_legacy_text(
        &mail
            .to
            .iter()
            .map(|m| m.display())
            .collect::<Vec<_>>()
            .join(", "),
    );
    let cc = repair_legacy_text(
        &mail
            .cc
            .iter()
            .map(|m| m.display())
            .collect::<Vec<_>>()
            .join(", "),
    );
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

/// Признаки потенциально «сломанной» кодировки в тексте письма Outlook.
#[derive(Debug, Default, Clone, Copy)]
struct TextSignals {
    cyr: usize,
    latin_ext_letters: usize,
    latin_ext_other: usize,
    replacement: usize,
    lower_upper_tokens: usize,
    mixed_script_tokens: usize,
}

fn text_signals(text: &str) -> TextSignals {
    let mut sig = TextSignals::default();
    for ch in text.chars() {
        let code = ch as u32;
        if ch == '\u{FFFD}' {
            sig.replacement += 1;
        } else if (0x00C0..=0x024F).contains(&code) && ch.is_alphabetic() {
            sig.latin_ext_letters += 1;
        } else if !ch.is_alphabetic()
            && ((0x0080..=0x00FF).contains(&code)
                || (0x2010..=0x2027).contains(&code)
                || (0x2030..=0x203A).contains(&code)
                || code == 0x20AC
                || code == 0x2122)
        {
            sig.latin_ext_other += 1;
        }
        if ch.is_alphabetic() && ('\u{0400}'..='\u{04FF}').contains(&ch) {
            sig.cyr += 1;
        }
    }
    for token in text.split(|c: char| !c.is_alphabetic()) {
        if token.is_empty() {
            continue;
        }
        let chars: Vec<char> = token.chars().collect();
        // KOI8-R, прочитанный как CP1251, переворачивает регистр:
        // «Рыжавский» → «тЩЦБЧУЛЙК» (строчная + Заглавные).
        if chars.len() >= 3 && chars[0].is_lowercase() {
            let upper = chars[1..].iter().filter(|c| c.is_uppercase()).count();
            if upper >= 2 && upper * 3 >= (chars.len() - 1) * 2 {
                sig.lower_upper_tokens += 1;
            }
        }
        let has_lat = chars
            .iter()
            .any(|c| c.is_ascii_alphabetic() || (0x00C0..=0x024F).contains(&(*c as u32)));
        let has_cyr = chars.iter().any(|c| ('\u{0400}'..='\u{04FF}').contains(c));
        if has_lat && has_cyr {
            sig.mixed_script_tokens += 1;
        }
    }
    sig
}

fn is_suspicious_signals(sig: &TextSignals) -> bool {
    sig.replacement > 0
        || sig.lower_upper_tokens > 0
        || sig.mixed_script_tokens > 0
        || (sig.cyr == 0 && (sig.latin_ext_letters + sig.latin_ext_other) >= 2)
}

fn mojibake_penalty(sig: &TextSignals) -> i64 {
    sig.replacement as i64 * 8
        + sig.latin_ext_letters as i64 * 2
        + sig.latin_ext_other as i64
        + sig.lower_upper_tokens as i64 * 6
        + sig.mixed_script_tokens as i64 * 4
}

fn encode_exact(enc: &'static encoding_rs::Encoding, text: &str) -> Option<Vec<u8>> {
    let (bytes, _, had_errors) = enc.encode(text);
    (!had_errors).then(|| bytes.into_owned())
}

fn cp1252_reverse() -> &'static HashMap<char, u8> {
    static MAP: OnceLock<HashMap<char, u8>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::new();
        for byte in 0u8..=255 {
            let arr = [byte];
            if let Some(decoded) =
                WINDOWS_1252.decode_without_bom_handling_and_without_replacement(&arr)
            {
                let mut chars = decoded.chars();
                if let (Some(ch), None) = (chars.next(), chars.next())
                    && ch != '\u{FFFD}'
                {
                    map.insert(ch, byte);
                }
            }
        }
        map
    })
}

/// Выбирает потерянный байт Windows-1252 (0x81/0x8D/0x8F/0x90/0x9D) внутри
/// UTF-8 последовательности: pst-markdown заменяет такие байты на U+FFFD.
fn choose_wildcard_byte(lead: u8, next_is_alpha: bool) -> u8 {
    match lead {
        // D0 90 = «А» (частый вариант для заглавной кириллицы).
        0xD0 => 0x90,
        // D1 81 = «с», D1 8F = «я».
        0xD1 => {
            if next_is_alpha {
                0x81
            } else {
                0x8F
            }
        }
        _ => 0x81,
    }
}

fn cp1252_bytes_wildcard(text: &str) -> Option<Vec<u8>> {
    let rev = cp1252_reverse();
    let mut bytes = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{FFFD}' {
            let lead = *bytes.last()?;
            let next_is_alpha = chars.peek().is_some_and(|c| c.is_alphanumeric());
            bytes.push(choose_wildcard_byte(lead, next_is_alpha));
        } else {
            let byte = rev.get(&ch)?;
            bytes.push(*byte);
        }
    }
    Some(bytes)
}

/// Проверяет и восстанавливает текст старых писем Outlook, если он был
/// прочитан не в той кодировке:
/// - KOI8-R как Windows-1251 (`тЩЦБЧУЛЙК` → `Рыжавский`);
/// - Windows-1251 как Windows-1252 (`Îðëîâ` → `Орлов`);
/// - UTF-8 как Windows-1252 (`Ð”Ð¾Ð±Ñ€Ñ‹Ð¹` → `Добрый`, с восстановлением
///   потерянных байтов `0x81/0x8D/0x8F/0x90/0x9D` по контексту).
///
/// Корректный текст (включая русский, английский, «Café») не меняется.
pub(crate) fn repair_legacy_text(text: &str) -> String {
    if text.is_empty() || text.is_ascii() {
        return text.to_string();
    }
    let sig = text_signals(text);
    if !is_suspicious_signals(&sig) {
        return text.to_string();
    }
    let base_penalty = mojibake_penalty(&sig);
    let mut best: Option<(i64, String)> = None;
    let mut consider = |candidate: String| {
        if candidate.is_empty() || candidate == text {
            return;
        }
        let cand_penalty = mojibake_penalty(&text_signals(&candidate));
        if cand_penalty < base_penalty
            && best
                .as_ref()
                .is_none_or(|(best_penalty, _)| cand_penalty < *best_penalty)
        {
            best = Some((cand_penalty, candidate));
        }
    };

    // UTF-8, прочитанный как Windows-1252 (включая потери U+FFFD).
    if let Some(bytes) = cp1252_bytes_wildcard(text)
        && let Ok(decoded) = std::str::from_utf8(&bytes)
    {
        consider(decoded.to_string());
    }

    // Перекодировки одиночных кодовых страниц (KOI8-R/CP1251/CP866/CP1252).
    for wrong in [WINDOWS_1252, WINDOWS_1251, KOI8_R, IBM866] {
        let Some(bytes) = encode_exact(wrong, text) else {
            continue;
        };
        for true_enc in [WINDOWS_1251, KOI8_R, IBM866, UTF_8] {
            if true_enc == wrong {
                continue;
            }
            if let Some(decoded) =
                true_enc.decode_without_bom_handling_and_without_replacement(&bytes)
            {
                consider(decoded.into_owned());
            }
        }
    }

    match best {
        Some((penalty, candidate)) if base_penalty - penalty >= 4 => candidate,
        _ => text.to_string(),
    }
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
    fn outlook_index_enabled_by_default_and_env_disables() {
        assert!(outlook_index_enabled_value(None));
        assert!(outlook_index_enabled_value(Some("1")));
        assert!(outlook_index_enabled_value(Some("true")));
        assert!(outlook_index_enabled_value(Some("on")));
        assert!(!outlook_index_enabled_value(Some("0")));
        assert!(!outlook_index_enabled_value(Some(" FALSE ")));
        assert!(!outlook_index_enabled_value(Some("off")));
        assert!(!outlook_index_enabled_value(Some("no")));
    }

    #[test]
    fn repair_old_mail_encodings() {
        // KOI8-R, прочитанный как Windows-1251.
        assert_eq!(repair_legacy_text("тЩЦБЧУЛЙК"), "Рыжавский");
        assert_eq!(repair_legacy_text("бМЕЛУБОДТ"), "Александр");
        assert_eq!(repair_legacy_text("мЕПОЙДПЧЙЮ"), "Леонидович");
        // Windows-1251, прочитанный как Windows-1252.
        assert_eq!(repair_legacy_text("Îðëîâ Àëåêñàíäð"), "Орлов Александр");
        // UTF-8, прочитанный как Windows-1252.
        assert_eq!(repair_legacy_text("Ð”Ð¾Ð±Ñ€Ñ‹Ð¹ Ð´ÐµÐ½ÑŒ"), "Добрый день");
        // Потерянный байт 0x81 («с») в UTF-8-as-CP1252.
        let broken = "Ð\u{FFFD}ÐµÐ³Ð¾Ð´Ð½Ñ\u{FFFD}";
        let repaired = repair_legacy_text(broken);
        assert!(
            !repaired.contains('\u{FFFD}')
                && repaired
                    .chars()
                    .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)),
            "текст восстановлен: {repaired:?}"
        );
    }

    #[test]
    fn repair_keeps_correct_text_unchanged() {
        for text in [
            "Добрый день, Иван!",
            "Рыжавский Александр Леонидович",
            "Engine notes — draft",
            "Café at noon?",
            "«Привет» — мир",
            "",
        ] {
            assert_eq!(repair_legacy_text(text), text, "текст не должен меняться");
        }
    }

    #[test]
    fn outlook_files_discovery_filters_extensions() {
        let dir = std::env::temp_dir().join("poiskovik_pst_discover");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pst"), b"x").unwrap();
        std::fs::write(dir.join("b.OST"), b"x").unwrap();
        std::fs::write(dir.join("c.dat"), b"x").unwrap();
        std::fs::write(dir.join("empty.pst"), b"").unwrap();
        let found = outlook_files_in_dirs(std::slice::from_ref(&dir));
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.pst", "b.OST"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outlook_source_path_parses_virtual_path() {
        assert_eq!(
            outlook_source_path("pst://C:\\Mail\\mail.pst#2097156").as_deref(),
            Some("C:\\Mail\\mail.pst")
        );
        assert_eq!(
            outlook_source_path("pst://C:\\Mail\\mail.ost#1").as_deref(),
            Some("C:\\Mail\\mail.ost")
        );
        assert_eq!(outlook_source_path("C:\\Mail\\mail.pst#1"), None);
        assert_eq!(outlook_source_path("pst://C:\\Mail\\mail.pst#notnum"), None);
    }

    #[test]
    fn mime_headers_encode_non_ascii_for_outlook() {
        use base64::Engine as _;
        let from = "Хлистунов Антон Викторович <a.khlistunov@stroytransgaz.com>";
        let encoded = encode_address_list(from);
        assert!(
            encoded.contains("<a.khlistunov@stroytransgaz.com>"),
            "{encoded}"
        );
        assert!(encoded.contains("=?UTF-8?B?"), "{encoded}");
        // Декодируем encoded-words обратно и сверяем имя.
        let mut decoded = String::new();
        for word in encoded.split_whitespace() {
            if word.starts_with("=?UTF-8?B?") && word.ends_with("?=") {
                let b64 = &word["=?UTF-8?B?".len()..word.len() - 2];
                decoded.push_str(
                    &String::from_utf8(
                        base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .unwrap(),
                    )
                    .unwrap(),
                );
            }
        }
        assert_eq!(decoded, "Хлистунов Антон Викторович");

        let subject = encode_header_value("FW: Каширское ш.: ППП 2 ЛС1");
        assert!(subject.starts_with("=?UTF-8?B?"), "{subject}");
        let b64 = &subject["=?UTF-8?B?".len()..subject.len() - 2];
        assert_eq!(
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .unwrap()
            )
            .unwrap(),
            "FW: Каширское ш.: ППП 2 ЛС1"
        );

        // ASCII-заголовки и адреса остаются без изменений.
        assert_eq!(
            encode_address_list("Ada Lovelace <ada@example.com>"),
            "Ada Lovelace <ada@example.com>"
        );
        assert_eq!(encode_header_value("Hello"), "Hello");
        let multi = encode_address_list("Хлистунов <a@x.ru>, Черней <i@x.ru>, ascii@y.ru");
        assert!(multi.contains("<a@x.ru>"), "{multi}");
        assert!(multi.contains("<i@x.ru>"), "{multi}");
        assert!(multi.contains("ascii@y.ru"), "{multi}");
        assert!(
            multi.is_ascii(),
            "все заголовки адресов должны быть ASCII: {multi}"
        );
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
