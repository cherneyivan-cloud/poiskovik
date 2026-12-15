//! Модели данных ядра.
//!
//! Поля и категории соответствуют эталону `docs/oracle.md` (разделы 3.3–3.4):
//! структура результата GDS — title, url, snippet, time (FILETIME), category.

use serde::{Deserialize, Serialize};

/// Идентификатор документа в индексе.
pub type DocId = u64;

/// Категории результатов GDS (Windows): `docs/oracle.md` раздел 3.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Category {
    /// Обычный файл (по умолчанию; индексируется имя + по возможности содержимое).
    File,
    /// Текстовый файл (txt, md, log, csv…) — полный текст.
    Text,
    /// Офисные документы (docx, xlsx, pptx).
    Office,
    /// Медиа (image/audio/video) — только метаданные.
    Media,
    Email,
    Web,
    /// Instant messaging / chat.
    Im,
    Contact,
    Calendar,
    Task,
    Note,
    Journal,
    Chat,
    Shortcut,
}

impl Category {
    /// Значение, которое оригинал клал в `<category>` XML-ответа (для файлов — "file").
    pub fn as_xml_str(self) -> &'static str {
        use Category::*;
        match self {
            File | Text | Office | Media | Shortcut => "file",
            Email => "email",
            Web => "web",
            Im | Chat => "chat",
            Contact => "contact",
            Calendar => "calendar",
            Task => "task",
            Note => "note",
            Journal => "journal",
        }
    }
}

/// Метаданные письма (для операторов `subject:`/`from:`/`to:`/`cc:`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailMeta {
    pub from: String,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
}

/// Документ, попадающий в индекс (фаза 2 создаёт, фаза 3 ищет).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: DocId,
    /// Полный путь (для файлов — путь; для прочего — «URL» в терминах GDS).
    pub path: String,
    /// Имя файла; используется как `title` по умолчанию (oracle 3.4).
    pub file_name: String,
    pub category: Category,
    /// Размер в байтах.
    pub size: u64,
    /// Время последнего изменения, epoch ms (для сортировки RECENCY, oracle 3.1).
    pub mtime_ms: i64,
    /// Мета-заголовок (например, `title` из HTML); если нет — берётся `file_name`.
    pub title: Option<String>,
    /// Полный извлечённый текст (для полнотекстового поиска и сниппетов).
    pub content: String,
    /// Метаданные письма (для писем `.eml`/`.mbox`).
    ///
    /// В `Box` — чтобы у обычных файлов документ не носил в себе ~130 байт под письмо:
    /// при индексе в миллионы файлов это сотни мегабайт.
    #[serde(default)]
    pub email: Option<Box<EmailMeta>>,
}

impl Document {
    /// Заголовок результата по правилам GDS: мета-заголовок, иначе имя файла.
    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.file_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_title_falls_back_to_file_name() {
        let doc = Document {
            id: 1,
            path: "C:\\t\\a.txt".into(),
            file_name: "a.txt".into(),
            category: Category::Text,
            size: 10,
            mtime_ms: 1,
            title: None,
            content: String::new(),
            email: None,
        };
        assert_eq!(doc.display_title(), "a.txt");

        let mut doc = doc;
        doc.title = Some("Заголовок".into());
        assert_eq!(doc.display_title(), "Заголовок");
    }

    #[test]
    fn categories_match_gds_xml_strings() {
        assert_eq!(Category::File.as_xml_str(), "file");
        assert_eq!(Category::Email.as_xml_str(), "email");
        assert_eq!(Category::Im.as_xml_str(), "chat");
    }
}
