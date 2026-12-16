//! Разбор почты: `.eml`, `.mbox`, заголовки RFC822, MIME-кодировки.
//!
//! Вынесено из `indexer/parsers.rs`, чтобы почтовые парсеры не смешивались
//! с офисными/архивными и CAD/PDF.

use super::*;

pub(super) fn read_eml(path: &Path, size: u64) -> (Extracted, Option<EmailMeta>) {
    let Some(s) = read_text_bytes(path, size) else {
        return (empty(), None);
    };
    let (meta, body) = parse_mail(&s);
    let extracted = Extracted {
        content: mail_content(&meta, &body),
        title: subject_title(&meta),
    };
    (extracted, Some(meta))
}

/// Разбирает mbox на отдельные письма (потоково, с лимитами размера и числа).
pub fn read_mbox_messages(
    path: &Path,
    size: u64,
    limit: usize,
) -> Option<Vec<(crate::core::EmailMeta, String)>> {
    use std::io::{BufRead, BufReader};

    pub(super) const MAX_MBOX_BYTES: u64 = 256 * 1024 * 1024;
    pub(super) const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
    if size > MAX_MBOX_BYTES || limit == 0 {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut current = String::new();
    let mut skipping = false;
    let mut out = Vec::new();
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            break;
        };
        if out.len() >= limit {
            break;
        }
        if line.starts_with("From ") {
            if !current.trim().is_empty() {
                let (meta, body) = parse_mail(&current);
                if !(meta.subject.trim().is_empty() && body.trim().is_empty()) {
                    out.push((meta, body));
                }
            }
            current.clear();
            skipping = false;
            continue;
        }
        if skipping {
            continue;
        }
        if current.len() + line.len() + 1 > MAX_MESSAGE_BYTES {
            skipping = true;
            current.clear();
            continue;
        }
        current.push_str(&line);
        current.push('\n');
    }
    if out.len() < limit && !current.trim().is_empty() {
        let (meta, body) = parse_mail(&current);
        if !(meta.subject.trim().is_empty() && body.trim().is_empty()) {
            out.push((meta, body));
        }
    }
    Some(out)
}

/// Архив `.mbox`: несколько писем; в текст попадают все, метаданные — первого.
pub(super) fn read_mbox(path: &Path, size: u64) -> Extracted {
    let Some(s) = read_text_bytes(path, size) else {
        return empty();
    };
    let normalized = s.replace("\r\n", "\n");
    let mut messages: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in normalized.lines() {
        if line.starts_with("From ") && !current.trim().is_empty() {
            messages.push(std::mem::take(&mut current));
        }
        if !line.starts_with("From ") || !current.is_empty() {
            current.push_str(line);
            current.push('\n');
        }
    }
    if !current.trim().is_empty() {
        messages.push(current);
    }

    let mut content = String::new();
    let mut first_meta: Option<crate::core::EmailMeta> = None;
    for msg in &messages {
        let (meta, body) = parse_mail(msg);
        if first_meta.is_none() {
            first_meta = Some(meta.clone());
        }
        content.push_str(&mail_content(&meta, &body));
        content.push('\n');
    }
    Extracted {
        content,
        title: first_meta.as_ref().and_then(subject_title),
    }
}

/// Разбирает текст письма (заголовки + тело) — общий парсер для `.eml`/mbox.
pub fn parse_mail_text(text: &str) -> (crate::core::EmailMeta, String) {
    parse_mail(text)
}

pub(super) fn subject_title(meta: &crate::core::EmailMeta) -> Option<String> {
    if meta.subject.trim().is_empty() {
        None
    } else {
        Some(meta.subject.clone())
    }
}

/// Общий текст письма для индекса: заголовки + тело.
pub(super) fn mail_content(meta: &crate::core::EmailMeta, body: &str) -> String {
    let mut out = String::new();
    for (name, value) in [
        ("from", &meta.from),
        ("to", &meta.to),
        ("cc", &meta.cc),
        ("bcc", &meta.bcc),
        ("subject", &meta.subject),
    ] {
        if !value.trim().is_empty() {
            out.push_str(name);
            out.push_str(": ");
            out.push_str(value);
            out.push('\n');
        }
    }
    out.push_str(body);
    out
}

/// Разбирает RFC822-заголовки (с продолжениями) и отделяет тело.
///
/// Тело декодируется по `Content-Transfer-Encoding` (base64 / quoted-printable) и
/// `charset`; для `multipart/*` берётся текстовая часть (text/plain, иначе HTML → текст).
pub(super) fn parse_mail(text: &str) -> (crate::core::EmailMeta, String) {
    let (headers, raw_body) = split_mail_headers(text);
    let mut meta = crate::core::EmailMeta::default();
    for (key, value) in &headers {
        append_header(&mut meta, key, value);
    }
    let content_type = header_value(&headers, "content-type").unwrap_or_default();
    let encoding = header_value(&headers, "content-transfer-encoding").unwrap_or_default();
    let body = decode_mime_body(&content_type, &raw_body, &encoding);
    (meta, body)
}

/// Делит письмо на заголовки (name → value, продолжения склеены) и сырое тело.
pub(super) fn split_mail_headers(text: &str) -> (Vec<(String, String)>, String) {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body_start = text.len();
    let mut current: Option<usize> = None;
    let mut offset = 0usize;

    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            body_start = offset + line.len();
            break;
        }
        if trimmed.starts_with(' ') || trimmed.starts_with('\t') {
            if let Some(idx) = current {
                headers[idx].1.push(' ');
                headers[idx].1.push_str(trimmed.trim());
            }
        } else if let Some((key, value)) = trimmed.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            headers.push((key, value.trim().to_string()));
            current = Some(headers.len() - 1);
        }
        offset += line.len();
    }

    (headers, text[body_start..].to_string())
}

/// Первое значение заголовка по имени.
pub(super) fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

/// Параметр заголовка (`charset`, `boundary`) с поддержкой кавычек.
pub(super) fn header_param(value: &str, name: &str) -> Option<String> {
    let lower = value.to_lowercase();
    let idx = lower.find(&format!("{name}="))?;
    let rest = value[idx + name.len() + 1..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        return stripped.split('"').next().map(|s| s.to_string());
    }
    rest.split([';', ' ', '\r', '\n'])
        .next()
        .map(|s| s.trim().to_string())
}

/// Декодирует тело письма с учётом MIME.
pub(super) fn decode_mime_body(content_type: &str, body: &str, encoding: &str) -> String {
    let ct = content_type.to_lowercase();
    if ct.contains("multipart/") {
        let Some(boundary) = header_param(content_type, "boundary") else {
            return String::new();
        };
        let mut html_fallback: Option<String> = None;
        for part in body.split(&format!("--{boundary}")) {
            let part = part.trim_start_matches(['\r', '\n']);
            if part.starts_with("--") {
                continue; // закрывающая граница
            }
            let (headers, part_body) = split_mail_headers(part);
            let part_ct = header_value(&headers, "content-type")
                .unwrap_or_default()
                .to_lowercase();
            let part_enc = header_value(&headers, "content-transfer-encoding").unwrap_or_default();
            if part_ct.starts_with("text/plain") {
                return decode_transfer(&part_body, &part_enc, &part_ct);
            }
            if part_ct.starts_with("text/html") {
                let html = decode_transfer(&part_body, &part_enc, &part_ct);
                html_fallback = Some(html_to_text(&html));
            }
        }
        return html_fallback.unwrap_or_default();
    }
    if ct.starts_with("text/html") {
        return html_to_text(&decode_transfer(body, encoding, content_type));
    }
    decode_transfer(body, encoding, content_type)
}

/// Снимает transfer-encoding и переводит байты в строку по charset.
pub(super) fn decode_transfer(data: &str, encoding: &str, content_type: &str) -> String {
    let enc = encoding.trim().to_lowercase();
    let charset = header_param(content_type, "charset").unwrap_or_else(|| "utf-8".to_string());
    if enc.contains("base64") {
        let compact: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(bytes) = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            compact.as_bytes(),
        ) {
            return decode_codepage(&bytes, codepage_for_charset(&charset));
        }
        return data.to_string();
    }
    if enc.contains("quoted-printable") {
        let bytes = decode_quoted_printable(data);
        return decode_codepage(&bytes, codepage_for_charset(&charset));
    }
    // Без transfer-encoding текст уже декодирован при чтении файла (UTF-8/UTF-16 BOM).
    data.to_string()
}

/// Quoted-printable (RFC 2045): `=HH`, мягкий перенос `=\n`; `_` НЕ является пробелом.
pub(super) fn decode_quoted_printable(data: &str) -> Vec<u8> {
    let bytes = data.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'=' if i + 1 < bytes.len() && (bytes[i + 1] == b'\n' || bytes[i + 1] == b'\r') => {
                i += 1;
                while i < bytes.len() && (bytes[i] == b'\n' || bytes[i] == b'\r') {
                    i += 1;
                }
            }
            b'=' if i + 2 < bytes.len() => {
                let hex = &data[i + 1..i + 3];
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'=');
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

pub(super) fn append_header(meta: &mut crate::core::EmailMeta, key: &str, value: &str) {
    let slot = match key {
        "from" => &mut meta.from,
        "to" => &mut meta.to,
        "cc" => &mut meta.cc,
        "bcc" => &mut meta.bcc,
        "subject" => &mut meta.subject,
        _ => return,
    };
    if !slot.is_empty() {
        slot.push(' ');
    }
    slot.push_str(&decode_mime_words(value));
}

/// Декодирует MIME encoded-words в заголовках писем: `=?UTF-8?B?…?=` и `=?…?Q?…?=`.
///
/// Thunderbird/Outlook кодируют так не-ASCII темы, поэтому без этого поиск по теме
/// русских писем не работал бы.
pub(super) fn decode_mime_words(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("=?") {
        // Синтаксис: =?charset?enc?data?= — разделители ищем по порядку, а не "?="
        // (в Q-кодировании данные начинаются с "=HH", что даёт подстроку "?=").
        let Some(cs_end_rel) = rest[start + 2..].find('?') else {
            break;
        };
        let cs_end = start + 2 + cs_end_rel;
        let Some(enc_end_rel) = rest[cs_end + 1..].find('?') else {
            break;
        };
        let enc_end = cs_end + 1 + enc_end_rel;
        let data_start = enc_end + 1;
        let Some(data_end_rel) = rest[data_start..].find("?=") else {
            break;
        };
        let data_end = data_start + data_end_rel;
        let charset = &rest[start + 2..cs_end];
        let encoding = &rest[cs_end + 1..enc_end];
        let data = &rest[data_start..data_end];
        let decoded = match encoding.to_ascii_lowercase().as_str() {
            "b" => base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data).ok(),
            "q" => Some(decode_q_encoding(data)),
            _ => None,
        }
        .map(|bytes| decode_codepage(&bytes, codepage_for_charset(charset)));
        match decoded {
            Some(text) => {
                out.push_str(&rest[..start]);
                out.push_str(&text);
            }
            None => out.push_str(&rest[..data_end + 2]),
        }
        rest = &rest[data_end + 2..];
    }
    out.push_str(rest);
    out
}

/// Кодировка из имени в encoded-word → номер кодовой страницы для [`decode_codepage`].
pub(super) fn codepage_for_charset(charset: &str) -> u16 {
    match charset.trim().to_ascii_lowercase().as_str() {
        "windows-1251" | "cp1251" | "ansi-1251" => 1251,
        "ibm866" | "cp866" | "866" => 866,
        "windows-1250" | "cp1250" => 1250,
        "iso-8859-1" | "latin1" | "windows-1252" | "cp1252" => 1252,
        _ => 65001,
    }
}

/// Q-кодирование из RFC 2047: `_` — пробел, `=HH` — байт, остальное — как есть.
pub(super) fn decode_q_encoding(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < bytes.len() => {
                let hex = &text[i + 1..i + 3];
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'=');
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}
