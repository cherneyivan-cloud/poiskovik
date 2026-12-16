//! Веб-история браузеров: минимальный pure-Rust reader SQLite.
//!
//! Читает таблицы `urls` (Chrome/Edge) и `moz_places` (Firefox) напрямую из файлов
//! истории, без C-зависимостей (`rusqlite` требует C-компилятор, которого на целевой
//! машине нет).
//!
//! Поддержано: страницы кратные степени двойки, UTF-8/UTF-16-текст, overflow-страницы,
//! b-tree таблиц (leaf/interior), закоммиченные кадры `-wal` (читаются постранично,
//! без загрузки базы или WAL в память и без внешнего `sqlite3.exe`). Не поддержано:
//! индексы (не нужны) и незакоммиченный хвост WAL (он и не должен быть виден).

use std::fs;
use std::io::{Read, Seek, SeekFrom};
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
///
/// Файл не загружается целиком: страницы читаются с диска по мере обхода
/// b-tree (и только те, что нужны таблице), поэтому память не растёт с размером
/// базы. Для каждой страницы выполняется один seek+read_exact.
/// Индекс закоммиченных страниц WAL: страница → смещение её образа в `-wal`.
///
/// WAL читается без загрузки в память и без внешнего `sqlite3.exe`: берутся
/// только кадры с солью текущей генерации, а изменения применяются лишь после
/// кадра с ненулевым `db_size` (признак commit).
struct WalIndex {
    file: fs::File,
    pages: std::collections::HashMap<u32, u64>,
    db_pages: u32,
}

struct SqliteReader {
    file: fs::File,
    len: u64,
    page_size: usize,
    usable: usize,
    encoding: u16,
    wal: Option<WalIndex>,
}

impl SqliteReader {
    fn open(path: &Path) -> Result<Self, String> {
        // Не открываем гигантские базы как внешний (недоверенный) файл.
        const MAX_DB_BYTES: u64 = 4 * 1024 * 1024 * 1024;
        let mut file = fs::File::open(path).map_err(|e| format!("{path:?}: {e}"))?;
        let len = file.metadata().map_err(|e| format!("{path:?}: {e}"))?.len();
        if len > MAX_DB_BYTES {
            return Err(format!(
                "база слишком большая: {len} байт (лимит {MAX_DB_BYTES})"
            ));
        }
        let mut header = [0u8; 100];
        file.read_exact(&mut header)
            .map_err(|_| "слишком короткий заголовок SQLite".to_string())?;
        if &header[..16] != b"SQLite format 3\0" {
            return Err("не SQLite-файл".into());
        }
        let mut page_size = u16::from_be_bytes([header[16], header[17]]) as usize;
        if page_size == 1 {
            page_size = 65536;
        }
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(format!("некорректный размер страницы: {page_size}"));
        }
        let reserved = header[20] as usize;
        let usable = page_size
            .checked_sub(reserved)
            .filter(|u| *u >= 4)
            .ok_or_else(|| "некорректный зарезервированный размер страницы".to_string())?;
        let encoding = u32::from_be_bytes([header[56], header[57], header[58], header[59]]);
        let encoding = match encoding {
            2 => 2,
            3 => 3,
            _ => 1,
        };
        let wal = open_wal_index(path, page_size);
        let len = wal
            .as_ref()
            .map(|w| len.max(u64::from(w.db_pages) * page_size as u64))
            .unwrap_or(len);
        Ok(Self {
            file,
            len,
            page_size,
            usable,
            encoding,
            wal,
        })
    }

    /// Читает одну страницу файла (номер с 1) в отдельный буфер.
    ///
    /// Если страница есть в закоммиченной части WAL — берём её оттуда,
    /// иначе читаем основной файл базы.
    fn page(&mut self, page_no: u32) -> Option<Vec<u8>> {
        if page_no == 0 {
            return None;
        }
        let start = (u64::from(page_no) - 1).checked_mul(self.page_size as u64)?;
        let end = start.checked_add(self.page_size as u64)?;
        if end > self.len {
            return None;
        }
        let mut buf = vec![0u8; self.page_size];
        let wal_offset = self
            .wal
            .as_ref()
            .and_then(|w| w.pages.get(&page_no).copied());
        if let Some(offset) = wal_offset {
            let wal = self.wal.as_mut()?;
            wal.file.seek(SeekFrom::Start(offset)).ok()?;
            wal.file.read_exact(&mut buf).ok()?;
            return Some(buf);
        }
        self.file.seek(SeekFrom::Start(start)).ok()?;
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    /// Читает не больше `max_rows` строк (ранний выход из обхода b-tree).
    fn read_table_limited(&mut self, root: u32, max_rows: usize) -> Result<Vec<Vec<Val>>, String> {
        let mut rows = Vec::new();
        self.walk_table(root, &mut rows, 0, max_rows)?;
        Ok(rows)
    }

    fn walk_table(
        &mut self,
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
                    if let Some(payload) = self.table_leaf_payload(&page, off)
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
    fn table_leaf_payload(&mut self, page: &[u8], cell_off: usize) -> Option<Vec<u8>> {
        let mut pos = cell_off;
        // Ограничение на размер записи: payload_len — varint из недоверенного файла.
        const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
        let payload_len = read_varint(page, &mut pos)? as usize;
        if payload_len > MAX_PAYLOAD_BYTES {
            return None;
        }
        let _rowid = read_varint(page, &mut pos)?;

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
        let header_len = read_varint(payload, &mut pos)? as usize;
        let mut serials = Vec::new();
        while pos < header_len {
            serials.push(read_varint(payload, &mut pos)?);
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

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Разбирает заголовок и кадры `<db>-wal` без загрузки файла в память.
///
/// Формат WAL: 32-байтный заголовок (magic, размер страницы, salt-1/2), далее
/// кадры `[24 байта заголовка][page_size байт страницы]`. Кадр с `db_size != 0`
/// фиксирует транзакцию; незакоммиченный хвост игнорируется. Контрольные суммы
/// не пересчитываются: файл всё равно недоверенный, а чтение страниц валидирует
/// границы и типы b-tree.
fn open_wal_index(db_path: &Path, page_size: usize) -> Option<WalIndex> {
    let wal_path = sidecar(db_path, "-wal");
    let mut file = fs::File::open(&wal_path).ok()?;
    let wal_len = file.metadata().ok()?.len();
    if wal_len < 32 {
        return None;
    }
    let mut header = [0u8; 32];
    file.read_exact(&mut header).ok()?;
    let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if magic != 0x377f_0682 && magic != 0x377f_0683 {
        return None;
    }
    let wal_page_size = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if wal_page_size != 0 && wal_page_size != page_size {
        return None;
    }
    let salt1 = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let salt2 = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    let frame_size = 24u64.checked_add(page_size as u64)?;
    const MAX_WAL_FRAMES: u64 = 1_000_000;
    let mut offset = 32u64;
    let mut pending: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    let mut committed: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    let mut db_pages = 0u32;
    let mut frames = 0u64;
    while offset.checked_add(frame_size)? <= wal_len && frames < MAX_WAL_FRAMES {
        let mut fh = [0u8; 24];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut fh).ok()?;
        let page_no = u32::from_be_bytes([fh[0], fh[1], fh[2], fh[3]]);
        let db_size = u32::from_be_bytes([fh[4], fh[5], fh[6], fh[7]]);
        let fs1 = u32::from_be_bytes([fh[8], fh[9], fh[10], fh[11]]);
        let fs2 = u32::from_be_bytes([fh[12], fh[13], fh[14], fh[15]]);
        if fs1 != salt1 || fs2 != salt2 {
            break;
        }
        if page_no > 0 {
            pending.insert(page_no, offset + 24);
        }
        if db_size != 0 {
            committed = pending.clone();
            pending.clear();
            db_pages = db_size;
        }
        offset += frame_size;
        frames += 1;
    }
    Some(WalIndex {
        file,
        pages: committed,
        db_pages,
    })
}

/// Big-endian varint SQLite (1..9 байт).
fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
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
    let mut reader = SqliteReader::open(path)?;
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
    let mut reader = SqliteReader::open(path)?;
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

/// Копирует SQLite-базу вместе с `-wal`/`-shm`: ридер сам накладывает
/// закоммиченные кадры WAL поверх основного файла, внешний `sqlite3.exe` не нужен.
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
        // 300 = 0x82 0x2C (две 7-бит группы, big-endian).
        let mut pos = 0;
        assert_eq!(read_varint(&[0x82, 0x2C], &mut pos), Some(300));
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
    fn wal_committed_frames_override_pages_without_external_sqlite3() {
        let dir = std::env::temp_dir().join(format!("poiskovik_hist_wal_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("History");
        // Минимальный заголовок SQLite + одна страница 4096 байт.
        let mut base = vec![0u8; 4096];
        base[..16].copy_from_slice(b"SQLite format 3\0");
        base[16..18].copy_from_slice(&4096u16.to_be_bytes());
        base[20] = 0;
        base[56..60].copy_from_slice(&1u32.to_be_bytes());
        fs::write(&db, &base).unwrap();

        // WAL: заголовок + закоммиченный кадр (page 1, db_size=1) + незакоммиченный.
        let mut wal = Vec::new();
        wal.extend_from_slice(&0x377f_0682u32.to_be_bytes());
        wal.extend_from_slice(&3007000u32.to_be_bytes());
        wal.extend_from_slice(&4096u32.to_be_bytes());
        wal.extend_from_slice(&0u32.to_be_bytes());
        wal.extend_from_slice(&7u32.to_be_bytes()); // salt-1
        wal.extend_from_slice(&9u32.to_be_bytes()); // salt-2
        wal.extend_from_slice(&0u32.to_be_bytes());
        wal.extend_from_slice(&0u32.to_be_bytes());
        let push_frame = |wal: &mut Vec<u8>, page_no: u32, db_size: u32, salt1: u32, byte: u8| {
            wal.extend_from_slice(&page_no.to_be_bytes());
            wal.extend_from_slice(&db_size.to_be_bytes());
            wal.extend_from_slice(&salt1.to_be_bytes());
            wal.extend_from_slice(&9u32.to_be_bytes());
            wal.extend_from_slice(&0u32.to_be_bytes());
            wal.extend_from_slice(&0u32.to_be_bytes());
            wal.extend(std::iter::repeat_n(byte, 4096));
        };
        push_frame(&mut wal, 1, 1, 7, 0xAB);
        // Не commit: должен остаться в pending и не попасть в читаемые страницы.
        push_frame(&mut wal, 1, 0, 7, 0xCD);
        fs::write(sidecar(&db, "-wal"), &wal).unwrap();

        let mut reader = SqliteReader::open(&db).unwrap();
        let page = reader.page(1).expect("страница из WAL");
        assert_eq!(page[0], 0xAB, "используется последний закоммиченный кадр");
        assert!(reader.page(2).is_none(), "страница за пределами db_size");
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
