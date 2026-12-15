//! Почта Thunderbird: gloda (`global-messages-db.sqlite`) и локальные папки-файлы mbox.
//!
//! Сам формат Mork (адресные книги/индексы папок) не разбирается, но письма в профиле
//! лежат в mbox-файлах без расширений (`Inbox`, `Sent`, `Archives`, …) — их и читаем.

use std::fs;
use std::path::{Path, PathBuf};

/// Письмо из Thunderbird.
#[derive(Debug, Clone)]
pub struct GlodaMessage {
    pub subject: String,
    pub body: String,
    /// Отправитель (для метаданных письма).
    pub from: String,
    /// Получатели.
    pub to: String,
}

/// Читает письма из gloda-базы (копией с WAL, чтобы не мешать Thunderbird).
pub fn read_gloda(db: &Path, limit: usize) -> Result<Vec<GlodaMessage>, String> {
    let tmp = crate::indexer::temp_db::TempDb::new("gloda")
        .map_err(|e| format!("не удалось создать временную копию: {e}"))?;
    if !crate::indexer::history::prepare_db_copy(db, tmp.path()) {
        return Err("не удалось скопировать gloda-базу".into());
    }
    read_from_copy(tmp.path(), limit)
}

fn read_from_copy(db: &Path, limit: usize) -> Result<Vec<GlodaMessage>, String> {
    let (columns, rows) = crate::indexer::history::read_table_as_strings_limited(
        db,
        "messagesText_content",
        limit.max(1),
    )?;
    let idx = |name: &str| columns.iter().position(|c| c == name);
    let idx_subject = idx("c0subject");
    let idx_body = idx("c1body");
    if idx_subject.is_none() && idx_body.is_none() {
        return Err("в messagesText_content нет c0subject/c1body".into());
    }
    let mut out = Vec::new();
    for row in rows {
        if out.len() >= limit {
            break;
        }
        let subject = idx_subject
            .and_then(|i| row.get(i))
            .cloned()
            .unwrap_or_default();
        let body = idx_body
            .and_then(|i| row.get(i))
            .cloned()
            .unwrap_or_default();
        if subject.trim().is_empty() && body.trim().is_empty() {
            continue;
        }
        out.push(GlodaMessage {
            subject,
            body,
            from: String::new(),
            to: String::new(),
        });
    }
    Ok(out)
}

/// Читает письма из локальных папок профиля Thunderbird (mbox без расширений).
///
/// Thunderbird хранит папки файлами `Inbox`, `Sent`, `Drafts`, `Archives`, `Trash`,
/// `Templates`, `Junk`, `Unsent Messages`; рядом лежат служебные `.msf` (индексы Mork) —
/// их пропускаем, как и всё с расширением. Письма разделены строкой `From `.
pub fn read_profile_messages(profile: &Path, limit: usize) -> Result<Vec<GlodaMessage>, String> {
    use std::io::{BufRead, BufReader};

    /// Больше этого файл mbox не читаем (иначе гигабайты в память).
    const MAX_MBOX_BYTES: u64 = 256 * 1024 * 1024;
    /// Ограничение на одно письмо (вложения в base64 бывают огромными).
    const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

    if !profile.is_dir() {
        return Err(format!("профиль не найден: {}", profile.display()));
    }
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(profile)
        .max_depth(4)
        .into_iter()
        .flatten()
    {
        if out.len() >= limit {
            break;
        }
        let path = entry.path();
        if !entry.file_type().is_file() || !is_mbox_file(path) {
            continue;
        }
        if fs::metadata(path)
            .map(|m| m.len() > MAX_MBOX_BYTES)
            .unwrap_or(true)
        {
            continue;
        }

        // Потоковый разбор: не держим в памяти весь mbox (он может быть гигабайтным).
        let Ok(file) = fs::File::open(path) else {
            continue;
        };
        let mut current = String::new();
        let mut skipping = false;
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            if line.starts_with("From ") {
                if !current.trim().is_empty() {
                    push_message(&mut out, &current, limit);
                }
                current.clear();
                skipping = false;
                if out.len() >= limit {
                    break;
                }
                continue;
            }
            if skipping {
                continue;
            }
            if current.len() + line.len() + 1 > MAX_MESSAGE_BYTES {
                // Слишком большое письмо пропускаем целиком, но продолжаем читать файл.
                skipping = true;
                current.clear();
                continue;
            }
            current.push_str(&line);
            current.push('\n');
        }
        if out.len() < limit && !current.trim().is_empty() {
            push_message(&mut out, &current, limit);
        }
    }
    if out.is_empty() {
        return Err(format!(
            "в профиле {} не найдено писем (нет mbox-папок Inbox/Sent/… или они пусты)",
            profile.display()
        ));
    }
    Ok(out)
}

/// Разбирает одно письмо и добавляет в `out` (если есть текст).
fn push_message(out: &mut Vec<GlodaMessage>, message: &str, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let (meta, body) = crate::indexer::parsers::parse_mail_text(message);
    if meta.subject.trim().is_empty() && body.trim().is_empty() {
        return;
    }
    out.push(GlodaMessage {
        subject: meta.subject,
        from: meta.from,
        to: meta.to,
        body,
    });
}

/// Похоже ли файл на mbox-папку Thunderbird.
fn is_mbox_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let known = matches!(
        name,
        "Inbox"
            | "Sent"
            | "Drafts"
            | "Archives"
            | "Templates"
            | "Trash"
            | "Junk"
            | "Bulk Mail"
            | "Unsent Messages"
    );
    if known {
        return true;
    }
    // Папки пользователя: без расширения, но с mbox-признаком в начале файла.
    // Читаем только первые 4 КБ: файл может быть гигабайтным.
    use std::io::Read;
    let has_extension = name.rsplit_once('.').is_some_and(|(_, ext)| {
        !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    if has_extension {
        return false;
    }
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4096];
    let Ok(n) = file.take(4096).read(&mut head) else {
        return false;
    };
    let text = String::from_utf8_lossy(&head[..n]);
    text.starts_with("From ") || text.contains("\nX-Mozilla-Status:") || text.contains("\nFrom - ")
}

/// Делит mbox на письма по строкам, начинающимся с `From ` (используется в тестах;
/// рабочий путь — потоковый разбор в `read_profile_messages`).
#[cfg(test)]
fn split_mbox(text: &str) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n");
    let mut messages = Vec::new();
    let mut current = String::new();
    for line in normalized.lines() {
        if line.starts_with("From ") {
            if !current.trim().is_empty() {
                messages.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        messages.push(current);
    }
    messages
}

/// Стандартные каталоги профилей Thunderbird.
pub fn default_profile_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(app) = std::env::var_os("APPDATA") {
        let profiles = PathBuf::from(app).join("Thunderbird/Profiles");
        if let Ok(read) = fs::read_dir(&profiles) {
            for entry in read.flatten() {
                if entry.path().is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    }
    dirs
}

/// Стандартные пути к gloda-базам Thunderbird.
pub fn default_gloda_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(app) = std::env::var_os("APPDATA") {
        let profiles = PathBuf::from(app).join("Thunderbird/Profiles");
        if let Ok(read) = fs::read_dir(&profiles) {
            for entry in read.flatten() {
                paths.push(entry.path().join("global-messages-db.sqlite"));
            }
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_db_is_reported() {
        let dir = std::env::temp_dir().join("poiskovik_gloda_missing");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("nope.sqlite");
        assert!(read_gloda(&path, 10).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn splits_mbox_into_messages() {
        let raw = "From - Mon Jan 1 00:00:00 2026\nSubject: First\nFrom: a@b\n\nbody one\n\
                   From - Tue Jan 2 00:00:00 2026\nSubject: Second\n\nbody two\n";
        let messages = split_mbox(raw);
        assert_eq!(messages.len(), 2);
        assert!(messages[0].contains("Subject: First"));
        assert!(messages[1].contains("body two"));
    }

    #[test]
    fn profile_mbox_files_are_read() {
        let dir = std::env::temp_dir().join("poiskovik_tb_profile");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Inbox"),
            "From - Mon Jan 1 00:00:00 2026\nSubject: Первое письмо\nFrom: a@b\n\nтело один\n\
             From - Tue Jan 2 00:00:00 2026\nSubject: Второе письмо\n\nтело два\n",
        )
        .unwrap();
        // Служебный индекс Mork — не должен читаться.
        fs::write(dir.join("Inbox.msf"), "@$${1:2}бред").unwrap();
        let messages = read_profile_messages(&dir, 10).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].subject, "Первое письмо");
        assert_eq!(messages[1].subject, "Второе письмо");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_limit_stops_early() {
        let dir = std::env::temp_dir().join("poiskovik_tb_limit");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Inbox"),
            "From - Mon Jan 1 00:00:00 2026\nSubject: One\n\nтело\n\
             From - Mon Jan 2 00:00:00 2026\nSubject: Two\n\nтело\n\
             From - Mon Jan 3 00:00:00 2026\nSubject: Three\n\nтело\n",
        )
        .unwrap();
        let messages = read_profile_messages(&dir, 2).unwrap();
        assert_eq!(messages.len(), 2, "лимит должен применяться при чтении");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_profile_is_reported() {
        let dir = std::env::temp_dir().join("poiskovik_tb_empty");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(read_profile_messages(&dir, 10).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
