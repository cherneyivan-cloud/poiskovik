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

fn read_text(path: &Path, size: u64) -> Extracted {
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

/// DOCX — это zip с `word/document.xml` (текст) и `docProps/core.xml` (метаданные).
///
/// Дополнительно индексируются сноски/концевые сноски и комментарии — в них тоже
/// бывает важный текст.
fn read_docx(path: &Path, size: u64) -> Extracted {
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
const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
/// Суммарный бюджет распаковки на один документ (защита от «много записей по 32 МБ»).
const MAX_ZIP_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Бюджет распаковки zip-контейнера: уменьшается на размер каждой прочитанной записи.
struct ZipBudget {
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

fn read_zip_entry<R: Read + std::io::Seek>(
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
fn zip_names<R: Read + std::io::Seek>(zip: &zip::ZipArchive<R>) -> Vec<String> {
    zip.file_names().map(|s| s.to_string()).collect()
}

/// Открывает zip-контейнер Office (docx/xlsx/pptx) из файла.
fn open_zip(path: &Path, size: u64) -> Option<zip::ZipArchive<std::io::Cursor<Vec<u8>>>> {
    if size > max_content_bytes() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()
}

/// XLSX: текстовые ячейки — из `sharedStrings.xml`, числовые значения — из листов.
fn read_xlsx(path: &Path, size: u64) -> Extracted {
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
fn read_pptx(path: &Path, size: u64) -> Extracted {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerKind {
    Dwg,
    Pdf,
}

impl WorkerKind {
    fn tag(self) -> u8 {
        match self {
            WorkerKind::Dwg => 1,
            WorkerKind::Pdf => 2,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(WorkerKind::Dwg),
            2 => Some(WorkerKind::Pdf),
            _ => None,
        }
    }

    fn log_name(self) -> &'static str {
        match self {
            WorkerKind::Dwg => "dwg",
            WorkerKind::Pdf => "pdf",
        }
    }

    fn timeout_env(self) -> &'static str {
        match self {
            WorkerKind::Dwg => "GDESKTOP_DWG_TIMEOUT_SECS",
            WorkerKind::Pdf => "GDESKTOP_PDF_TIMEOUT_SECS",
        }
    }

    fn parse_inline(self, path: &Path, size: u64) -> Extracted {
        match self {
            WorkerKind::Dwg => read_dwg_inline(path, size),
            WorkerKind::Pdf => read_pdf_inline(path, size),
        }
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

/// Запускает разбор тяжёлого файла (DWG/PDF) в постоянном воркере
/// (`--extract-worker`) с таймаутом на файл.
///
/// `None` — не удалось запустить процесс (тогда разбираем на месте),
/// `Some(пусто)` — файл пропущен (таймаут/сбой), повторно не пробуем.
fn read_isolated(kind: WorkerKind, path: &Path) -> Option<Extracted> {
    use std::time::Duration;

    let timeout = std::env::var(kind.timeout_env())
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(120));
    let mut pooled = PooledParser::acquire()?;
    let worker = pooled.worker.as_mut()?;
    match worker.extract(kind, path, timeout) {
        Ok(extracted) => Some(extracted),
        Err(err) => {
            // Зависший/упавший воркер убиваем (Drop), следующий запрос поднимет новый.
            pooled.healthy = false;
            if err == "timeout" {
                log_parser_skip(
                    kind,
                    &format!(
                        "{}: таймаут {} с, пропущен {}",
                        kind.log_name(),
                        timeout.as_secs(),
                        path.display()
                    ),
                );
            } else {
                log_parser_skip(
                    kind,
                    &format!(
                        "{}: сбой разбора ({err}), пропущен {}",
                        kind.log_name(),
                        path.display()
                    ),
                );
            }
            Some(empty())
        }
    }
}

/// Постоянный воркер разбора DWG в старом протоколе (`--extract-dwg-worker`):
/// читает `[u64 длина][путь UTF-8]`, пишет `[u64 длина][текст]` (используется
/// `examples/dwg_worker_bench.rs`).
pub fn dwg_worker_loop() {
    // SAFETY: воркер однопоточный на этом этапе, разбираем в этом же процессе.
    unsafe {
        std::env::set_var("GDESKTOP_DWG_INPROCESS", "1");
        std::env::set_var("GDESKTOP_PDF_INPROCESS", "1");
    }
    worker_loop(true, WorkerKind::Dwg);
}

/// Постоянный воркер тяжёлых парсеров (`--extract-worker`): читает
/// `[u8 kind][u64 длина][путь UTF-8]`, пишет
/// `[u64 длина текста][текст][u64 длина заголовка][заголовок]`.
/// Тип kind: 1 — DWG, 2 — PDF. Живёт до закрытия stdin.
pub fn parser_worker_loop() {
    // SAFETY: воркер однопоточный на этом этапе, разбираем в этом же процессе.
    unsafe {
        std::env::set_var("GDESKTOP_DWG_INPROCESS", "1");
        std::env::set_var("GDESKTOP_PDF_INPROCESS", "1");
    }
    worker_loop(false, WorkerKind::Dwg);
}

fn worker_loop(legacy: bool, default_kind: WorkerKind) {
    use std::io::{BufReader, Read, Write};

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let read_path = |reader: &mut BufReader<std::io::StdinLock<'_>>| -> Option<String> {
        let mut len_bytes = [0u8; 8];
        if reader.read_exact(&mut len_bytes).is_err() {
            return None;
        }
        let len = u64::from_le_bytes(len_bytes) as usize;
        if len == 0 || len > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u8; len];
        if reader.read_exact(&mut buf).is_err() {
            return None;
        }
        Some(String::from_utf8_lossy(&buf).into_owned())
    };

    loop {
        let kind = if legacy {
            default_kind
        } else {
            let mut tag = [0u8; 1];
            if reader.read_exact(&mut tag).is_err() {
                break;
            }
            match WorkerKind::from_tag(tag[0]) {
                Some(kind) => kind,
                None => break,
            }
        };
        let Some(path_s) = read_path(&mut reader) else {
            break;
        };
        let path = Path::new(&path_s);
        // Детерминированный тест таймаута воркера (только debug-сборка тестов).
        #[cfg(debug_assertions)]
        if let Some(ms) = std::env::var("GDESKTOP_PARSER_TEST_STALL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            && ms > 0
        {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let extracted =
            std::panic::catch_unwind(|| kind.parse_inline(path, size)).unwrap_or_default();
        let bytes = extracted.content.as_bytes();
        if out.write_all(&(bytes.len() as u64).to_le_bytes()).is_err() {
            break;
        }
        if out.write_all(bytes).is_err() {
            break;
        }
        if !legacy {
            let title = extracted.title.as_deref().unwrap_or("");
            let title_bytes = title.as_bytes();
            if out
                .write_all(&(title_bytes.len() as u64).to_le_bytes())
                .is_err()
            {
                break;
            }
            if out.write_all(title_bytes).is_err() {
                break;
            }
        }
        if out.flush().is_err() {
            break;
        }
    }
}

/// Один постоянный воркер разбора тяжёлых файлов.
struct ParserWorker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    rx: std::sync::mpsc::Receiver<Result<(String, Option<String>), String>>,
}

/// Исполняемый файл для воркера тяжёлых парсеров. По умолчанию — только
/// `poiskovik`/`poiskovik` (тестовые и примерные бинарники не реализуют
/// `--extract-worker`, для них разбор идёт на месте); можно явно задать
/// `GDESKTOP_WORKER_EXE`.
fn worker_exe() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("GDESKTOP_WORKER_EXE") {
        let path = std::path::PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_string_lossy().to_ascii_lowercase();
    matches!(stem.as_str(), "poiskovik" | "poiskovik-cli").then_some(exe)
}

impl ParserWorker {
    fn spawn() -> Option<Self> {
        use std::io::Read as _;
        use std::process::{Command, Stdio};

        let exe = worker_exe()?;
        let mut child = Command::new(exe)
            .arg("--extract-worker")
            .env("GDESKTOP_DWG_INPROCESS", "1")
            .env("GDESKTOP_PDF_INPROCESS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let mut stdout = std::io::BufReader::new(child.stdout.take()?);
        let (tx, rx) = std::sync::mpsc::channel();
        // Читаем ответы в отдельном потоке: большой текст чертежа/PDF не блокирует
        // пайп, а родитель может ждать ответ с таймаутом.
        std::thread::spawn(move || {
            loop {
                let mut len_bytes = [0u8; 8];
                if stdout.read_exact(&mut len_bytes).is_err() {
                    let _ = tx.send(Err("канал закрыт".to_string()));
                    break;
                }
                let len = u64::from_le_bytes(len_bytes) as usize;
                if len > 512 * 1024 * 1024 {
                    let _ = tx.send(Err("слишком большой ответ".to_string()));
                    break;
                }
                let mut buf = vec![0u8; len];
                if stdout.read_exact(&mut buf).is_err() {
                    let _ = tx.send(Err("обрыв ответа".to_string()));
                    break;
                }
                let mut title_len_bytes = [0u8; 8];
                if stdout.read_exact(&mut title_len_bytes).is_err() {
                    let _ = tx.send(Err("обрыв ответа".to_string()));
                    break;
                }
                let title_len = u64::from_le_bytes(title_len_bytes) as usize;
                if title_len > 16 * 1024 * 1024 {
                    let _ = tx.send(Err("слишком большой заголовок".to_string()));
                    break;
                }
                let mut title_buf = vec![0u8; title_len];
                if stdout.read_exact(&mut title_buf).is_err() {
                    let _ = tx.send(Err("обрыв ответа".to_string()));
                    break;
                }
                let title = if title_buf.is_empty() {
                    None
                } else {
                    Some(String::from_utf8_lossy(&title_buf).into_owned())
                };
                if tx
                    .send(Ok((String::from_utf8_lossy(&buf).into_owned(), title)))
                    .is_err()
                {
                    break;
                }
            }
        });
        Some(Self { child, stdin, rx })
    }

    fn extract(
        &mut self,
        kind: WorkerKind,
        path: &Path,
        timeout: std::time::Duration,
    ) -> Result<Extracted, String> {
        use std::io::Write as _;
        let path_s = path.to_string_lossy();
        let bytes = path_s.as_bytes();
        self.stdin
            .write_all(&[kind.tag()])
            .and_then(|_| self.stdin.write_all(&(bytes.len() as u64).to_le_bytes()))
            .and_then(|_| self.stdin.write_all(bytes))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| e.to_string())?;
        match self.rx.recv_timeout(timeout) {
            Ok(Ok((content, title))) => Ok(Extracted { content, title }),
            Ok(Err(e)) => Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err("timeout".to_string()),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("канал закрыт".to_string()),
        }
    }
}

impl Drop for ParserWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Пул воркеров тяжёлых парсеров: не больше N одновременно, лишние ждут свободный.
struct ParserPool {
    /// Свободные воркеры и время их последнего использования.
    idle: Vec<(ParserWorker, std::time::Instant)>,
    total: usize,
    limit: usize,
}

/// Простаивающий воркер (`poiskovik.exe --extract-worker`) завершается через
/// этот интервал, чтобы после индексации не оставались лишние копии процесса.
const PARSER_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const PARSER_REAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

static PARSER_POOL: std::sync::OnceLock<(std::sync::Mutex<ParserPool>, std::sync::Condvar)> =
    std::sync::OnceLock::new();
static PARSER_REAPER: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Делит свободных воркеров на оставшихся и простаивающих дольше `ttl`.
fn split_idle_workers(
    idle: Vec<(ParserWorker, std::time::Instant)>,
    now: std::time::Instant,
    ttl: std::time::Duration,
) -> (Vec<(ParserWorker, std::time::Instant)>, Vec<ParserWorker>) {
    let mut keep = Vec::with_capacity(idle.len());
    let mut expired = Vec::new();
    for (worker, since) in idle {
        if now.duration_since(since) >= ttl {
            expired.push(worker);
        } else {
            keep.push((worker, since));
        }
    }
    (keep, expired)
}

fn parser_pool() -> &'static (std::sync::Mutex<ParserPool>, std::sync::Condvar) {
    let pool = PARSER_POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let limit = cores.div_ceil(2).clamp(2, 6);
        (
            std::sync::Mutex::new(ParserPool {
                idle: Vec::new(),
                total: 0,
                limit,
            }),
            std::sync::Condvar::new(),
        )
    });
    PARSER_REAPER.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(PARSER_REAP_INTERVAL);
                let Some((lock, _)) = PARSER_POOL.get() else {
                    break;
                };
                // Завершаем простаивающие воркеры вне блокировки пула: их Drop
                // делает kill + wait дочернего процесса.
                let expired: Vec<ParserWorker> = {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let now = std::time::Instant::now();
                    let (keep, expired) =
                        split_idle_workers(std::mem::take(&mut guard.idle), now, PARSER_IDLE_TTL);
                    guard.idle = keep;
                    guard.total = guard.total.saturating_sub(expired.len());
                    expired
                };
                drop(expired);
            }
        });
    });
    pool
}

/// Занятый воркер из пула; здоровый возвращается в пул, сбойный — убивается.
struct PooledParser {
    worker: Option<ParserWorker>,
    healthy: bool,
}

impl PooledParser {
    fn acquire() -> Option<Self> {
        let (lock, cv) = parser_pool();
        let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((worker, _)) = pool.idle.pop() {
                return Some(Self {
                    worker: Some(worker),
                    healthy: true,
                });
            }
            if pool.total < pool.limit {
                pool.total += 1;
                drop(pool);
                match ParserWorker::spawn() {
                    Some(worker) => {
                        return Some(Self {
                            worker: Some(worker),
                            healthy: true,
                        });
                    }
                    None => {
                        let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
                        pool.total -= 1;
                        cv.notify_one();
                        return None;
                    }
                }
            }
            pool = cv.wait(pool).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for PooledParser {
    fn drop(&mut self) {
        let (lock, cv) = parser_pool();
        let worker = self.worker.take();
        let keep = if self.healthy { worker } else { None };
        let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
        match keep {
            Some(worker) => {
                pool.idle.push((worker, std::time::Instant::now()));
                cv.notify_one();
            }
            None => {
                pool.total -= 1;
                cv.notify_one();
            }
        }
    }
}

/// Пишет пропущенный тяжёлый файл в `<kind>_skipped.log`: в GUI `stderr` никуда не виден.
fn log_parser_skip(kind: WorkerKind, message: &str) {
    use std::io::Write as _;
    eprintln!("{message}");
    let dir = crate::storage::index_dir();
    let _ = std::fs::create_dir_all(&dir);
    let file_name = format!("{}_skipped.log", kind.log_name());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file_name))
    {
        let _ = writeln!(file, "{message}");
        let _ = file.flush();
    }
}

/// DXF: те же текстовые сущности, что и в DWG.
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

/// Письмо `.eml`: заголовки + тело как текст; заголовок — Subject. Метаданные — из
/// того же разбора (второй проход по файлу не нужен).
fn read_eml(path: &Path, size: u64) -> (Extracted, Option<EmailMeta>) {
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

    const MAX_MBOX_BYTES: u64 = 256 * 1024 * 1024;
    const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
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
fn read_mbox(path: &Path, size: u64) -> Extracted {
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

fn subject_title(meta: &crate::core::EmailMeta) -> Option<String> {
    if meta.subject.trim().is_empty() {
        None
    } else {
        Some(meta.subject.clone())
    }
}

/// Общий текст письма для индекса: заголовки + тело.
fn mail_content(meta: &crate::core::EmailMeta, body: &str) -> String {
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
fn parse_mail(text: &str) -> (crate::core::EmailMeta, String) {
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
fn split_mail_headers(text: &str) -> (Vec<(String, String)>, String) {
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
fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

/// Параметр заголовка (`charset`, `boundary`) с поддержкой кавычек.
fn header_param(value: &str, name: &str) -> Option<String> {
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
fn decode_mime_body(content_type: &str, body: &str, encoding: &str) -> String {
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
fn decode_transfer(data: &str, encoding: &str, content_type: &str) -> String {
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
fn decode_quoted_printable(data: &str) -> Vec<u8> {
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

fn append_header(meta: &mut crate::core::EmailMeta, key: &str, value: &str) {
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
fn decode_mime_words(value: &str) -> String {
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
fn codepage_for_charset(charset: &str) -> u16 {
    match charset.trim().to_ascii_lowercase().as_str() {
        "windows-1251" | "cp1251" | "ansi-1251" => 1251,
        "ibm866" | "cp866" | "866" => 866,
        "windows-1250" | "cp1250" => 1250,
        "iso-8859-1" | "latin1" | "windows-1252" | "cp1252" => 1252,
        _ => 65001,
    }
}

/// Q-кодирование из RFC 2047: `_` — пробел, `=HH` — байт, остальное — как есть.
fn decode_q_encoding(text: &str) -> Vec<u8> {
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
/// OpenDocument (`.odt`/`.ods`/`.odp`): текст из `content.xml` (общий XML для всех трёх).
fn read_odf(path: &Path, size: u64) -> Extracted {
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
fn read_fb2(path: &Path, size: u64) -> Extracted {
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
fn read_epub(path: &Path, size: u64) -> Extracted {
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
fn read_zip_text_entries_with_budget(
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
fn read_ics(path: &Path, size: u64) -> Extracted {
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
fn read_vcf(path: &Path, size: u64) -> Extracted {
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
fn unfold_ical(text: &str) -> String {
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
fn unescape_ical(value: &str) -> String {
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
fn read_legacy_doc(path: &Path, size: u64) -> Extracted {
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
fn read_legacy_xls(path: &Path, size: u64) -> Extracted {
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
fn read_legacy_ppt(path: &Path, size: u64) -> Extracted {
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
fn read_legacy_msg(path: &Path, size: u64) -> (Extracted, Option<EmailMeta>) {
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
fn read_image_metadata(path: &Path, size: u64) -> Extracted {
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
fn read_audio_metadata(path: &Path, size: u64) -> Extracted {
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
fn extract_all_tags_text(xml: &str, tag: &str) -> String {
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
fn docx_xml_to_text(xml: &str) -> String {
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
fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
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

fn read_rtf(path: &Path, size: u64) -> Extracted {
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
fn rtf_to_text(rtf: &str) -> String {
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
fn decode_codepage(bytes: &[u8], codepage: u16) -> String {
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
fn decode_single_byte(bytes: &[u8], high: &[char; 128]) -> String {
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
const CP1252_HIGH: [char; 128] = [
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
const CP1251_HIGH: [char; 128] = [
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
const CP866_HIGH: [char; 128] = [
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
const CP1250_HIGH: [char; 128] = [
    '€', '\u{81}', '‚', '\u{83}', '„', '…', '†', '‡', '\u{88}', '‰', 'Š', '‹', 'Ś', 'Ť', 'Ž', 'Ź',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '\u{98}', '™', 'š', '›', 'ś', 'ť', 'ž', 'ź',
    '\u{a0}', 'ˇ', '˘', 'Ł', '¤', 'Ą', '¦', '§', '¨', '©', 'Ş', '«', '¬', '\u{ad}', '®', 'Ż', '°',
    '±', '˛', 'ł', '´', 'µ', '¶', '·', '¸', 'ą', 'ş', '»', 'Ľ', '˝', 'ľ', 'ż', 'Ŕ', 'Á', 'Â', 'Ă',
    'Ä', 'Ĺ', 'Ć', 'Ç', 'Č', 'É', 'Ę', 'Ë', 'Ě', 'Í', 'Î', 'Ď', 'Đ', 'Ń', 'Ň', 'Ó', 'Ô', 'Ő', 'Ö',
    '×', 'Ř', 'Ů', 'Ú', 'Ű', 'Ü', 'Ý', 'Ţ', 'ß', 'ŕ', 'á', 'â', 'ă', 'ä', 'ĺ', 'ć', 'ç', 'č', 'é',
    'ę', 'ë', 'ě', 'í', 'î', 'ď', 'đ', 'ń', 'ň', 'ó', 'ô', 'ő', 'ö', '÷', 'ř', 'ů', 'ú', 'ű', 'ü',
    'ý', 'ţ', '˙',
];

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
mod tests {
    use super::*;

    #[test]
    fn text_file_is_read_verbatim() {
        let dir = std::env::temp_dir().join("poiskovik_parsers_test");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.txt");
        fs::write(&p, "привет мир").unwrap();
        let e = extract(&p, Kind::Text);
        assert_eq!(e.content, "привет мир");
        assert_eq!(e.title, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_title_and_text() {
        let html = "<html><head><title>  Заголовок </title></head>\
                    <body><p>Hello &amp; welcome</p><script>var x=1;</script></body></html>";
        assert_eq!(extract_title(html).as_deref(), Some("Заголовок"));
        let text = html_to_text(html);
        assert!(text.contains("Hello & welcome"));
        assert!(!text.contains("var x"));
        assert!(!text.contains("<title>"));
    }

    #[test]
    fn entity_decoding() {
        assert_eq!(
            decode_entities("a &lt; b &amp; c &nbsp; d"),
            "a < b & c   d"
        );
    }

    #[test]
    fn binary_files_are_not_read() {
        let bytes = [0u8, 1, 2, 3, 0, 5];
        assert!(is_binary(&bytes));
        assert!(!is_binary(b"plain text"));
    }

    #[test]
    fn rtf_extraction() {
        let text = rtf_to_text("{\\rtf1\\ansi Hello \\b bold\\b0\\par Next\\line Line}");
        assert!(text.contains("Hello"), "текст: {text}");
        assert!(text.contains("bold"), "текст: {text}");
        assert!(text.contains('\n'), "должны быть переводы строк: {text}");
    }

    #[test]
    fn docx_extraction() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("poiskovik_docx_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.docx");
        {
            let file = fs::File::create(&path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(b"<w:document><w:body><w:p><w:r><w:t>Hello DOCX</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p></w:body></w:document>")
                .unwrap();
            zw.finish().unwrap();
        }
        let e = extract(&path, Kind::Docx);
        assert!(e.content.contains("Hello DOCX"), "текст: {}", e.content);
        assert!(
            e.content.contains("Second paragraph"),
            "текст: {}",
            e.content
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn odf_extraction_reads_content_xml() {
        let dir = std::env::temp_dir().join("poiskovik_odf_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.odt");
        write_zip(
            &path,
            &[(
                "content.xml",
                "<?xml version=\"1.0\"?><office:document-content><text:h>Квартальный отчёт</text:h><text:p>Бюджет &amp; план</text:p></office:document-content>",
            )],
        );
        let e = extract(&path, Kind::Odf);
        assert!(
            e.content.contains("Квартальный отчёт"),
            "текст: {}",
            e.content
        );
        assert!(e.content.contains("Бюджет & план"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fb2_extraction_skips_binary_blocks() {
        let dir = std::env::temp_dir().join("poiskovik_fb2_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.fb2");
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><FictionBook><description><title-info><book-title>Тестовая книга</book-title></title-info></description><body><section><p>Глава первая: приключения.</p></section></body><binary id=\"img\" content-type=\"image/png\">QUJDREVGRw==</binary></FictionBook>";
        fs::write(&path, xml).unwrap();
        let e = extract(&path, Kind::Fb2);
        assert_eq!(e.title.as_deref(), Some("Тестовая книга"));
        assert!(e.content.contains("приключения"), "текст: {}", e.content);
        assert!(!e.content.contains("QUJDREVGRw"), "base64 попал в текст");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn epub_extraction_reads_xhtml() {
        let dir = std::env::temp_dir().join("poiskovik_epub_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.epub");
        write_zip(
            &path,
            &[
                (
                    "OEBPS/ch1.xhtml",
                    "<html><head><title>Глава 1</title></head><body><p>Текст главы</p></body></html>",
                ),
                ("mimetype", "application/epub+zip"),
            ],
        );
        let e = extract(&path, Kind::Epub);
        assert_eq!(e.title.as_deref(), Some("Глава 1"));
        assert!(e.content.contains("Текст главы"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_text_entries_respect_total_budget() {
        let dir = std::env::temp_dir().join("poiskovik_zip_budget_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("budget.zip");
        write_zip(
            &path,
            &[
                ("a.txt", "01234567890123456789"),
                ("b.txt", "abcdefghijabcdefghij"),
            ],
        );
        let size = fs::metadata(&path).unwrap().len();
        let entries = read_zip_text_entries_with_budget(&path, size, 25).expect("zip");
        assert_eq!(
            entries.len(),
            1,
            "бюджет 25 байт должен пропустить только первую запись"
        );
        assert_eq!(entries[0].name, "a.txt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_text_entries_are_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_zip_text_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.zip");
        write_zip(
            &path,
            &[
                ("docs/notes.txt", "hello from zip"),
                (
                    "page.html",
                    "<html><head><title>Zip Page</title></head><body><p>inside page</p></body></html>",
                ),
                ("image.png", "not-really-png"),
                ("docs/", ""),
            ],
        );
        let size = fs::metadata(&path).unwrap().len();
        let entries = read_zip_text_entries(&path, size).expect("zip должен открыться");
        assert_eq!(entries.len(), 2, "записи: {entries:?}");
        assert_eq!(entries[0].name, "docs/notes.txt");
        assert_eq!(entries[0].text, "hello from zip");
        assert_eq!(entries[1].title.as_deref(), Some("Zip Page"));
        assert!(entries[1].text.contains("inside page"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_without_text_is_empty() {
        let dir = std::env::temp_dir().join("poiskovik_zip_empty_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.zip");
        write_zip(&path, &[("img.jpg", "bytes")]);
        let size = fs::metadata(&path).unwrap().len();
        let entries = read_zip_text_entries(&path, size).expect("zip должен открыться");
        assert!(entries.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ics_events_are_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_ics_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cal.ics");
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Совещание по бюджету\r\nLOCATION:Переговорная 5\r\nDESCRIPTION:Обсудим квартальный отчёт\\nи план\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Отпуск\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        fs::write(&path, ics).unwrap();
        let e = extract(&path, Kind::Ics);
        assert_eq!(e.title.as_deref(), Some("Совещание по бюджету"));
        assert!(e.content.contains("Переговорная 5"), "текст: {}", e.content);
        assert!(
            e.content.contains("квартальный отчёт"),
            "текст: {}",
            e.content
        );
        assert!(e.content.contains("Отпуск"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vcf_cards_are_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_vcf_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("contacts.vcf");
        let vcf = "BEGIN:VCARD\nVERSION:3.0\nFN:Иван Петров\nORG:ООО Ромашка\nEMAIL:ivan@example.com\nTEL:+7 999 123-45-67\nEND:VCARD\nBEGIN:VCARD\nFN:Анна Смирнова\nORG:ООО Лютик\nEND:VCARD\n";
        fs::write(&path, vcf).unwrap();
        let e = extract(&path, Kind::Vcf);
        assert_eq!(e.title.as_deref(), Some("Иван Петров"));
        assert!(e.content.contains("Ромашка"), "текст: {}", e.content);
        assert!(e.content.contains("Анна Смирнова"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn docx_missing_entry_is_empty() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("poiskovik_docx_empty");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.docx");
        {
            let file = fs::File::create(&path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("other.txt", opts).unwrap();
            zw.write_all(b"nothing").unwrap();
            zw.finish().unwrap();
        }
        assert_eq!(extract(&path, Kind::Docx).content, "");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Пишет zip с перечисленными (имя, содержимое) записями.
    fn write_zip(path: &Path, entries: &[(&str, &str)]) {
        use std::io::Write;
        let file = fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in entries {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(body.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn xlsx_extraction() {
        let dir = std::env::temp_dir().join("poiskovik_xlsx_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.xlsx");
        write_zip(
            &path,
            &[
                (
                    "xl/sharedStrings.xml",
                    "<sst><si><t>zebraxlsx</t></si></sst>",
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    "<worksheet><sheetData><row><c><v>42</v></c></row></sheetData></worksheet>",
                ),
            ],
        );
        let e = extract(&path, Kind::Xlsx);
        assert!(e.content.contains("zebraxlsx"), "текст: {}", e.content);
        assert!(e.content.contains("42"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pptx_notes_are_indexed() {
        let dir = std::env::temp_dir().join("poiskovik_pptx_notes_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("n.pptx");
        write_zip(
            &path,
            &[
                (
                    "ppt/slides/slide1.xml",
                    "<p:sld><a:t>Слайд про бюджет</a:t></p:sld>",
                ),
                (
                    "ppt/notesSlides/notesSlide1.xml",
                    "<p:notes><a:t>Заметка докладчика: уточнить цифры</a:t></p:notes>",
                ),
            ],
        );
        let e = extract(&path, Kind::Pptx);
        assert!(
            e.content.contains("Слайд про бюджет"),
            "текст: {}",
            e.content
        );
        assert!(
            e.content.contains("Заметка докладчика"),
            "заметки не попали в текст: {}",
            e.content
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn docx_footnotes_are_indexed() {
        let dir = std::env::temp_dir().join("poiskovik_docx_notes_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.docx");
        write_zip(
            &path,
            &[
                (
                    "word/document.xml",
                    "<w:document><w:body><w:p><w:r><w:t>Основной текст</w:t></w:r></w:p></w:body></w:document>",
                ),
                (
                    "word/footnotes.xml",
                    "<w:footnotes><w:footnote><w:p><w:r><w:t>Сноска про источник</w:t></w:r></w:p></w:footnote></w:footnotes>",
                ),
            ],
        );
        let e = extract(&path, Kind::Docx);
        assert!(e.content.contains("Основной текст"), "текст: {}", e.content);
        assert!(
            e.content.contains("Сноска про источник"),
            "сноски не попали в текст: {}",
            e.content
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pptx_extraction() {
        let dir = std::env::temp_dir().join("poiskovik_pptx_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.pptx");
        write_zip(
            &path,
            &[(
                "ppt/slides/slide1.xml",
                "<p:sld><a:t>zebrapptx slide title</a:t></p:sld>",
            )],
        );
        let e = extract(&path, Kind::Pptx);
        assert!(e.content.contains("zebrapptx"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Минимальный валидный PDF с одной страницей и текстом `text`.
    fn minimal_pdf(text: &str) -> Vec<u8> {
        minimal_pdf_with_title(text, None)
    }

    /// PDF с одной страницей текста и (опционально) `/Info /Title` в UTF-16BE.
    fn minimal_pdf_with_title(text: &str, title: Option<&str>) -> Vec<u8> {
        let mut buf: Vec<u8> = Vec::new();
        let mut offsets: Vec<usize> = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let push = |buf: &mut Vec<u8>, offsets: &mut Vec<usize>, body: String| {
            offsets.push(buf.len());
            buf.extend_from_slice(body.as_bytes());
        };
        push(
            &mut buf,
            &mut offsets,
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".into(),
        );
        push(
            &mut buf,
            &mut offsets,
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".into(),
        );
        push(&mut buf, &mut offsets, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n".into());
        let stream = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
        push(
            &mut buf,
            &mut offsets,
            format!(
                "4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
                stream.len(),
                stream
            ),
        );
        push(
            &mut buf,
            &mut offsets,
            "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".into(),
        );
        let info_obj = if let Some(title) = title {
            let mut utf16 = vec![0xFEu8, 0xFF];
            for unit in title.encode_utf16() {
                utf16.extend_from_slice(&unit.to_be_bytes());
            }
            let hex: String = utf16.iter().map(|b| format!("{b:02X}")).collect();
            push(
                &mut buf,
                &mut offsets,
                format!("6 0 obj\n<< /Title <{hex}> >>\nendobj\n"),
            );
            true
        } else {
            false
        };
        let xref_pos = buf.len();
        let size = offsets.len() + 1;
        buf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for off in &offsets {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let info_ref = if info_obj { " /Info 6 0 R" } else { "" };
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {size} /Root 1 0 R{info_ref} >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );
        buf
    }

    #[test]
    fn pdf_extraction() {
        let dir = std::env::temp_dir().join("poiskovik_pdf_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.pdf");
        fs::write(&path, minimal_pdf("zebrapdf report body")).unwrap();
        let e = extract(&path, Kind::Pdf);
        assert!(e.content.contains("zebrapdf"), "текст PDF: {:?}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_title_from_info_is_read() {
        let dir = std::env::temp_dir().join("poiskovik_pdf_title_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.pdf");
        fs::write(
            &path,
            minimal_pdf_with_title("body text", Some("Квартальный отчёт")),
        )
        .unwrap();
        let e = extract(&path, Kind::Pdf);
        assert_eq!(e.title.as_deref(), Some("Квартальный отчёт"));
        assert!(e.content.contains("body text"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_entry_bomb_is_rejected() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("poiskovik_zipbomb_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bomb.docx");
        {
            let file = fs::File::create(&path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("word/document.xml", opts).unwrap();
            // ~2 МБ нулей, сжимаются почти до нуля; лимит записи должен срабатывать.
            let payload = vec![b'0'; 2 * 1024 * 1024];
            zw.write_all(&payload).unwrap();
            zw.finish().unwrap();
        }
        // Не паникует и не раздувается: содержимое ограничено лимитом записи.
        let e = extract(&path, Kind::Docx);
        assert!(e.content.len() as u64 <= MAX_ZIP_ENTRY_BYTES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_id3_metadata() {
        let dir = std::env::temp_dir().join("poiskovik_audio_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.mp3");
        fs::write(&path, b"").unwrap();
        let mut tag = id3::Tag::new();
        tag.set_title("zebraaudio title");
        tag.set_artist("zebraartist");
        tag.write_to_path(&path, id3::Version::Id3v24).unwrap();
        let e = extract(&path, Kind::Audio);
        assert!(e.content.contains("zebraaudio"), "content: {}", e.content);
        assert!(e.content.contains("zebraartist"), "content: {}", e.content);
        assert_eq!(e.title.as_deref(), Some("zebraaudio title"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_without_exif_is_empty() {
        let dir = std::env::temp_dir().join("poiskovik_image_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("i.jpg");
        fs::write(&path, b"\xFF\xD8\xFF\xD9").unwrap(); // SOI/EOI без EXIF
        assert_eq!(extract(&path, Kind::Image).content, "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf16_with_bom_is_decoded() {
        // "zebrautf16 привет" в UTF-16LE с BOM.
        let mut bytes: Vec<u8> = vec![0xFF, 0xFE];
        for u in "zebrautf16 привет".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text(&bytes).as_deref(), Some("zebrautf16 привет"));

        // UTF-16BE.
        let mut be: Vec<u8> = vec![0xFE, 0xFF];
        for u in "zebrabe".encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_text(&be).as_deref(), Some("zebrabe"));

        // UTF-8 BOM отбрасывается.
        let mut utf8: Vec<u8> = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice("zebra8".as_bytes());
        assert_eq!(decode_text(&utf8).as_deref(), Some("zebra8"));
    }

    #[test]
    fn rtf_cyrillic_via_codepage() {
        // \ansicpg1251 + \'f2 = 'т' (CP1251 0xF2).
        let text = rtf_to_text(r"{\rtf1\ansi\ansicpg1251 \'f2\'e5\'ea\'f1\'f2}");
        assert_eq!(text, "текст");
    }

    #[test]
    fn rtf_cp1252_default() {
        // Без ansicpg — 1252: \'e9 = 'é'.
        let text = rtf_to_text(r"{\rtf1\ansi caf\'e9}");
        assert_eq!(text, "café");
    }

    #[test]
    fn mime_words_are_decoded() {
        // =?UTF-8?B?0J7RgtGH0ZHRgg==?= = «Отчёт»
        let subject = decode_mime_words("=?UTF-8?B?0J7RgtGH0ZHRgg==?= за ноябрь");
        assert_eq!(subject, "Отчёт за ноябрь");
        // Q-кодирование: =D0=9E=D1=82 (UTF-8 «От»), _ — пробел.
        let q = decode_mime_words("=?UTF-8?Q?=D0=9E=D1=82=D1=87=D0=B5=D1=82?=");
        assert_eq!(q, "Отчет");
        // CP1251: 0xCE 0xF2 0xF7 0xE5 0xF2 = «Отчет».
        let cp = decode_mime_words("=?windows-1251?B?zvL35fI=?=");
        assert_eq!(cp, "Отчет");
        // Не encoded-word — без изменений.
        assert_eq!(decode_mime_words("plain subject"), "plain subject");
    }

    #[test]
    fn q_encoding_handles_bytes() {
        assert_eq!(decode_q_encoding("a_b=20c"), b"a b c".to_vec());
    }

    #[test]
    fn eml_base64_body_is_decoded() {
        let mail = "Subject: Base64\n\
                    Content-Type: text/plain; charset=utf-8\n\
                    Content-Transfer-Encoding: base64\n\
                    \n\
                    0J/RgNC40LLQtdGC\n";
        let (meta, body) = parse_mail(mail);
        assert_eq!(meta.subject, "Base64");
        assert_eq!(body.trim(), "Привет");
    }

    #[test]
    fn eml_quoted_printable_cp1251_body_is_decoded() {
        let mail = "Subject: QP\n\
                    Content-Type: text/plain; charset=windows-1251\n\
                    Content-Transfer-Encoding: quoted-printable\n\
                    \n\
                    =CE=F2=F7=B8=F2\n";
        let (_, body) = parse_mail(mail);
        assert_eq!(body.trim(), "Отчёт");
    }

    #[test]
    fn eml_multipart_prefers_plain_text() {
        let mail = "Subject: Multi\n\
                    Content-Type: multipart/alternative; boundary=\"b1\"\n\
                    \n\
                    --b1\n\
                    Content-Type: text/plain; charset=utf-8\n\
                    \n\
                    plain part\n\
                    --b1\n\
                    Content-Type: text/html; charset=utf-8\n\
                    \n\
                    <p>html part</p>\n\
                    --b1--\n";
        let (_, body) = parse_mail(mail);
        assert_eq!(body.trim(), "plain part");
    }

    #[test]
    fn eml_html_only_part_becomes_text() {
        let mail = "Subject: Html\n\
                    Content-Type: text/html; charset=utf-8\n\
                    \n\
                    <html><body><p>Привет <b>мир</b></p></body></html>\n";
        let (_, body) = parse_mail(mail);
        assert!(body.contains("Привет"), "тело: {body}");
        assert!(body.contains("мир"), "тело: {body}");
        assert!(!body.contains("<p>"), "теги не убраны: {body}");
    }

    #[test]
    fn quoted_printable_soft_breaks() {
        assert_eq!(decode_quoted_printable("abc=\ndef"), b"abcdef".to_vec());
        assert_eq!(decode_quoted_printable("a_b"), b"a_b".to_vec());
    }

    #[test]
    fn pdf_strings_are_decoded() {
        // UTF-16BE с BOM: «Тест».
        let mut utf16 = vec![0xFE, 0xFF];
        for unit in "Тест".encode_utf16() {
            utf16.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_pdf_text(&utf16), "Тест");
        // PDFDocEncoding (≈CP1252): 0xE9 = é.
        assert_eq!(decode_pdf_text(b"Caf\xe9"), "Café");
    }

    #[test]
    fn dxf_text_mtext_and_attributes_are_indexed() {
        use acadrust::entities::{AttributeEntity, EntityType, Insert, MText, Text};
        use acadrust::{CadDocument, DxfWriter};

        let dir = std::env::temp_dir().join("poiskovik_dxf_text");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.dxf");

        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(Text::with_value(
            "УникальныйТекстЧертежа",
            acadrust::types::Vector3::ZERO,
        )))
        .unwrap();
        let mut mtext = MText::with_value(
            "Многострочный\\PТекст{\\fArial|b0;СФорматированием}",
            acadrust::types::Vector3::ZERO,
        );
        mtext.value = "Многострочный\\PТекст{\\fArial|b0;СФорматированием}".to_string();
        doc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
        let mut insert = Insert::new("ШТАМП", acadrust::types::Vector3::ZERO);
        insert
            .attributes
            .push(AttributeEntity::simple("ШИФР", "Р-132-Уникальный"));
        doc.add_entity(EntityType::Insert(insert)).unwrap();
        DxfWriter::new(&doc).write_to_file(&path).unwrap();

        let e = extract(&path, Kind::Dxf);
        assert!(
            e.content.contains("УникальныйТекстЧертежа"),
            "текст: {}",
            e.content
        );
        assert!(
            e.content
                .contains("[МТекст] Многострочный ТекстСФорматированием"),
            "mtext: {}",
            e.content
        );
        assert!(
            e.content.contains("[Атрибут ШИФР] Р-132-Уникальный"),
            "атрибут: {}",
            e.content
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mtext_formatting_is_cleaned() {
        let cleaned = clean_mtext("Строка1\\PСтрока2{\\fArial|b0;Жирный}\\~и \\S1/2;");
        assert!(cleaned.contains("Строка1"));
        assert!(cleaned.contains("Строка2"));
        assert!(cleaned.contains("Жирный"));
        assert!(!cleaned.contains("\\P"));
        assert!(!cleaned.contains("Arial"));
    }

    #[test]
    fn xlsx_title_from_core_props() {
        let dir = std::env::temp_dir().join("poiskovik_xlsx_title");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.xlsx");
        write_zip(
            &path,
            &[
                ("xl/sharedStrings.xml", "<sst><si><t>ячейка</t></si></sst>"),
                (
                    "docProps/core.xml",
                    "<cp:coreProperties><dc:title>Бюджет 2026</dc:title></cp:coreProperties>",
                ),
            ],
        );
        let e = extract(&path, Kind::Xlsx);
        assert_eq!(e.title.as_deref(), Some("Бюджет 2026"));
        assert!(e.content.contains("ячейка"), "текст: {}", e.content);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_title_cp1251_without_bom_is_decoded() {
        // Windows-программы пишут /Title в CP1251 без BOM: «ТП-ТОМ-ХХ-25».
        let bytes = b"\xd2\xcf-\xd2\xce\xcc-\xd5\xd5-25";
        assert_eq!(decode_pdf_text(bytes), "ТП-ТОМ-ХХ-25");
        // Латинские акценты не должны превращаться в кириллицу.
        assert_eq!(decode_pdf_text(b"caf\xe9"), "café");
    }

    #[test]
    fn eml_headers_and_body() {
        let mail = "From: Zebra Sender <zebrasender@example.com>\r\n\
                    To: zebrarecipient@example.com\r\n\
                    Subject: Zebra Dinner\r\n\
                    X-Long: first\r\n\
                     second\r\n\
                    \r\n\
                    Hello zebrabody text.\r\n";
        let (meta, body) = parse_mail(mail);
        assert!(meta.from.contains("zebrasender"));
        assert_eq!(meta.to, "zebrarecipient@example.com");
        assert_eq!(meta.subject, "Zebra Dinner");
        assert!(body.contains("zebrabody"));
    }

    #[test]
    fn mbox_messages_are_split() {
        let dir = std::env::temp_dir().join("poiskovik_mbox_split_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mail.mbox");
        fs::write(
            &path,
            "From - Mon Jan 1 00:00:00 2026\nSubject: Первое\nFrom: a@example.com\n\nтело один\n\
             From - Mon Jan 2 00:00:00 2026\nSubject: Второе\nFrom: b@example.com\n\nтело два\n",
        )
        .unwrap();
        let size = fs::metadata(&path).unwrap().len();
        let messages = read_mbox_messages(&path, size, 10).expect("mbox");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].0.subject, "Первое");
        assert_eq!(messages[1].0.from, "b@example.com");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn eml_extraction_title_is_subject() {
        let dir = std::env::temp_dir().join("poiskovik_eml_test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.eml");
        fs::write(
            &path,
            "From: a@b.c\r\nTo: d@e.f\r\nSubject: zebrasubject line\r\n\r\nzebrabody\r\n",
        )
        .unwrap();
        let e = extract(&path, Kind::Email);
        assert_eq!(e.title.as_deref(), Some("zebrasubject line"));
        assert!(e.content.contains("zebrabody"));
        assert!(e.content.contains("from: a@b.c"));
        // Метаданные приходят из того же прохода, что и текст (без второго чтения).
        let (same, meta) = extract_with_size(&path, Kind::Email, 200);
        assert_eq!(same, e);
        let meta = meta.expect("метаданные письма");
        assert!(meta.from.contains("a@b.c"));
        assert_eq!(meta.subject, "zebrasubject line");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_or_garbage_email_inputs_do_not_panic() {
        let dir = std::env::temp_dir().join("poiskovik_email_trunc");
        fs::create_dir_all(&dir).unwrap();
        let samples = [
            "From - Mon Nov 24 09:00:00 2026\nSubject: One\n\nbody...",
            "Subject: no from\r\n\r\nтело письма\r\n",
            "garbage without any headers",
            "",
        ];
        for (i, s) in samples.iter().enumerate() {
            for kind in [Kind::Email, Kind::Mbox] {
                let path = dir.join(format!("m{i}.eml"));
                fs::write(&path, s).unwrap();
                // Парсер не должен паниковать на любом входе.
                let (ex, _meta) = extract_with_size(&path, kind, s.len() as u64);
                let _ = ex.title;
            }
        }
        // Минимальный OLE-заголовок .msg без потоков.
        fs::write(
            dir.join("x.msg"),
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\x00\x00\x00\x00",
        )
        .unwrap();
        let _ = extract_with_size(&dir.join("x.msg"), Kind::Msg, 12);
        // Mbox-разбиение на лимите сообщений.
        let big = dir.join("big.mbox");
        fs::write(
            &big,
            (0..300).map(|_| "From - filler\n").collect::<String>(),
        )
        .unwrap();
        let _ = read_mbox_messages(&big, 3000, 150);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_docx_does_not_panic() {
        let dir = std::env::temp_dir().join("poiskovik_docx_trunc");
        fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.docx");
        write_zip(
            &good,
            &[(
                "word/document.xml",
                "<w:document><w:body>zebradocx</w:body></w:document>",
            )],
        );
        let bytes = fs::read(&good).unwrap();
        let bad = dir.join("bad.docx");
        fs::write(&bad, &bytes[..bytes.len() / 2]).unwrap();
        let _ = extract(&bad, Kind::Docx);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_pdf_does_not_panic() {
        let dir = std::env::temp_dir().join("poiskovik_pdf_trunc");
        fs::create_dir_all(&dir).unwrap();
        let full = minimal_pdf("zebrapdf");
        let bad = dir.join("bad.pdf");
        fs::write(&bad, &full[..full.len() / 2]).unwrap();
        let _ = extract(&bad, Kind::Pdf);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, windows))]
mod pool_tests {
    use super::*;

    fn fake_worker() -> (ParserWorker, u32) {
        use std::process::{Command, Stdio};
        let mut child = Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("fake worker process");
        let pid = child.id();
        let stdin = child.stdin.take().expect("stdin");
        let (_tx, rx) = std::sync::mpsc::channel();
        (ParserWorker { child, stdin, rx }, pid)
    }

    #[test]
    fn expired_idle_worker_is_killed() {
        let (worker, pid) = fake_worker();
        let now = std::time::Instant::now();
        let old = now - PARSER_IDLE_TTL - std::time::Duration::from_secs(1);
        let (keep, expired) = split_idle_workers(vec![(worker, old)], now, PARSER_IDLE_TTL);
        assert!(keep.is_empty());
        assert_eq!(expired.len(), 1);
        drop(expired);
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .expect("tasklist");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains(&pid.to_string()),
            "простаивающий воркер должен быть завершён: {text}"
        );
    }

    #[test]
    fn fresh_idle_worker_is_kept() {
        let (worker, _pid) = fake_worker();
        let now = std::time::Instant::now();
        let (keep, expired) = split_idle_workers(vec![(worker, now)], now, PARSER_IDLE_TTL);
        assert_eq!(keep.len(), 1);
        assert!(expired.is_empty());
        // Оставшийся воркер завершается при Drop (kill + wait).
        drop(keep);
    }
}
