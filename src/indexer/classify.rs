//! Классификация файлов по расширению.
//!
//! Правила — `docs/oracle.md` разделы 2.1–2.2 и живой `file_extensions_to_skip` (6.5).
//! Решение: файлы с «пропускаемым» расширением не индексируются вовсе (ни имя);
//! остальные — либо полный текст (text/html), либо только имя (name-only).

use crate::core::Category;

/// Что делать с файлом по его расширению.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Пропустить целиком (расширение в списке исключений).
    Skip,
    /// HTML: извлечь `<title>` и текст.
    Html,
    /// Текстовый файл: индексировать содержимое как есть.
    Text,
    /// DOCX (Office Open XML): извлечь текст из `word/document.xml`.
    Docx,
    /// XLSX (Office Open XML): извлечь текст/числа из листов.
    Xlsx,
    /// PPTX (Office Open XML): извлечь текст слайдов.
    Pptx,
    /// RTF: извлечь текст из управляющих последовательностей.
    Rtf,
    /// PDF: извлечь текст страниц.
    Pdf,
    /// Устаревший Word `.doc` (OLE/CFB): эвристическое извлечение текста.
    Doc,
    /// Устаревший Excel `.xls` (OLE/CFB): строки BIFF SST.
    Xls,
    /// Устаревший PowerPoint `.ppt` (OLE/CFB): текстовые атомы.
    Ppt,
    /// OpenDocument (`.odt`/`.ods`/`.odp`): текст из `content.xml`.
    Odf,
    /// FictionBook `.fb2`: текст книги (XML, без `<binary>`).
    Fb2,
    /// EPUB: текст из XHTML-файлов архива.
    Epub,
    /// ZIP-архив: индексируются текстовые файлы внутри (как в GDS).
    Zip,
    /// Календарь iCalendar `.ics`.
    Ics,
    /// Контакты vCard `.vcf`.
    Vcf,
    /// Письмо Outlook `.msg` (OLE/CFB): свойства subject/from/to + тело.
    Msg,
    /// Изображение: метаданные EXIF (описание, автор, ПО, дата).
    Image,
    /// Аудио: метаданные ID3 (название, исполнитель, альбом, жанр).
    Audio,
    /// Письмо `.eml` (RFC 822): заголовки + тело.
    Email,
    /// Почтовый архив `.mbox`: несколько писем.
    Mbox,
    /// Хранилище Outlook `.pst`: элементы (письма, встречи, контакты…) отдельными документами.
    Pst,
    /// Кэш Outlook `.ost` (тот же формат хранилища, что и PST).
    Ost,
    /// Чертёж AutoCAD `.dwg`: текст/атрибуты/размеры/таблицы.
    Dwg,
    /// Чертёж DXF: те же текстовые сущности.
    Dxf,
    /// Только имя файла (содержимое не извлекается).
    NameOnly,
}

const HTML_EXTS: &[&str] = &["html", "htm", "xhtml"];
const DOCX_EXTS: &[&str] = &["docx"];
const XLSX_EXTS: &[&str] = &["xlsx"];
const PPTX_EXTS: &[&str] = &["pptx"];
const RTF_EXTS: &[&str] = &["rtf"];
const PDF_EXTS: &[&str] = &["pdf"];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "tif", "tiff", "heic", "png"];
const AUDIO_EXTS: &[&str] = &["mp3"];
const EMAIL_EXTS: &[&str] = &["eml"];
const MBOX_EXTS: &[&str] = &["mbox"];
const PST_EXTS: &[&str] = &["pst"];
const OST_EXTS: &[&str] = &["ost"];
const DOC_EXTS: &[&str] = &["doc", "dot"];
const XLS_EXTS: &[&str] = &["xls", "xlt"];
const PPT_EXTS: &[&str] = &["ppt", "pps"];
const MSG_EXTS: &[&str] = &["msg"];
const ODF_EXTS: &[&str] = &["odt", "ods", "odp"];
const FB2_EXTS: &[&str] = &["fb2"];
const EPUB_EXTS: &[&str] = &["epub"];
const ZIP_EXTS: &[&str] = &["zip"];
const ICS_EXTS: &[&str] = &["ics"];
const VCF_EXTS: &[&str] = &["vcf"];
const TEXT_EXTS: &[&str] = &[
    "txt",
    "text",
    "md",
    "markdown",
    "log",
    "csv",
    "tsv",
    "json",
    "ini",
    "cfg",
    "conf",
    "toml",
    "yaml",
    "yml",
    "rst",
    "tex",
    "rs",
    "py",
    "js",
    "mjs",
    "ts",
    "tsx",
    "jsx",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "java",
    "go",
    "cs",
    "rb",
    "php",
    "sh",
    "ps1",
    "bat",
    "cmd",
    "sql",
    "gitignore",
    // SVG — это XML-текст, а не бинарное изображение: индексируется как текст.
    "svg",
];
const MEDIA_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "heic", "mp3", "wav", "flac", "ogg",
    "m4a", "aac", "mp4", "avi", "mkv", "mov", "wmv", "webm",
];
const OFFICE_EXTS: &[&str] = &[
    "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf",
];

/// Извлекает расширение в нижнем регистре (без точки). Для файлов без точки — пусто.
///
/// Dot-файлы без второй точки (`.gitignore`, `.dockerignore`) трактуются как текст:
/// это их имя, а не расширение, и такие файлы — обычно конфиги в открытом виде.
pub fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        // `.gitignore` → `gitignore`, `.bashrc` → `bashrc` (ведущая точка — часть имени).
        Some(("", ext)) if !ext.is_empty() => {
            let trimmed = ext.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                trimmed.to_ascii_lowercase()
            }
        }
        _ => String::new(),
    }
}

/// Определяет [`Kind`] по расширению с учётом списка исключений.
pub fn classify(name: &str, skip_extensions: &[String]) -> Kind {
    let ext = extension(name);
    if !ext.is_empty() && skip_extensions.iter().any(|s| s.eq_ignore_ascii_case(&ext)) {
        return Kind::Skip;
    }
    kind_and_category(&ext).0
}

/// Категория документа по расширению (когда содержимое недоступно или это имя-только).
pub fn category_for(name: &str) -> Category {
    kind_and_category(&extension(name)).1
}

/// Единая таблица: расширение → (что извлекать, какая категория результата).
fn kind_and_category(ext: &str) -> (Kind, Category) {
    if HTML_EXTS.contains(&ext) {
        (Kind::Html, Category::Web)
    } else if TEXT_EXTS.contains(&ext) {
        (Kind::Text, Category::Text)
    } else if DOCX_EXTS.contains(&ext) {
        (Kind::Docx, Category::Office)
    } else if XLSX_EXTS.contains(&ext) {
        (Kind::Xlsx, Category::Office)
    } else if PPTX_EXTS.contains(&ext) {
        (Kind::Pptx, Category::Office)
    } else if RTF_EXTS.contains(&ext) {
        (Kind::Rtf, Category::Office)
    } else if PDF_EXTS.contains(&ext) {
        (Kind::Pdf, Category::File)
    } else if DOC_EXTS.contains(&ext) {
        (Kind::Doc, Category::Office)
    } else if XLS_EXTS.contains(&ext) {
        (Kind::Xls, Category::Office)
    } else if PPT_EXTS.contains(&ext) {
        (Kind::Ppt, Category::Office)
    } else if MSG_EXTS.contains(&ext) {
        (Kind::Msg, Category::Email)
    } else if ODF_EXTS.contains(&ext) {
        (Kind::Odf, Category::Office)
    } else if FB2_EXTS.contains(&ext) {
        (Kind::Fb2, Category::Text)
    } else if EPUB_EXTS.contains(&ext) {
        (Kind::Epub, Category::Text)
    } else if ZIP_EXTS.contains(&ext) {
        (Kind::Zip, Category::File)
    } else if ICS_EXTS.contains(&ext) {
        (Kind::Ics, Category::Calendar)
    } else if VCF_EXTS.contains(&ext) {
        (Kind::Vcf, Category::Contact)
    } else if IMAGE_EXTS.contains(&ext) {
        (Kind::Image, Category::Media)
    } else if AUDIO_EXTS.contains(&ext) {
        (Kind::Audio, Category::Media)
    } else if EMAIL_EXTS.contains(&ext) {
        (Kind::Email, Category::Email)
    } else if MBOX_EXTS.contains(&ext) {
        (Kind::Mbox, Category::Email)
    } else if PST_EXTS.contains(&ext) {
        (Kind::Pst, Category::Email)
    } else if OST_EXTS.contains(&ext) {
        (Kind::Ost, Category::Email)
    } else if ext == "dwg" {
        (Kind::Dwg, Category::File)
    } else if ext == "dxf" {
        (Kind::Dxf, Category::File)
    } else if MEDIA_EXTS.contains(&ext) {
        (Kind::NameOnly, Category::Media)
    } else if OFFICE_EXTS.contains(&ext) {
        (Kind::NameOnly, Category::Office)
    } else {
        (Kind::NameOnly, Category::File)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skip() -> Vec<String> {
        crate::indexer::DEFAULT_SKIP_EXTENSIONS
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn extension_extraction() {
        assert_eq!(extension("a.txt"), "txt");
        assert_eq!(extension("ARCHIVE.TAR.GZ"), "gz");
        assert_eq!(extension("noext"), "");
        // Dot-файлы: ведущая точка — часть имени, но текст всё равно индексируется.
        assert_eq!(extension(".gitignore"), "gitignore");
        assert_eq!(classify(".gitignore", &skip()), Kind::Text);
    }

    #[test]
    fn svg_is_indexed_as_text() {
        assert_eq!(classify("logo.svg", &skip()), Kind::Text);
        assert_eq!(category_for("logo.svg"), Category::Text);
    }

    #[test]
    fn skip_list_wins_over_others() {
        assert_eq!(classify("x.tmp", &skip()), Kind::Skip);
        assert_eq!(classify("x.log", &skip()), Kind::Skip);
        assert_eq!(classify("x.xml", &skip()), Kind::Skip);
    }

    #[test]
    fn text_and_html_and_name_only() {
        let s = skip();
        assert_eq!(classify("readme.md", &s), Kind::Text);
        assert_eq!(classify("page.HTML", &s), Kind::Html);
        assert_eq!(classify("photo.jpg", &s), Kind::Image);
        assert_eq!(classify("data.bin", &s), Kind::NameOnly);
    }

    #[test]
    fn office_kinds() {
        let s = skip();
        assert_eq!(classify("doc.docx", &s), Kind::Docx);
        assert_eq!(classify("doc.RTF", &s), Kind::Rtf);
        assert_eq!(classify("doc.odt", &s), Kind::Odf);
        assert_eq!(classify("sheet.ods", &s), Kind::Odf);
        assert_eq!(classify("book.fb2", &s), Kind::Fb2);
        assert_eq!(classify("book.epub", &s), Kind::Epub);
        assert_eq!(classify("cal.ics", &s), Kind::Ics);
        assert_eq!(classify("me.vcf", &s), Kind::Vcf);
        assert_eq!(category_for("cal.ics"), Category::Calendar);
        assert_eq!(category_for("me.vcf"), Category::Contact);
    }

    #[test]
    fn outlook_stores_classify_as_email_and_stay_skipped_by_default() {
        let s = skip();
        // В списке пропускаемых по умолчанию PST/OST остаются вне индекса.
        assert_eq!(classify("mail.pst", &s), Kind::Skip);
        assert_eq!(classify("mail.ost", &s), Kind::Skip);
        // В тестовом режиме Outlook они классифицируются как почтовые хранилища.
        let no_skip: Vec<String> = s.into_iter().filter(|e| e != "pst" && e != "ost").collect();
        assert_eq!(classify("mail.PST", &no_skip), Kind::Pst);
        assert_eq!(classify("mail.OST", &no_skip), Kind::Ost);
        assert_eq!(category_for("mail.pst"), Category::Email);
        assert_eq!(category_for("mail.ost"), Category::Email);
    }

    #[test]
    fn media_kinds() {
        let s = skip();
        assert_eq!(classify("photo.jpg", &s), Kind::Image);
        assert_eq!(classify("song.mp3", &s), Kind::Audio);
        assert_eq!(category_for("photo.jpg"), Category::Media);
        assert_eq!(category_for("song.mp3"), Category::Media);
    }

    #[test]
    fn categories() {
        assert_eq!(category_for("a.md"), Category::Text);
        assert_eq!(category_for("a.html"), Category::Web);
        assert_eq!(category_for("a.mp3"), Category::Media);
        assert_eq!(category_for("a.docx"), Category::Office);
        assert_eq!(category_for("a.weird"), Category::File);
    }
}
