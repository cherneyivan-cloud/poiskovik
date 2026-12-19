//! Офисные документы и архивы: DOCX/XLSX/PPTX/ODF/FB2/EPUB, legacy Office,
//! RTF, iCalendar/vCard, извлечение XML-текста и кодовые страницы.

use std::fs::File;

use super::*;

/// DOCX — это zip с `word/document.xml` (текст) и `docProps/core.xml` (метаданные).
///
/// Дополнительно индексируются сноски/концевые сноски и комментарии — в них тоже
/// бывает важный текст.
pub(super) fn read_docx(path: &Path, size: u64) -> Extracted {
    let Some(mut zip) = open_zip(path, size) else {
        return empty();
    };

    let mut budget = ZipBudget::new();
    let mut content = read_zip_entry(&mut zip, "word/document.xml", &mut budget)
        .map(|xml| docx_xml_to_text(&xml))
        .unwrap_or_default();
    for part in [
        "word/footnotes.xml",
        "word/endnotes.xml",
        "word/comments.xml",
    ] {
        if let Some(xml) = read_zip_entry(&mut zip, part, &mut budget) {
            let text = docx_xml_to_text(&xml);
            if !text.trim().is_empty() {
                content.push('\n');
                content.push_str(&text);
            }
        }
    }
    let title = read_zip_entry(&mut zip, "docProps/core.xml", &mut budget)
        .and_then(|xml| extract_xml_tag(&xml, "dc:title"));
    Extracted { content, title }
}

/// Максимальный размер одной распакованной записи zip.
pub(super) const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
/// Суммарный бюджет распаковки на один документ (защита от «много записей по 32 МБ»).
pub(super) const MAX_ZIP_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Бюджет распаковки zip-контейнера: уменьшается на размер каждой прочитанной записи.
pub(super) struct ZipBudget {
    remaining: u64,
}

impl ZipBudget {
    fn new() -> Self {
        Self {
            remaining: MAX_ZIP_TOTAL_BYTES,
        }
    }

    /// Резервирует `n` байт; `false`, если бюджет исчерпан.
    fn take(&mut self, n: u64) -> bool {
        if n > self.remaining {
            return false;
        }
        self.remaining -= n;
        true
    }
}

pub(super) fn read_zip_entry<R: Read + std::io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
    budget: &mut ZipBudget,
) -> Option<String> {
    let mut file = zip.by_name(name).ok()?;
    // Проверяем заявленный распакованный размер ДО чтения и списываем бюджет.
    let size = file.size();
    if size > MAX_ZIP_ENTRY_BYTES || !budget.take(size) {
        return None;
    }
    let mut s = String::new();
    // Дополнительная страховка: не читаем больше лимита, даже если заголовок врёт.
    (&mut file)
        .take(size.min(MAX_ZIP_ENTRY_BYTES))
        .read_to_string(&mut s)
        .ok()?;
    Some(s)
}

/// Список имён записей zip (нужен до заимствования архива под `by_name`).
pub(super) fn zip_names<R: Read + std::io::Seek>(zip: &zip::ZipArchive<R>) -> Vec<String> {
    zip.file_names().map(|s| s.to_string()).collect()
}

/// Открывает zip-контейнер Office (docx/xlsx/pptx) из файла.
pub(super) fn open_zip(path: &Path, size: u64) -> Option<zip::ZipArchive<File>> {
    if size > max_content_bytes() {
        return None;
    }
    // Файл открывается потоково: огромные архивы (сотни МБ — гигабайты) не
    // копируются целиком в память; zip читает центральный каталог и нужные записи.
    let file = File::open(path).ok()?;
    zip::ZipArchive::new(file).ok()
}

/// XLSX: текстовые ячейки — из `sharedStrings.xml`, числовые значения — из листов.
pub(super) fn read_xlsx(path: &Path, size: u64) -> Extracted {
    let Some(mut zip) = open_zip(path, size) else {
        return empty();
    };
    let names = zip_names(&zip);
    let mut budget = ZipBudget::new();
    let mut parts: Vec<String> = Vec::new();
    for name in names {
        let is_shared = name == "xl/sharedStrings.xml";
        let is_sheet = name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml");
        if !(is_shared || is_sheet) {
            continue;
        }
        if let Some(xml) = read_zip_entry(&mut zip, &name, &mut budget) {
            if is_shared {
                parts.push(extract_all_tags_text(&xml, "t"));
            } else {
                parts.push(extract_all_tags_text(&xml, "v"));
            }
        }
    }
    let title = read_zip_entry(&mut zip, "docProps/core.xml", &mut budget)
        .and_then(|xml| extract_xml_tag(&xml, "dc:title"));
    Extracted {
        content: decode_entities(&parts.join(" ")),
        title,
    }
}

/// PPTX: текст слайдов `ppt/slides/slideN.xml` в тегах `<a:t>`.
pub(super) fn read_pptx(path: &Path, size: u64) -> Extracted {
    let Some(mut zip) = open_zip(path, size) else {
        return empty();
    };
    let names = zip_names(&zip);
    let mut budget = ZipBudget::new();
    let mut parts: Vec<String> = Vec::new();
    for name in names {
        let is_slide = name.starts_with("ppt/slides/slide") && name.ends_with(".xml");
        let is_notes = name.starts_with("ppt/notesSlides/notesSlide") && name.ends_with(".xml");
        if !(is_slide || is_notes) {
            continue;
        }
        if let Some(xml) = read_zip_entry(&mut zip, &name, &mut budget) {
            parts.push(extract_all_tags_text(&xml, "a:t"));
        }
    }
    let title = read_zip_entry(&mut zip, "docProps/core.xml", &mut budget)
        .and_then(|xml| extract_xml_tag(&xml, "dc:title"));
    Extracted {
        content: decode_entities(&parts.join(" ")),
        title,
    }
}

/// OpenDocument (`.odt`/`.ods`/`.odp`): текст из `content.xml` (общий XML для всех трёх).
pub(super) fn read_odf(path: &Path, size: u64) -> Extracted {
    let Some(mut zip) = open_zip(path, size) else {
        return empty();
    };
    let mut budget = ZipBudget::new();
    let Some(xml) = read_zip_entry(&mut zip, "content.xml", &mut budget) else {
        return empty();
    };
    Extracted {
        content: html_to_text(&xml),
        title: None,
    }
}

/// FictionBook `.fb2`: XML-книга; `<binary>` (base64-картинки) выбрасываем.
pub(super) fn read_fb2(path: &Path, size: u64) -> Extracted {
    let Some(s) = read_text_bytes(path, size) else {
        return empty();
    };
    let without_binary = remove_tag_blocks(&s, "binary");
    let title = extract_all_tags_text(&without_binary, "book-title");
    let title = title.trim();
    Extracted {
        content: html_to_text(&without_binary),
        title: if title.is_empty() {
            None
        } else {
            Some(title.to_string())
        },
    }
}

/// EPUB: zip с XHTML-главами; текст собираем из всех `.xhtml`/`.html` записей.
pub(super) fn read_epub(path: &Path, size: u64) -> Extracted {
    let Some(mut zip) = open_zip(path, size) else {
        return empty();
    };
    let names = zip_names(&zip);
    let mut budget = ZipBudget::new();
    let mut parts = Vec::new();
    let mut title = None;
    for name in names {
        let lower = name.to_lowercase();
        if !(lower.ends_with(".xhtml") || lower.ends_with(".html") || lower.ends_with(".htm")) {
            continue;
        }
        if let Some(html) = read_zip_entry(&mut zip, &name, &mut budget) {
            if title.is_none() {
                title = extract_title(&html);
            }
            parts.push(html_to_text(&html));
        }
    }
    Extracted {
        content: parts.join("\n"),
        title,
    }
}

/// Текстовый файл внутри zip-архива.
#[derive(Debug, Clone)]
pub struct ZipTextEntry {
    /// Путь внутри архива (как в zip).
    pub name: String,
    pub text: String,
    pub title: Option<String>,
    /// Исходный размер записи в байтах.
    pub size: u64,
}

/// Максимум записей, извлекаемых из одного архива.
pub const MAX_ZIP_TEXT_ENTRIES: usize = 5000;

/// Читает текстовые файлы внутри zip-архива (txt/md/html/исходники).
///
/// Каталоги, бинарные файлы и слишком большие записи пропускаются; вложенные архивы
/// (docx/zip) не раскрываются. Полезно для поведения GDS: содержимое `.zip` находилось
/// поиском.
pub fn read_zip_text_entries(path: &Path, size: u64) -> Option<Vec<ZipTextEntry>> {
    read_zip_text_entries_with_budget(path, size, MAX_ZIP_TOTAL_BYTES)
}

/// Как [`read_zip_text_entries`], но с явным суммарным бюджетом распаковки.
pub(super) fn read_zip_text_entries_with_budget(
    path: &Path,
    size: u64,
    total_limit: u64,
) -> Option<Vec<ZipTextEntry>> {
    let mut zip = open_zip(path, size)?;
    let names = zip_names(&zip);
    let mut budget = ZipBudget {
        remaining: total_limit,
    };
    let mut out = Vec::new();
    for name in names {
        if out.len() >= MAX_ZIP_TEXT_ENTRIES {
            break;
        }
        if name.ends_with('/') || name.contains("..") {
            continue;
        }
        let kind = crate::indexer::classify::classify(&name, &[]);
        let is_text = matches!(
            kind,
            crate::indexer::classify::Kind::Text | crate::indexer::classify::Kind::Html
        );
        if !is_text {
            continue;
        }
        let mut file = match zip.by_name(&name) {
            Ok(file) => file,
            Err(_) => continue,
        };
        let entry_size = file.size();
        if entry_size > MAX_ZIP_ENTRY_BYTES || !budget.take(entry_size) {
            continue;
        }
        let mut raw = Vec::with_capacity(entry_size.min(MAX_ZIP_ENTRY_BYTES) as usize);
        if (&mut file)
            .take(entry_size.min(MAX_ZIP_ENTRY_BYTES))
            .read_to_end(&mut raw)
            .is_err()
        {
            continue;
        }
        drop(file);
        let Some(text) = decode_text(&raw) else {
            continue;
        };
        let (content, title) = if kind == crate::indexer::classify::Kind::Html {
            (html_to_text(&text), extract_title(&text))
        } else {
            (text, None)
        };
        let content = content.trim().to_string();
        if content.is_empty() {
            continue;
        }
        out.push(ZipTextEntry {
            name,
            text: content,
            title,
            size: entry_size,
        });
    }
    Some(out)
}

/// Календарь iCalendar: события (SUMMARY/DESCRIPTION/LOCATION/участники).
pub(super) fn read_ics(path: &Path, size: u64) -> Extracted {
    let Some(text) = read_text_bytes(path, size) else {
        return empty();
    };
    let unfolded = unfold_ical(&text);
    let mut content = String::new();
    let mut title = None;
    for line in unfolded.lines() {
        let Some((raw_key, value)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        let value = unescape_ical(value);
        match key.as_str() {
            "SUMMARY" => {
                if title.is_none() && !value.trim().is_empty() {
                    title = Some(value.clone());
                }
                content.push_str(&value);
                content.push('\n');
            }
            "DESCRIPTION" | "LOCATION" | "ORGANIZER" | "ATTENDEE" | "COMMENT" | "CATEGORIES" => {
                if value.trim().is_empty() {
                    continue;
                }
                content.push_str(&value);
                content.push('\n');
            }
            _ => {}
        }
    }
    Extracted {
        content: content.trim().to_string(),
        title,
    }
}

/// Контакты vCard: имя, организация, должность, email/телефон, заметки.
pub(super) fn read_vcf(path: &Path, size: u64) -> Extracted {
    let Some(text) = read_text_bytes(path, size) else {
        return empty();
    };
    let unfolded = unfold_ical(&text);
    let mut content = String::new();
    let mut title = None;
    for line in unfolded.lines() {
        let Some((raw_key, value)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        let value = unescape_ical(value);
        if value.trim().is_empty() {
            continue;
        }
        match key.as_str() {
            "FN" => {
                if title.is_none() {
                    title = Some(value.clone());
                }
                content.push_str(&value);
                content.push('\n');
            }
            "N" => {
                // N:Фамилия;Имя;Отчество;…
                let parts: Vec<&str> = value.split(';').filter(|p| !p.trim().is_empty()).collect();
                if !parts.is_empty() {
                    content.push_str(&parts.join(" "));
                    content.push('\n');
                }
            }
            "ORG" | "TITLE" | "ROLE" | "EMAIL" | "TEL" | "NOTE" | "ADR" | "URL" => {
                content.push_str(&value.replace(';', " "));
                content.push('\n');
            }
            _ => {}
        }
    }
    Extracted {
        content: content.trim().to_string(),
        title,
    }
}

/// Склеивает «сложенные» строки iCalendar/vCard (продолжение начинается с пробела/таба).
pub(super) fn unfold_ical(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(normalized.len());
    for line in normalized.lines() {
        if let Some(rest) = line.strip_prefix([' ', '\t']) {
            out.push_str(rest);
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    out
}

/// Раскрывает escape-последовательности iCalendar/vCard (`\n`, `\,`, `\;`, `\\`).
pub(super) fn unescape_ical(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Устаревший `.doc` (OLE/CFB): эвристическое извлечение текста.
pub(super) fn read_legacy_doc(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    match crate::indexer::legacy_office::read_doc(path) {
        Some(content) => Extracted {
            content,
            title: None,
        },
        None => empty(),
    }
}

/// Устаревший `.xls` (OLE/CFB): строки BIFF SST.
pub(super) fn read_legacy_xls(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    match crate::indexer::legacy_office::read_xls(path) {
        Some(content) => Extracted {
            content,
            title: None,
        },
        None => empty(),
    }
}

/// Устаревший `.ppt` (OLE/CFB): текстовые атомы.
pub(super) fn read_legacy_ppt(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    match crate::indexer::legacy_office::read_ppt(path) {
        Some(content) => Extracted {
            content,
            title: None,
        },
        None => empty(),
    }
}

/// Письмо Outlook `.msg`: заголовки + тело. Метаданные — из того же разбора CFB.
pub(super) fn read_legacy_msg(path: &Path, size: u64) -> (Extracted, Option<EmailMeta>) {
    if size > max_content_bytes() {
        return (empty(), None);
    }
    let Some(mail) = crate::indexer::legacy_office::read_msg(path) else {
        return (empty(), None);
    };
    let mut content = String::new();
    for (name, value) in [
        ("from", &mail.meta.from),
        ("to", &mail.meta.to),
        ("cc", &mail.meta.cc),
        ("subject", &mail.meta.subject),
    ] {
        if !value.trim().is_empty() {
            content.push_str(name);
            content.push_str(": ");
            content.push_str(value);
            content.push('\n');
        }
    }
    content.push_str(&mail.body);
    let extracted = Extracted {
        content,
        title: if mail.meta.subject.trim().is_empty() {
            None
        } else {
            Some(mail.meta.subject.clone())
        },
    };
    (extracted, Some(mail.meta))
}

/// Изображение: метаданные EXIF (описание, автор, ПО, дата съёмки).
pub(super) fn read_image_metadata(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    let Ok(file) = fs::File::open(path) else {
        return empty();
    };
    let mut reader = std::io::BufReader::new(file);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) else {
        return empty();
    };
    let mut parts: Vec<String> = Vec::new();
    let mut title: Option<String> = None;
    for field in exif.fields() {
        let value = field.display_value().to_string();
        if value.trim().is_empty() {
            continue;
        }
        match field.tag {
            exif::Tag::ImageDescription => {
                title = Some(value.clone());
                parts.push(value);
            }
            exif::Tag::Artist | exif::Tag::Software | exif::Tag::DateTimeOriginal => {
                parts.push(value);
            }
            _ => {}
        }
    }
    Extracted {
        content: parts.join(" "),
        title,
    }
}

/// Аудио: метаданные ID3 (название, исполнитель, альбом, жанр).
pub(super) fn read_audio_metadata(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    let Ok(tag) = id3::Tag::read_from_path(path) else {
        return empty();
    };
    let mut parts: Vec<String> = Vec::new();
    let title = tag.title().map(str::to_string);
    if let Some(t) = tag.title() {
        parts.push(t.to_string());
    }
    if let Some(a) = tag.artist() {
        parts.push(a.to_string());
    }
    if let Some(a) = tag.album() {
        parts.push(a.to_string());
    }
    if let Some(g) = tag.genre() {
        parts.push(g.to_string());
    }
    Extracted {
        content: parts.join(" "),
        title,
    }
}

/// Собирает текст всех вхождений `<tag ...>…</tag>` в XML (без вложенности).
pub(super) fn extract_all_tags_text(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find(&open) {
        let abs = pos + rel;
        let Some(gt) = xml[abs..].find('>') else {
            break;
        };
        let start = abs + gt + 1;
        let Some(crel) = xml[start..].find(&close) else {
            break;
        };
        let end = start + crel;
        out.push_str(&xml[start..end]);
        out.push(' ');
        pos = end + close.len();
    }
    out
}

/// Превращает `word/document.xml` в текст: абзацы/строки → перевод строки,
/// табы → пробел, остальные теги убираются.
pub(super) fn docx_xml_to_text(xml: &str) -> String {
    let s = xml
        .replace("</w:p>", "\n")
        .replace("</w:tr>", "\n")
        .replace("<w:tab/>", " ")
        .replace("<w:br/>", "\n");
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out)
}

/// Извлекает значение `<tag>…</tag>` (без вложенных тегов).
pub(super) fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}"))?;
    let open_end = xml[start..].find('>')? + start;
    let rest = &xml[open_end + 1..];
    let close = rest.find(&format!("</{tag}>"))?;
    let value = rest[..close].trim();
    if value.is_empty() {
        None
    } else {
        Some(decode_entities(value))
    }
}

pub(super) fn read_rtf(path: &Path, size: u64) -> Extracted {
    match read_text_bytes(path, size) {
        Some(s) => Extracted {
            content: rtf_to_text(&s),
            title: None,
        },
        None => empty(),
    }
}

/// Примитивный RTF → текст: `\par`/`\line` → перевод строки, `\tab` → пробел,
/// `\'hh` → байт (декодируется по codepage из `\ansicpgN`), прочие управляющие слова
/// отбрасываются.
pub(super) fn rtf_to_text(rtf: &str) -> String {
    let chars: Vec<char> = rtf.chars().collect();
    let mut out = String::new();
    // Байты, собранные из `\'hh` подряд, декодируются по текущей кодовой странице.
    let mut pending: Vec<u8> = Vec::new();
    let mut codepage: u16 = 1252;
    let mut i = 0usize;

    /// Сбрасывает накопленные байты в строку согласно кодовой странице.
    fn flush(pending: &mut Vec<u8>, codepage: u16, out: &mut String) {
        if pending.is_empty() {
            return;
        }
        out.push_str(&decode_codepage(pending, codepage));
        pending.clear();
    }

    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    break;
                }
                if chars[i] == '\'' {
                    // \'hh — hex-escape (байт)
                    if i + 2 < chars.len() {
                        let hex: String = chars[i + 1..i + 3].iter().collect();
                        if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                            pending.push(byte);
                        }
                        i += 3;
                    } else {
                        i += 1;
                    }
                } else if chars[i].is_ascii_alphabetic() {
                    flush(&mut pending, codepage, &mut out);
                    let mut word = String::new();
                    while i < chars.len() && chars[i].is_ascii_alphabetic() {
                        word.push(chars[i]);
                        i += 1;
                    }
                    let mut number = String::new();
                    while i < chars.len() && (chars[i] == '-' || chars[i].is_ascii_digit()) {
                        number.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == ' ' {
                        i += 1;
                    }
                    match word.as_str() {
                        "par" | "line" => out.push('\n'),
                        "tab" => out.push(' '),
                        "ansicpg" => {
                            if let Ok(cp) = number.parse::<u16>() {
                                codepage = cp;
                            }
                        }
                        _ => {}
                    }
                } else {
                    flush(&mut pending, codepage, &mut out);
                    if matches!(chars[i], '\\' | '{' | '}') {
                        out.push(chars[i]);
                    }
                    i += 1;
                }
            }
            '{' | '}' => {
                flush(&mut pending, codepage, &mut out);
                i += 1;
            }
            c => {
                flush(&mut pending, codepage, &mut out);
                out.push(c);
                i += 1;
            }
        }
    }
    flush(&mut pending, codepage, &mut out);
    out
}

/// Декодирует байты по кодовой странице RTF (`\ansicpgN`).
///
/// Поддержаны кириллические (1251/866), западные (1252/1250) и UTF-8;
/// для прочих применяется 1252-совместимое lossy-декодирование.
pub(super) fn decode_codepage(bytes: &[u8], codepage: u16) -> String {
    match codepage {
        65001 => String::from_utf8_lossy(bytes).into_owned(),
        1251 => decode_single_byte(bytes, &CP1251_HIGH),
        866 => decode_single_byte(bytes, &CP866_HIGH),
        1250 => decode_single_byte(bytes, &CP1250_HIGH),
        _ => decode_single_byte(bytes, &CP1252_HIGH),
    }
}

/// Декодирует однобайтовую кодировку: ASCII как есть, старшие байты — по таблице
/// (128 символов для 0x80..=0xFF).
pub(crate) fn decode_single_byte(bytes: &[u8], high: &[char; 128]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            s.push(b as char);
        } else {
            s.push(high[(b - 0x80) as usize]);
        }
    }
    s
}

/// CP1252 (Windows-1252), 0x80..=0xFF.
pub(crate) const CP1252_HIGH: [char; 128] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    '\u{a0}', '¡', '¢', '£', '¤', '¥', '¦', '§', '¨', '©', 'ª', '«', '¬', '\u{ad}', '®', '¯', '°',
    '±', '²', '³', '´', 'µ', '¶', '·', '¸', '¹', 'º', '»', '¼', '½', '¾', '¿', 'À', 'Á', 'Â', 'Ã',
    'Ä', 'Å', 'Æ', 'Ç', 'È', 'É', 'Ê', 'Ë', 'Ì', 'Í', 'Î', 'Ï', 'Ð', 'Ñ', 'Ò', 'Ó', 'Ô', 'Õ', 'Ö',
    '×', 'Ø', 'Ù', 'Ú', 'Û', 'Ü', 'Ý', 'Þ', 'ß', 'à', 'á', 'â', 'ã', 'ä', 'å', 'æ', 'ç', 'è', 'é',
    'ê', 'ë', 'ì', 'í', 'î', 'ï', 'ð', 'ñ', 'ò', 'ó', 'ô', 'õ', 'ö', '÷', 'ø', 'ù', 'ú', 'û', 'ü',
    'ý', 'þ', 'ÿ',
];

/// CP1251 (Windows-1251), 0x80..=0xFF: кириллица.
pub(crate) const CP1251_HIGH: [char; 128] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', // 8x
    'ђ', '‘', '’', '“', '”', '•', '–', '—', '\u{98}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', // 9x
    '\u{a0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®',
    'Ї', // Ax
    '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї', // Bx
    'А', 'Б', 'В', 'Г', 'Д', 'Е', 'Ж', 'З', 'И', 'Й', 'К', 'Л', 'М', 'Н', 'О', 'П', // Cx
    'Р', 'С', 'Т', 'У', 'Ф', 'Х', 'Ц', 'Ч', 'Ш', 'Щ', 'Ъ', 'Ы', 'Ь', 'Э', 'Ю', 'Я', // Dx
    'а', 'б', 'в', 'г', 'д', 'е', 'ж', 'з', 'и', 'й', 'к', 'л', 'м', 'н', 'о', 'п', // Ex
    'р', 'с', 'т', 'у', 'ф', 'х', 'ц', 'ч', 'ш', 'щ', 'ъ', 'ы', 'ь', 'э', 'ю', 'я', // Fx
];

/// CP866 (DOS/кириллица), 0x80..=0xFF.
pub(super) const CP866_HIGH: [char; 128] = [
    'А', 'Б', 'В', 'Г', 'Д', 'Е', 'Ж', 'З', 'И', 'Й', 'К', 'Л', 'М', 'Н', 'О', 'П', // 8x
    'Р', 'С', 'Т', 'У', 'Ф', 'Х', 'Ц', 'Ч', 'Ш', 'Щ', 'Ъ', 'Ы', 'Ь', 'Э', 'Ю', 'Я', // 9x
    'а', 'б', 'в', 'г', 'д', 'е', 'ж', 'з', 'и', 'й', 'к', 'л', 'м', 'н', 'о', 'п', // Ax
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', // Bx
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', // Cx
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', // Dx
    'р', 'с', 'т', 'у', 'ф', 'х', 'ц', 'ч', 'ш', 'щ', 'ъ', 'ы', 'ь', 'э', 'ю', 'я', // Ex
    'Ё', 'ё', 'Є', 'є', 'Ї', 'ї', 'Ў', 'ў', '°', '∙', '·', '√', '№', '¤', '■', '\u{a0}', // Fx
];

/// CP1250 (Windows-1250, центральноевропейская), 0x80..=0xFF.
pub(super) const CP1250_HIGH: [char; 128] = [
    '€', '\u{81}', '‚', '\u{83}', '„', '…', '†', '‡', '\u{88}', '‰', 'Š', '‹', 'Ś', 'Ť', 'Ž', 'Ź',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '\u{98}', '™', 'š', '›', 'ś', 'ť', 'ž', 'ź',
    '\u{a0}', 'ˇ', '˘', 'Ł', '¤', 'Ą', '¦', '§', '¨', '©', 'Ş', '«', '¬', '\u{ad}', '®', 'Ż', '°',
    '±', '˛', 'ł', '´', 'µ', '¶', '·', '¸', 'ą', 'ş', '»', 'Ľ', '˝', 'ľ', 'ż', 'Ŕ', 'Á', 'Â', 'Ă',
    'Ä', 'Ĺ', 'Ć', 'Ç', 'Č', 'É', 'Ę', 'Ë', 'Ě', 'Í', 'Î', 'Ď', 'Đ', 'Ń', 'Ň', 'Ó', 'Ô', 'Ő', 'Ö',
    '×', 'Ř', 'Ů', 'Ú', 'Ű', 'Ü', 'Ý', 'Ţ', 'ß', 'ŕ', 'á', 'â', 'ă', 'ä', 'ĺ', 'ć', 'ç', 'č', 'é',
    'ę', 'ë', 'ě', 'í', 'î', 'ď', 'đ', 'ń', 'ň', 'ó', 'ô', 'ő', 'ö', '÷', 'ř', 'ů', 'ú', 'ű', 'ü',
    'ý', 'ţ', '˙',
];
