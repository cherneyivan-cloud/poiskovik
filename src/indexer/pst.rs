//! Почта Outlook из PST/OST через `pst-markdown` (чистый Rust, без MAPI).

use std::path::Path;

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

/// Описывает контейнер PST/OST, не читая письма целиком.
pub fn describe_pst(path: &Path) -> Result<PstInfo, String> {
    let pst = pst_markdown::Pst::open(path)
        .map_err(|e| format!("не удалось открыть PST/OST: {e:?} (занят Outlook?)"))?;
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
}
