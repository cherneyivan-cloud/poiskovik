//! Веб-история браузеров: минимальный pure-Rust reader SQLite.
//!
//! Читает таблицы `urls` (Chrome/Edge) и `moz_places` (Firefox) напрямую из файлов
//! истории, без C-зависимостей (`rusqlite` требует C-компилятор, которого на целевой
//! машине нет).
//!
//! Поддержано: страницы кратные степени двойки, UTF-8/UTF-16-текст, overflow-страницы,
//! b-tree таблиц (leaf/interior). Не поддержано: индексы (не нужны), WAL-незакоммиченные
//! данные (читаем основной файл).

use std::fs;
use std::path::{Path, PathBuf};

/// Запись истории.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    /// Время последнего посещения, epoch ms.
    pub mtime_ms: i64,
}

#[derive(Debug, Clone)]
enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob,
}

impl Val {
    fn as_text(&self) -> String {
        match self {
            Val::Text(s) => s.clone(),
            Val::Int(i) => i.to_string(),
            Val::Real(f) => f.to_string(),
            Val::Null | Val::Blob => String::new(),
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            Val::Int(i) => Some(*i),
            Val::Real(f) => Some(*f as i64),
            Val::Text(s) => s.parse().ok(),
            _ => None,
        }
    }
}

/// Читатель файла SQLite (только чтение, без индексов).
struct SqliteReader {
    data: Vec<u8>,
    page_size: usize,
    usable: usize,
    encoding: u16,
}

impl SqliteReader {
    fn open(path: &Path) -> Result<Self, String> {
        // Не читаем гигантские базы целиком: это внешний (недоверенный) файл.
        const MAX_DB_BYTES: u64 = 512 * 1024 * 1024;
        if let Ok(meta) = fs::metadata(path)
            && meta.len() > MAX_DB_BYTES
        {
            return Err(format!(
                "база слишком большая: {} байт (лимит {MAX_DB_BYTES})",
                meta.len()
            ));
        }
        let data = fs::read(path).map_err(|e| format!("{path:?}: {e}"))?;
        if data.len() < 100 || &data[..16] != b"SQLite format 3\0" {
            return Err("не SQLite-файл".into());
        }
        let mut page_size = u16::from_be_bytes([data[16], data[17]]) as usize;
        if page_size == 1 {
            page_size = 65536;
        }
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(format!("некорректный размер страницы: {page_size}"));
        }
        let reserved = data[20] as usize;
        let usable = page_size - reserved;
        let encoding = u32::from_be_bytes([data[56], data[57], data[58], data[59]]);
        let encoding = match encoding {
            2 => 2,
            3 => 3,
            _ => 1,
        };
        Ok(Self {
            data,
            page_size,
            usable,
            encoding,
        })
    }

    fn page(&self, page_no: u32) -> Option<&[u8]> {
        if page_no == 0 {
            return None;
        }
        let start = (page_no as usize - 1) * self.page_size;
        let end = start + self.page_size;
        if end <= self.data.len() {
            Some(&self.data[start..end])
        } else {
            None
        }
    }

    fn varint(&self, buf: &[u8], pos: &mut usize) -> Option<u64> {
        let mut value: u64 = 0;
        for i in 0..9 {
            let byte = *buf.get(*pos)?;
            *pos += 1;
            if i == 8 {
                value = (value << 8) | u64::from(byte);
                return Some(value);
            }
            value = (value << 7) | u64::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// Читает не больше `max_rows` строк (ранний выход из обхода b-tree).
    fn read_table_limited(&self, root: u32, max_rows: usize) -> Result<Vec<Vec<Val>>, String> {
        let mut rows = Vec::new();
        self.walk_table(root, &mut rows, 0, max_rows)?;
        Ok(rows)
    }

    fn walk_table(
        &self,
        page_no: u32,
        rows: &mut Vec<Vec<Val>>,
        depth: usize,
        max_rows: usize,
    ) -> Result<(), String> {
        if rows.len() >= max_rows {
            return Ok(());
        }
        if depth > 100 {
            return Err("слишком глубокая b-tree".into());
        }
        let page = self
            .page(page_no)
            .ok_or_else(|| format!("нет страницы {page_no}"))?;
        let hdr = if page_no == 1 { 100 } else { 0 };
        let kind = *page.get(hdr).ok_or("b-tree header")?;
        let ncell = u16::from_be_bytes([
            *page.get(hdr + 3).ok_or("ncell")?,
            *page.get(hdr + 4).ok_or("ncell")?,
        ]) as usize;
        let ptr_base = hdr + if kind == 2 || kind == 5 { 12 } else { 8 };

        match kind {
            13 => {
                for i in 0..ncell {
                    if rows.len() >= max_rows {
                        break;
                    }
                    let off = u16::from_be_bytes([
                        *page.get(ptr_base + 2 * i).ok_or("ptr")?,
                        *page.get(ptr_base + 2 * i + 1).ok_or("ptr")?,
                    ]) as usize;
                    if let Some(payload) = self.table_leaf_payload(page, off)
                        && let Some(record) = self.parse_record(&payload)
                    {
                        rows.push(record);
                    }
                }
            }
            5 => {
                for i in 0..ncell {
                    if rows.len() >= max_rows {
                        break;
                    }
                    let off = u16::from_be_bytes([
                        *page.get(ptr_base + 2 * i).ok_or("ptr")?,
                        *page.get(ptr_base + 2 * i + 1).ok_or("ptr")?,
                    ]) as usize;
                    let child = u32::from_be_bytes([
                        *page.get(off).ok_or("child")?,
                        *page.get(off + 1).ok_or("child")?,
                        *page.get(off + 2).ok_or("child")?,
                        *page.get(off + 3).ok_or("child")?,
                    ]);
                    self.walk_table(child, rows, depth + 1, max_rows)?;
                }
                if rows.len() < max_rows {
                    let right = u32::from_be_bytes([
                        *page.get(hdr + 8).ok_or("right")?,
                        *page.get(hdr + 9).ok_or("right")?,
                        *page.get(hdr + 10).ok_or("right")?,
                        *page.get(hdr + 11).ok_or("right")?,
                    ]);
                    if right != 0 {
                        self.walk_table(right, rows, depth + 1, max_rows)?;
                    }
                }
            }
            other => return Err(format!("неподдерживаемый тип b-tree: {other}")),
        }
        Ok(())
    }

    /// Payload ячейки leaf-таблицы (с учётом overflow-страниц).
    fn table_leaf_payload(&self, page: &[u8], cell_off: usize) -> Option<Vec<u8>> {
        let mut pos = cell_off;
        // Ограничение на размер записи: payload_len — varint из недоверенного файла.
        const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
        let payload_len = self.varint(page, &mut pos)? as usize;
        if payload_len > MAX_PAYLOAD_BYTES {
            return None;
        }
        let _rowid = self.varint(page, &mut pos)?;

        let max_local = self.usable.saturating_sub(35);
        let local;
        let mut overflow_page = 0u32;
        if payload_len <= max_local {
            local = payload_len;
        } else {
            let min_local = (self.usable.saturating_sub(12)) * 32 / 255 - 23;
            local = min_local + (payload_len - min_local) % (self.usable - 4);
            let ptr = pos + local;
            overflow_page = u32::from_be_bytes([
                *page.get(ptr)?,
                *page.get(ptr + 1)?,
                *page.get(ptr + 2)?,
                *page.get(ptr + 3)?,
            ]);
        }

        let mut payload = Vec::with_capacity(payload_len.min(MAX_PAYLOAD_BYTES));
        payload.extend_from_slice(page.get(pos..pos + local)?);
        let mut remaining = payload_len.saturating_sub(local);
        let mut next = overflow_page;
        let mut guard = 0;
        while remaining > 0 && next != 0 && guard < 100_000 {
            guard += 1;
            let op = self.page(next)?;
            next = u32::from_be_bytes([op[0], op[1], op[2], op[3]]);
            let take = remaining.min(self.usable - 4);
            payload.extend_from_slice(op.get(4..4 + take)?);
            remaining -= take;
        }
        Some(payload)
    }

    fn parse_record(&self, payload: &[u8]) -> Option<Vec<Val>> {
        let mut pos = 0usize;
        let header_len = self.varint(payload, &mut pos)? as usize;
        let mut serials = Vec::new();
        while pos < header_len {
            serials.push(self.varint(payload, &mut pos)?);
        }
        let mut data_pos = header_len;
        let mut out = Vec::with_capacity(serials.len());
        for st in serials {
            let (val, len) = self.decode_value(st, payload, data_pos)?;
            data_pos += len;
            out.push(val);
        }
        Some(out)
    }

    fn decode_value(&self, serial: u64, payload: &[u8], pos: usize) -> Option<(Val, usize)> {
        match serial {
            0 => Some((Val::Null, 0)),
            1..=6 => {
                let len = [1usize, 2, 3, 4, 6, 8][(serial - 1) as usize];
                let raw = payload.get(pos..pos + len)?;
                let mut value: i64 = if raw[0] & 0x80 != 0 { -1 } else { 0 };
                for &b in raw {
                    value = (value << 8) | i64::from(b);
                }
                Some((Val::Int(value), len))
            }
            7 => {
                let raw = payload.get(pos..pos + 8)?;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(raw);
                Some((Val::Real(f64::from_be_bytes(arr)), 8))
            }
            8 => Some((Val::Int(0), 0)),
            9 => Some((Val::Int(1), 0)),
            10 | 11 => Some((Val::Null, 0)),
            n if n >= 12 => {
                let is_text = n % 2 == 1;
                let len = if is_text {
                    ((n - 13) / 2) as usize
                } else {
                    ((n - 12) / 2) as usize
                };
                let raw = payload.get(pos..pos + len)?;
                if is_text {
                    let text = match self.encoding {
                        2 => decode_utf16(raw, true),
                        3 => decode_utf16(raw, false),
                        _ => String::from_utf8_lossy(raw).into_owned(),
                    };
                    Some((Val::Text(text), len))
                } else {
                    Some((Val::Blob, len))
                }
            }
            _ => Some((Val::Null, 0)),
        }
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        units.push(if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        });
    }
    String::from_utf16_lossy(&units)
}

/// Читает записи истории из конкретной базы (Chrome/Edge — `urls`, Firefox — `moz_places`).
pub fn read_history_db(path: &Path) -> Result<Vec<HistoryEntry>, String> {
    read_history_db_limited(path, usize::MAX)
}

/// Как [`read_history_db`], но читает не больше `max_rows` строк (с запасом на
/// отфильтрованные служебные URL).
pub fn read_history_db_limited(path: &Path, max_rows: usize) -> Result<Vec<HistoryEntry>, String> {
    let reader = SqliteReader::open(path)?;
    // `sqlite_master` крошечная в нормальной базе; лимит защищает от повреждённого
    // файла с тысячами «таблиц».
    const MAX_MASTER_ROWS: usize = 10_000;
    let master = reader.read_table_limited(1, MAX_MASTER_ROWS)?;

    // sqlite_master: type, name, tbl_name, rootpage, sql
    for row in &master {
        if row.len() < 5 {
            continue;
        }
        let name = row[1].as_text();
        let (url_col, title_col, time_col) = if name == "urls" {
            ("url", "title", "last_visit_time")
        } else if name == "moz_places" {
            ("url", "title", "last_visit_date")
        } else {
            continue;
        };
        let Some(root) = row[3]
            .as_i64()
            .filter(|r| (1..=i64::from(u32::MAX)).contains(r))
        else {
            return Err(format!("некорректная корневая страница таблицы {name}"));
        };
        let sql = row[4].as_text();
        let columns = parse_columns(&sql);
        let Some(idx_url) = columns.iter().position(|c| c == url_col) else {
            // Схема изменилась (или CREATE TABLE не разобран): лучше честная ошибка,
            // чем «история пустая» без диагностики.
            return Err(format!(
                "схема таблицы {name} не распознана (нет {url_col})"
            ));
        };
        let idx_title = columns.iter().position(|c| c == title_col);
        let idx_time = columns.iter().position(|c| c == time_col);

        let rows = reader.read_table_limited(root as u32, max_rows.saturating_mul(4))?;
        let mut out = Vec::new();
        for r in rows {
            let Some(url) = r.get(idx_url).map(Val::as_text) else {
                continue;
            };
            if url.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
                continue;
            }
            let title = idx_title
                .and_then(|i| r.get(i))
                .map(Val::as_text)
                .unwrap_or_default();
            let raw_time = idx_time.and_then(|i| r.get(i)).and_then(Val::as_i64);
            let mtime_ms = raw_time.map(|t| {
                if name == "urls" {
                    // Chrome/Edge: микросекунды с 1601-01-01 (WebKit epoch).
                    t / 1000 - 11_644_473_600_000
                } else {
                    // Firefox: микросекунды с Unix epoch.
                    t / 1000
                }
            });
            out.push(HistoryEntry {
                url,
                title,
                mtime_ms: mtime_ms.unwrap_or(0),
            });
        }
        return Ok(out);
    }
    Err("таблица истории не найдена".into())
}

/// Извлекает имена столбцов из `CREATE TABLE ... (...)`.
fn parse_columns(sql: &str) -> Vec<String> {
    let Some(open) = sql.find('(') else {
        return Vec::new();
    };
    let Some(close) = sql.rfind(')') else {
        return Vec::new();
    };
    let inner = &sql[open + 1..close];
    let mut columns = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for ch in inner.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => {
                push_column(&mut columns, &current);
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    push_column(&mut columns, &current);
    columns
}

fn push_column(columns: &mut Vec<String>, part: &str) {
    let name = part
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches('"')
        .trim_matches('`')
        .trim_matches('\'')
        .to_ascii_lowercase();
    if !name.is_empty() {
        columns.push(name);
    }
}

/// Читает произвольную таблицу SQLite: (имена столбцов, строки как тексты).
///
/// Используется для закладок Firefox (`moz_places` + `moz_bookmarks`).
pub fn read_table_as_strings(
    path: &Path,
    table: &str,
) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    read_table_as_strings_limited(path, table, usize::MAX)
}

/// Как [`read_table_as_strings`], но читает не больше `max_rows` строк.
pub fn read_table_as_strings_limited(
    path: &Path,
    table: &str,
    max_rows: usize,
) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let reader = SqliteReader::open(path)?;
    // `sqlite_master` крошечная в нормальной базе; лимит защищает от повреждённого
    // файла с тысячами «таблиц».
    const MAX_MASTER_ROWS: usize = 10_000;
    let master = reader.read_table_limited(1, MAX_MASTER_ROWS)?;
    for row in &master {
        if row.len() < 5 || row[1].as_text() != table {
            continue;
        }
        let Some(root) = row[3]
            .as_i64()
            .filter(|r| (1..=i64::from(u32::MAX)).contains(r))
        else {
            return Err(format!("некорректная корневая страница таблицы {table}"));
        };
        let columns = parse_columns(&row[4].as_text());
        if columns.is_empty() {
            // Схема не распознана (CREATE TABLE без колонок/новый формат) — лучше
            // честная ошибка, чем «таблица пустая».
            return Err(format!("схема таблицы {table} не распознана"));
        }
        let rows = reader.read_table_limited(root as u32, max_rows)?;
        let strings = rows
            .into_iter()
            .map(|r| r.iter().map(Val::as_text).collect())
            .collect();
        return Ok((columns, strings));
    }
    Err(format!("таблица {table} не найдена"))
}

/// Ищет `sqlite3.exe`: сначала явный `GDESKTOP_SQLITE3`, затем `PATH`, затем пакеты
/// WinGet. Нужен только для применения WAL к приватной копии базы.
pub fn find_sqlite3() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("GDESKTOP_SQLITE3") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("sqlite3.exe");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local).join("Microsoft/WinGet/Packages");
        if let Ok(read) = fs::read_dir(&base) {
            for entry in read.flatten() {
                let direct = entry.path().join("sqlite3.exe");
                if direct.exists() {
                    return Some(direct);
                }
                if let Ok(inner) = fs::read_dir(entry.path()) {
                    for sub in inner.flatten() {
                        let candidate = sub.path().join("sqlite3.exe");
                        if candidate.exists() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
    }
    None
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Копирует SQLite-базу вместе с `-wal`/`-shm` и (если есть `sqlite3`) применяет WAL,
/// чтобы наш ридер увидел незакоммиченные записи.
pub fn prepare_db_copy(src: &Path, dst: &Path) -> bool {
    if fs::copy(src, dst).is_err() {
        return false;
    }
    let wal = sidecar(src, "-wal");
    let shm = sidecar(src, "-shm");
    if wal.exists() {
        let _ = fs::copy(&wal, sidecar(dst, "-wal"));
    }
    if shm.exists() {
        let _ = fs::copy(&shm, sidecar(dst, "-shm"));
    }
    if wal.exists()
        && let Some(sqlite) = find_sqlite3()
    {
        let _ = std::process::Command::new(sqlite)
            .arg(dst)
            .arg("PRAGMA wal_checkpoint(TRUNCATE);")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    true
}

/// Удаляет временную копию базы и её `-wal`/`-shm`.
pub fn cleanup_db_copy(dst: &Path) {
    let _ = fs::remove_file(dst);
    let _ = fs::remove_file(sidecar(dst, "-wal"));
    let _ = fs::remove_file(sidecar(dst, "-shm"));
}

/// Стандартные пути к базам истории браузеров в Windows.
pub fn default_history_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        for profile in ["Default", "Profile 1", "Profile 2", "Profile 3"] {
            paths.push(
                local
                    .join("Google/Chrome/User Data")
                    .join(profile)
                    .join("History"),
            );
            paths.push(
                local
                    .join("Microsoft/Edge/User Data")
                    .join(profile)
                    .join("History"),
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
                    .join("History"),
            );
            paths.push(
                home.join(".config/microsoft-edge")
                    .join(profile)
                    .join("History"),
            );
            paths.push(home.join(".config/chromium").join(profile).join("History"));
        }
        paths.push(home.join("Library/Application Support/Google/Chrome/Default/History"));
        let profiles = home.join(".mozilla/firefox");
        if let Ok(read) = fs::read_dir(&profiles) {
            for entry in read.flatten() {
                paths.push(entry.path().join("places.sqlite"));
            }
        }
    }
    paths
}

/// Собирает историю из всех доступных браузеров (с копированием файла: база может быть
/// заблокирована браузером), дедуп по URL и сортировка по свежести.
pub fn collect_history(limit: usize) -> Vec<HistoryEntry> {
    let mut entries: Vec<HistoryEntry> = Vec::new();
    for path in default_history_paths() {
        if !path.exists() {
            continue;
        }
        // Копируем в приватный каталог индекса (не в общий temp), с учётом WAL.
        let Ok(tmp) = crate::indexer::temp_db::TempDb::new("history") else {
            continue;
        };
        let read_result = if prepare_db_copy(&path, tmp.path()) {
            read_history_db_limited(tmp.path(), limit.saturating_sub(entries.len()).max(1))
        } else {
            Err("не удалось скопировать базу".to_string())
        };
        if let Ok(found) = read_result {
            entries.extend(found);
        }
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.mtime_ms));
    // Дедуп по URL, оставляя самый свежий.
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| seen.insert(e.url.clone()));
    entries.truncate(limit);
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_columns_from_schema() {
        let sql = "CREATE TABLE urls(id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, visit_count INTEGER DEFAULT 0 NOT NULL, typed_count INTEGER DEFAULT 0 NOT NULL, last_visit_time INTEGER NOT NULL, hidden INTEGER DEFAULT 0 NOT NULL)";
        let cols = parse_columns(sql);
        assert_eq!(cols[0], "id");
        assert_eq!(cols[1], "url");
        assert_eq!(cols[2], "title");
        assert_eq!(cols[5], "last_visit_time");
    }

    #[test]
    fn parse_columns_with_types_in_parentheses() {
        let sql = "CREATE TABLE t(a DECIMAL(10,2), b TEXT)";
        assert_eq!(parse_columns(sql), vec!["a", "b"]);
    }

    #[test]
    fn varint_roundtrip() {
        let reader = SqliteReader {
            data: Vec::new(),
            page_size: 4096,
            usable: 4096,
            encoding: 1,
        };
        // 300 = 0x82 0x2C (две 7-бит группы, big-endian).
        let mut pos = 0;
        assert_eq!(reader.varint(&[0x82, 0x2C], &mut pos), Some(300));
        assert_eq!(pos, 2);
    }

    #[test]
    fn non_sqlite_is_rejected() {
        let dir = std::env::temp_dir().join("poiskovik_hist_bad");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.db");
        fs::write(&path, b"not a database at all").unwrap();
        assert!(SqliteReader::open(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_or_corrupt_dbs_do_not_panic() {
        let dir = std::env::temp_dir().join("poiskovik_hist_trunc");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trunc.db");
        let mut bytes = vec![0u8; 4096];
        bytes[..16].copy_from_slice(b"SQLite format 3\0");
        bytes[16..18].copy_from_slice(&4096u16.to_be_bytes());
        bytes[20] = 0;
        bytes[56..60].copy_from_slice(&1u32.to_be_bytes());
        // Мусор в теле страниц: невалидные типы b-tree, указатели и varint.
        for (i, b) in bytes.iter_mut().enumerate().skip(100) {
            *b = (i as u8).wrapping_mul(37).wrapping_add(11);
        }
        for len in [0, 1, 16, 50, 99, 100, 101, 512, 4096, 4097] {
            fs::write(&path, &bytes[..len.min(bytes.len())]).unwrap();
            // Паника или огромная аллокация здесь уронили бы тест.
            let _ = read_table_as_strings_limited(&path, "urls", 10);
        }
        fs::write(&path, &bytes).unwrap();
        let _ = read_table_as_strings_limited(&path, "urls", 10);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_copy_works_without_wal() {
        let dir = std::env::temp_dir().join("poiskovik_hist_copy");
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.db");
        fs::write(&src, b"payload").unwrap();
        let dst = dir.join("dst.db");
        assert!(prepare_db_copy(&src, &dst));
        assert_eq!(fs::read(&dst).unwrap(), b"payload");
        cleanup_db_copy(&dst);
        assert!(!dst.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
