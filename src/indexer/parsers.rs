//! Извлечение текста из файлов.
//!
//! v1: текстовые файлы (UTF-8, lossy) и HTML (заголовок + текст). Бинарные файлы и
//! файлы больше лимита не читаются — индексируется только имя. v2 (pdf, docx и пр.) —
//! отдельные парсеры, добавляются по одному с golden-трейсой (PLAN.md, волна 2).

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;

use acadrust::entities::EntityType;
use acadrust::{DwgReader, DxfReader};
use id3::TagLike;

use crate::core::EmailMeta;
use crate::indexer::classify::Kind;

mod workers;
use workers::*;
pub use workers::{dwg_worker_loop, parser_worker_loop};
mod mail;
use mail::*;
pub use mail::{parse_mail_text, read_mbox_messages};
mod office;
use office::*;
pub(crate) use office::{CP1251_HIGH, CP1252_HIGH, decode_single_byte};
pub use office::{MAX_ZIP_TEXT_ENTRIES, ZipTextEntry, read_zip_text_entries};

/// Максимальный размер файла, содержимое которого извлекается (в байтах).
///
/// По умолчанию ограничения нет — индексируется содержимое файлов любого размера.
/// `GDESKTOP_MAX_CONTENT_MB` позволяет добровольно задать предел (МБ); файлы сверх
/// него индексируются только по имени.
pub fn max_content_bytes() -> u64 {
    use std::sync::OnceLock;
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mb = std::env::var("GDESKTOP_MAX_CONTENT_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(0);
        if mb == 0 { u64::MAX } else { mb * 1024 * 1024 }
    })
}

/// Результат извлечения.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Extracted {
    /// Извлечённый текст (для полнотекстового поиска и сниппетов).
    pub content: String,
    /// Мета-заголовок (например, `<title>` HTML-страницы).
    pub title: Option<String>,
}

/// Читает и извлекает содержимое согласно [`Kind`] (размер определяется здесь).
pub fn extract(path: &Path, kind: Kind) -> Extracted {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    extract_with_size(path, kind, size).0
}

/// Как [`extract`], но с уже известным размером файла (без повторного `metadata`).
///
/// Вместе с текстом возвращает метаданные письма (`from/to/cc/subject`) из **того же**
/// прохода: `.eml`/`.msg` читаются и разбираются один раз, а не дважды.
pub fn extract_with_size(path: &Path, kind: Kind, size: u64) -> (Extracted, Option<EmailMeta>) {
    match kind {
        Kind::Email => read_eml(path, size),
        Kind::Msg => read_legacy_msg(path, size),
        other => (extract_content(path, other, size), None),
    }
}

/// Текст для всех видов, кроме писем (метаданные писем возвращает [`extract_with_size`]).
fn extract_content(path: &Path, kind: Kind, size: u64) -> Extracted {
    match kind {
        Kind::Text => read_text(path, size),
        Kind::Html => read_html(path, size),
        Kind::Docx => read_docx(path, size),
        Kind::Xlsx => read_xlsx(path, size),
        Kind::Pptx => read_pptx(path, size),
        Kind::Rtf => read_rtf(path, size),
        Kind::Pdf => read_pdf(path, size),
        Kind::Doc => read_legacy_doc(path, size),
        Kind::Xls => read_legacy_xls(path, size),
        Kind::Ppt => read_legacy_ppt(path, size),
        Kind::Odf => read_odf(path, size),
        Kind::Fb2 => read_fb2(path, size),
        Kind::Epub => read_epub(path, size),
        // Содержимое zip индексируется отдельными документами (см. `scan`).
        Kind::Zip => Extracted::default(),
        Kind::Ics => read_ics(path, size),
        Kind::Vcf => read_vcf(path, size),
        Kind::Dwg => read_dwg(path, size),
        Kind::Dxf => read_dxf(path, size),
        Kind::Image => read_image_metadata(path, size),
        Kind::Audio => read_audio_metadata(path, size),
        // Агрегированный текст mbox; письма индексируются отдельно (`read_mbox_messages`).
        Kind::Mbox => read_mbox(path, size),
        // Письма обрабатываются в `extract_with_size` (вместе с метаданными).
        Kind::Email | Kind::Msg | Kind::NameOnly | Kind::Skip => Extracted::default(),
        // PST/OST раскрываются в отдельные документы в `build_documents_with_meta`.
        Kind::Pst | Kind::Ost => Extracted::default(),
    }
}

fn empty() -> Extracted {
    Extracted::default()
}

/// Читает файл; если он бинарный или слишком большой — возвращает `None`.
///
/// Поддержка кодировок: UTF-8/ASCII, UTF-16 (BOM LE/BE — частый случай в Windows:
/// `.url`, экспорт реестра, «Блокнот»), иначе — lossy UTF-8.
fn read_text_bytes(path: &Path, size: u64) -> Option<String> {
    if size > max_content_bytes() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    // Файл мог вырасти между metadata и read — проверяем фактический размер.
    if bytes.len() as u64 > max_content_bytes() {
        return None;
    }
    decode_text(&bytes)
}

/// Декодирует байты в строку, понимая BOM и UTF-16.
fn decode_text(bytes: &[u8]) -> Option<String> {
    // UTF-16 с BOM — проверяем ДО эвристики на NUL (в UTF-16 они везде).
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some(decode_utf16(rest, true));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some(decode_utf16(rest, false));
    }
    // UTF-8 BOM просто отбрасываем.
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if is_binary(body) {
        return None;
    }
    Some(String::from_utf8_lossy(body).into_owned())
}

/// UTF-16LE/BE без BOM: на нечётном хвосте отбрасываем последний байт.
fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        units.push(if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        });
    }
    String::from_utf16_lossy(&units)
}

/// Эвристика бинарного файла: нулевой байт в начале.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// Жёсткий предохранитель для сверхбольших текстовых файлов: `.txt`/plain-text
/// больше 2 ГиБ не читается целиком (иначе fs::read+decode съедают гигабайты
/// RAM и скан зависает). Метаданные/имя файла при этом индексируются.
pub const MAX_TEXT_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Помещается ли текстовый файл в лимит 2 ГиБ.
pub(crate) fn text_within_limit(size: u64) -> bool {
    size <= MAX_TEXT_FILE_BYTES
}

fn read_text(path: &Path, size: u64) -> Extracted {
    if !text_within_limit(size) {
        return empty();
    }
    match read_text_bytes(path, size) {
        Some(s) => Extracted {
            content: s,
            title: None,
        },
        None => empty(),
    }
}

fn read_html(path: &Path, size: u64) -> Extracted {
    let Some(s) = read_text_bytes(path, size) else {
        return empty();
    };
    Extracted {
        title: extract_title(&s),
        content: html_to_text(&s),
    }
}

/// DWG: текст, атрибуты, размеры, таблицы, слои и блоки через `acadrust`.
fn read_dwg(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    // Патологический чертёж может зациклиться внутри `acadrust` и намертво
    // подвесить весь скан (прогресс «замирает» на одном проценте).
    // Поэтому разбор идёт в дочернем процессе с таймаутом; в тестах — на месте.
    if !cfg!(test)
        && std::env::var_os("GDESKTOP_DWG_INPROCESS").is_none()
        && let Some(extracted) = read_isolated(WorkerKind::Dwg, path)
    {
        return extracted;
    }
    read_dwg_inline(path, size)
}

fn read_dwg_inline(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    let doc = match DwgReader::from_file(path).and_then(|mut reader| reader.read()) {
        Ok(doc) => doc,
        Err(_) => return empty(),
    };
    Extracted {
        content: collect_cad(&doc),
        title: None,
    }
}

fn read_dxf(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    let doc = match DxfReader::from_file(path).and_then(|reader| reader.read()) {
        Ok(doc) => doc,
        Err(_) => return empty(),
    };
    Extracted {
        content: collect_cad(&doc),
        title: None,
    }
}

/// Собирает текст чертежа с контекстными метками и без повторов.
fn collect_cad(doc: &acadrust::CadDocument) -> String {
    let mut out = String::new();
    let mut seen: HashSet<String> = HashSet::new();
    let add = |label: &str, value: &str, out: &mut String, seen: &mut HashSet<String>| {
        let text = collapse_ws(value);
        if text.is_empty() {
            return;
        }
        let line = format!("[{label}] {text}");
        if seen.insert(line.clone()) {
            out.push_str(&line);
            out.push('\n');
        }
    };

    for entity in doc.entities() {
        match entity {
            EntityType::Text(text) => add("Текст", &text.value, &mut out, &mut seen),
            EntityType::MText(text) => {
                add("МТекст", &clean_mtext(&text.value), &mut out, &mut seen)
            }
            EntityType::AttributeEntity(attr) => add(
                &format!("Атрибут {}", attr.tag),
                &attr.value,
                &mut out,
                &mut seen,
            ),
            EntityType::AttributeDefinition(attr) => add(
                &format!("Атрибут {}", attr.tag),
                &attr.default_value,
                &mut out,
                &mut seen,
            ),
            EntityType::Insert(insert) => {
                add("Блок", &insert.block_name, &mut out, &mut seen);
                for attr in &insert.attributes {
                    add(
                        &format!("Атрибут {}", attr.tag),
                        &attr.value,
                        &mut out,
                        &mut seen,
                    );
                }
            }
            EntityType::Dimension(dim) => {
                let base = dim.base();
                if let Some(text) = base.text_override() {
                    add("Размер", text, &mut out, &mut seen);
                } else {
                    add(
                        "Размер",
                        &format!("{:.2}", dim.measurement()),
                        &mut out,
                        &mut seen,
                    );
                }
            }
            EntityType::Table(table) => {
                for row in &table.rows {
                    for cell in &row.cells {
                        for content in &cell.contents {
                            add("Таблица", &content.value.text, &mut out, &mut seen);
                        }
                        add("Таблица", &cell.tooltip, &mut out, &mut seen);
                    }
                }
            }
            EntityType::MultiLeader(leader) => {
                add(
                    "МТекст",
                    &clean_mtext(&leader.context.text_string),
                    &mut out,
                    &mut seen,
                );
            }
            EntityType::Tolerance(tolerance) => add("Допуск", &tolerance.text, &mut out, &mut seen),
            _ => {}
        }
    }

    for layer in doc.layers.iter() {
        add("Слой", &layer.name, &mut out, &mut seen);
    }
    for block in doc.block_records.iter() {
        add("Блок", &block.name, &mut out, &mut seen);
        if !block.xref_path.is_empty() {
            add("Внешняя ссылка", &block.xref_path, &mut out, &mut seen);
        }
    }
    out
}

/// Убирает служебные коды MTEXT (`\P`, `\~`, `{\fArial;…}` и т. п.).
fn clean_mtext(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            match next {
                'P' | 'p' => {
                    out.push('\n');
                    i += 2;
                }
                '~' => {
                    out.push(' ');
                    i += 2;
                }
                '\\' | '{' | '}' => {
                    out.push(next);
                    i += 2;
                }
                'S' => {
                    // Стекированный текст: \Sверх/низ; — оставляем содержимое.
                    i += 2;
                    while i < chars.len() && chars[i] != ';' {
                        let ch = chars[i];
                        out.push(if ch == '^' || ch == '/' { ' ' } else { ch });
                        i += 1;
                    }
                    if i < chars.len() {
                        i += 1;
                    }
                }
                _ => {
                    // Формат-код до ';' (шрифт, высота, цвет): пропускаем.
                    i += 2;
                    while i < chars.len() && chars[i] != ';' && chars[i] != '\\' {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == ';' {
                        i += 1;
                    }
                }
            }
        } else if c == '{' || c == '}' {
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    collapse_ws(&out)
}

fn collapse_ws(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// PDF: текст страниц через `lopdf`.
///
/// Как и DWG, патологический/повреждённый PDF может зависнуть внутри парсера
/// или занять гигабайты памяти — разбор идёт в постоянном воркере с таймаутом;
/// в тестах и при `GDESKTOP_PDF_INPROCESS=1` — на месте.
fn read_pdf(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    if !cfg!(test)
        && std::env::var_os("GDESKTOP_PDF_INPROCESS").is_none()
        && let Some(extracted) = read_isolated(WorkerKind::Pdf, path)
    {
        return extracted;
    }
    read_pdf_inline(path, size)
}

fn read_pdf_inline(path: &Path, size: u64) -> Extracted {
    if size > max_content_bytes() {
        return empty();
    }
    let Ok(doc) = lopdf::Document::load(path) else {
        return empty();
    };
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    if pages.is_empty() {
        return empty();
    }
    match doc.extract_text(&pages) {
        Ok(text) => Extracted {
            content: text,
            title: pdf_title(&doc),
        },
        Err(_) => empty(),
    }
}

/// Заголовок PDF из `Info` → `/Title` (строка PDF: UTF-16BE с BOM, CP1251 или PDFDocEncoding).
fn pdf_title(doc: &lopdf::Document) -> Option<String> {
    let info = match doc.trailer.get(b"Info").ok()? {
        lopdf::Object::Reference(id) => doc.get_dictionary(*id).ok()?,
        lopdf::Object::Dictionary(dict) => dict,
        _ => return None,
    };
    // Важно брать **сырые байты**: `Object::as_str()` делает lossy-декодирование,
    // после которого CP1251 уже не восстановить («ÒÏ-ÒÎÌ…» вместо «ТП-ТОМ…»).
    let obj = info.get(b"Title").ok()?;
    let bytes: Vec<u8> = match obj {
        lopdf::Object::String(bytes, _) => bytes.clone(),
        other => other.as_str().ok()?.to_vec(),
    };
    let text = decode_pdf_text(&bytes);
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Декодирует строку PDF (UTF-16BE с BOM, UTF-8 с BOM, иначе — эвристика кодировки).
///
/// По стандарту строка без BOM — PDFDocEncoding (≈ CP1252), но Windows-программы часто
/// пишут туда **CP1251** (например, `Microsoft Word - ÒÏ-ÒÎÌ…`). Поэтому без BOM:
/// 1) валидный UTF-8 с не-ASCII — берём UTF-8;
/// 2) если CP1251 даёт кириллицу, а PDFDoc — нет, берём CP1251;
/// 3) иначе PDFDocEncoding.
fn decode_pdf_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes)
        && !text.is_ascii()
    {
        return text.to_string();
    }
    let pdfdoc = decode_single_byte(bytes, &CP1252_HIGH);
    let cp1251 = decode_single_byte(bytes, &CP1251_HIGH);
    let cyrillic = |s: &str| {
        s.chars()
            .filter(|c| ('\u{0400}'..='\u{04FF}').contains(c))
            .count()
    };
    let high = bytes.iter().filter(|b| **b >= 0x80).count();
    // Два и более «высоких» байта, ставших кириллицей, — это CP1251 (русские документы
    // Windows). Латинские акценты («café») с 1 таким байтом не трогаем.
    if high >= 2 && cyrillic(&cp1251) + 1 >= high {
        cp1251
    } else {
        pdfdoc
    }
}

/// Извлекает значение `<title>…</title>` (регистронезависимо).
pub fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after = &lower[start..];
    let open_end = after.find('>')?;
    let body = &html[start + open_end + 1..];
    let body_lower = &lower[start + open_end + 1..];
    let close = body_lower.find("</title")?;
    Some(body[..close].trim().to_string())
}

/// Преобразует HTML в текст: убирает script/style, теги, декодирует сущности.
pub fn html_to_text(html: &str) -> String {
    let without_scripts = remove_tag_blocks(html, "script");
    let without_styles = remove_tag_blocks(&without_scripts, "style");
    let mut out = String::new();
    let mut in_tag = false;
    for c in without_styles.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out)
}

/// Удаляет `<tag>…</tag>` блоки целиком (регистронезависимо, наивно — без вложенности).
fn remove_tag_blocks(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(&open) {
        let abs = pos + rel;
        out.push_str(&html[pos..abs]);
        match lower[abs..].find(&close) {
            Some(crel) => {
                let cabs = abs + crel;
                match lower[cabs..].find('>') {
                    Some(gt) => pos = cabs + gt + 1,
                    None => {
                        pos = html.len();
                        break;
                    }
                }
            }
            None => {
                pos = html.len();
                break;
            }
        }
    }
    out.push_str(&html[pos..]);
    out
}

/// Декодирует базовые HTML-сущности.
fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests;

#[cfg(all(test, windows))]
mod pool_tests;
