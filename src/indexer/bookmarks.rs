//! Закладки браузеров: Chrome/Edge (JSON `Bookmarks`) и Firefox (`places.sqlite`).

use std::fs;
use std::path::{Path, PathBuf};

/// Закладка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkEntry {
    pub url: String,
    pub title: String,
    /// Путь папки (например, `Закладки/Работа`).
    pub folder: String,
}

/// Chrome/Edge: рекурсивный обход JSON-структуры `roots`.
pub fn read_chrome_bookmarks(path: &Path) -> Vec<BookmarkEntry> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(roots) = json.get("roots").and_then(|v| v.as_object()) {
        for node in roots.values() {
            walk_chrome_node(node, "", &mut out);
        }
    }
    out
}

fn walk_chrome_node(node: &serde_json::Value, folder: &str, out: &mut Vec<BookmarkEntry>) {
    let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("");
    match node.get("type").and_then(|v| v.as_str()) {
        Some("url") => {
            if let Some(url) = node.get("url").and_then(|v| v.as_str())
                && url.starts_with("http")
            {
                out.push(BookmarkEntry {
                    url: url.to_string(),
                    title: name.to_string(),
                    folder: folder.to_string(),
                });
            }
        }
        Some("folder") => {
            let nested = if folder.is_empty() {
                name.to_string()
            } else {
                format!("{folder}/{name}")
            };
            if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
                for child in children {
                    walk_chrome_node(child, &nested, out);
                }
            }
        }
        _ => {
            if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
                for child in children {
                    walk_chrome_node(child, folder, out);
                }
            }
        }
    }
}

/// Firefox: `moz_bookmarks` (type=1) + `moz_places`.
pub fn read_firefox_bookmarks(db: &Path) -> Vec<BookmarkEntry> {
    read_firefox_bookmarks_limited(db, usize::MAX)
}

/// Как [`read_firefox_bookmarks`], но читает не больше `max_rows` строк из таблиц.
pub fn read_firefox_bookmarks_limited(db: &Path, max_rows: usize) -> Vec<BookmarkEntry> {
    let Ok((place_columns, places)) =
        crate::indexer::history::read_table_as_strings_limited(db, "moz_places", max_rows)
    else {
        return Vec::new();
    };
    let Ok((mark_columns, marks)) = crate::indexer::history::read_table_as_strings_limited(
        db,
        "moz_bookmarks",
        max_rows.saturating_mul(4),
    ) else {
        return Vec::new();
    };

    let col = |cols: &[String], name: &str| cols.iter().position(|c| c == name);
    let (Some(pi_id), Some(pi_url)) = (col(&place_columns, "id"), col(&place_columns, "url"))
    else {
        return Vec::new();
    };
    let pi_title = col(&place_columns, "title");

    let mut places_by_id = std::collections::HashMap::new();
    for row in &places {
        let id = row.get(pi_id).cloned().unwrap_or_default();
        let url = row.get(pi_url).cloned().unwrap_or_default();
        let title = pi_title
            .and_then(|i| row.get(i))
            .cloned()
            .unwrap_or_default();
        places_by_id.insert(id, (url, title));
    }

    let (Some(bi_type), Some(bi_fk)) = (col(&mark_columns, "type"), col(&mark_columns, "fk"))
    else {
        return Vec::new();
    };
    let bi_title = col(&mark_columns, "title");

    let mut out = Vec::new();
    for row in &marks {
        if row.get(bi_type).map(String::as_str) != Some("1") {
            continue;
        }
        let Some(fk) = row.get(bi_fk) else {
            continue;
        };
        let Some((url, place_title)) = places_by_id.get(fk) else {
            continue;
        };
        if !url.starts_with("http") {
            continue;
        }
        let title = bi_title
            .and_then(|i| row.get(i))
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| place_title.clone());
        out.push(BookmarkEntry {
            url: url.clone(),
            title,
            folder: String::new(),
        });
    }
    out
}

/// Стандартные пути к файлам закладок.
pub fn default_bookmark_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        for profile in ["Default", "Profile 1", "Profile 2", "Profile 3"] {
            paths.push(
                local
                    .join("Google/Chrome/User Data")
                    .join(profile)
                    .join("Bookmarks"),
            );
            paths.push(
                local
                    .join("Microsoft/Edge/User Data")
                    .join(profile)
                    .join("Bookmarks"),
            );
        }
    }
    if let Some(app) = std::env::var_os("APPDATA") {
        let profiles = PathBuf::from(app).join("Mozilla/Firefox/Profiles");
        if let Ok(read) = fs::read_dir(&profiles) {
            for entry in read.flatten() {
                paths.push(entry.path().join("places.sqlite"));
            }
        }
    }
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        for profile in ["Default", "Profile 1"] {
            paths.push(
                home.join(".config/google-chrome")
                    .join(profile)
                    .join("Bookmarks"),
            );
            paths.push(
                home.join(".config/microsoft-edge")
                    .join(profile)
                    .join("Bookmarks"),
            );
            paths.push(
                home.join(".config/chromium")
                    .join(profile)
                    .join("Bookmarks"),
            );
        }
        paths.push(home.join("Library/Application Support/Google/Chrome/Default/Bookmarks"));
        let profiles = home.join(".mozilla/firefox");
        if let Ok(read) = fs::read_dir(&profiles) {
            for entry in read.flatten() {
                paths.push(entry.path().join("places.sqlite"));
            }
        }
    }
    paths
}

/// Собирает закладки из всех браузеров, дедуп по URL.
pub fn collect_bookmarks(limit: usize) -> Vec<BookmarkEntry> {
    let mut entries = Vec::new();
    for path in default_bookmark_paths() {
        if !path.exists() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.eq_ignore_ascii_case("Bookmarks") {
            entries.extend(read_chrome_bookmarks(&path));
        } else if name.eq_ignore_ascii_case("places.sqlite") {
            // SQLite может быть занят браузером — работаем с приватной копией.
            let Ok(tmp) = crate::indexer::temp_db::TempDb::new("bookmarks") else {
                continue;
            };
            if crate::indexer::history::prepare_db_copy(&path, tmp.path()) {
                entries.extend(read_firefox_bookmarks_limited(tmp.path(), limit));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| seen.insert(e.url.clone()));
    entries.truncate(limit);
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_json_is_walked_recursively() {
        let dir = std::env::temp_dir().join("poiskovik_bm_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Bookmarks");
        let json = r#"{
          "roots": {
            "bookmark_bar": {
              "type": "folder", "name": "Панель",
              "children": [
                {"type":"url","name":"zebrabm one","url":"https://example.com/zebra"},
                {"type":"folder","name":"Работа","children":[
                   {"type":"url","name":"zebrabm two","url":"https://example.com/work"}
                ]}
              ]
            },
            "other": {"type":"folder","name":"Другое","children":[]}
          }
        }"#;
        fs::write(&path, json).unwrap();
        let items = read_chrome_bookmarks(&path);
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|b| b.title == "zebrabm one"));
        assert!(items.iter().any(|b| b.folder.contains("Работа")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_json_returns_empty() {
        let dir = std::env::temp_dir().join("poiskovik_bm_bad");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Bookmarks");
        fs::write(&path, "{ not json").unwrap();
        assert!(read_chrome_bookmarks(&path).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
