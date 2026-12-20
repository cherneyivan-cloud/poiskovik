//! Индексатор: обход дерева, извлечение текста, сборка [`Document`].
//!
//! Правила индексации — `docs/oracle.md` раздел 2 и живые данные 6.5.

pub mod bookmarks;
pub mod browser_cache;
pub mod classify;
pub mod crawl;
pub mod history;
pub mod incremental;
pub mod legacy_office;
pub mod parsers;
pub mod pst;
pub mod streaming;
pub mod temp_db;
pub mod thunderbird;

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rayon::prelude::*;

use crate::core::{Category, DocId, Document};

/// Расширения, которые оригинал Google Desktop пропускал при индексации
/// (реестр `HKCU\Software\Google\Google Desktop\file_extensions_to_skip`).
pub const DEFAULT_SKIP_EXTENSIONS: &[&str] = &[
    "tmp", "temp", "moztmp", "log", "pst", "ost", "oab", "nk2", "dat", "000", "pf", "xml", "obj",
    "pdb", "tlb", "pcc", "pch", "exp", "res", "map", "sconsign", "msf", "pyc", "pyo",
];

/// Каталоги, которые не индексируются (oracle 2.2 + технические: node_modules, .git, target).
pub const DEFAULT_SKIP_DIRS: &[&str] = &[
    "AppData",
    "Local Settings",
    "PrintHood",
    "Recent",
    "SendTo",
    "Startup",
    "Templates",
    "Cache",
    "Cookies",
    "History",
    "$Recycle.Bin",
    "System Volume Information",
    "Windows",
    "Windows.old",
    "Documents and Settings",
    "ProgramData",
    "Program Files",
    "Program Files (x86)",
    "Program Files (Arm)",
    "Recovery",
    "PerfLogs",
    "MSOCache",
    "Config.Msi",
    "$WinREAgent",
    "$SysReset",
    "$Windows.~BT",
    "$Windows.~WS",
    "OneDriveTemp",
    "EFI",
    "Boot",
    "found.000",
    "node_modules",
    ".git",
    "target",
];

/// Конфигурация сканирования.
#[derive(Debug, Clone)]
pub struct ScanConfig {
    /// Корни для индексации.
    pub roots: Vec<PathBuf>,
    /// Имена исключаемых каталогов.
    pub skip_dirs: Vec<String>,
    /// Исключаемые расширения (без точки).
    pub skip_extensions: Vec<String>,
}

impl ScanConfig {
    /// Конфигурация с набором пропусков по умолчанию.
    ///
    /// В тестовом режиме Outlook (`GDESKTOP_OUTLOOK=1`) `pst`/`ost` убираются
    /// из списка пропускаемых расширений; по умолчанию они не сканируются.
    pub fn with_defaults(roots: Vec<PathBuf>) -> Self {
        let mut skip_extensions: Vec<String> = DEFAULT_SKIP_EXTENSIONS
            .iter()
            .map(|s| s.to_string())
            .collect();
        if pst::outlook_test_mode() {
            skip_extensions
                .retain(|e| !e.eq_ignore_ascii_case("pst") && !e.eq_ignore_ascii_case("ost"));
        }
        Self {
            roots,
            skip_dirs: DEFAULT_SKIP_DIRS.iter().map(|s| s.to_string()).collect(),
            skip_extensions,
        }
    }
}

/// Приёмник порций разобранных документов: `false` — остановить разбор.
pub type DocumentHook<'a> = &'a mut dyn FnMut(&[Document]) -> bool;

/// Итог сканирования.
#[derive(Debug, Default)]
pub struct ScanReport {
    pub documents: Vec<Document>,
    /// Файлов пропущено по расширению.
    pub skipped_by_extension: u64,
    /// Ошибок чтения метаданных/файлов.
    pub errors: u64,
    /// Всего найдено файлов (до фильтрации).
    pub files_found: u64,
    /// Документов переиспользовано без перечитывания (инкрементальное обновление).
    pub reused: u64,
    /// Первые ошибки с путём и сообщением (для диагностики).
    pub error_samples: Vec<(String, String)>,
    /// Бюджет текста исчерпан: часть файлов проиндексирована только по имени
    /// (защита от OOM при индексации всего диска).
    pub content_budget_exhausted: bool,
    /// Сработал лимит числа документов: файлов больше, часть не попала в индекс
    /// (`GDESKTOP_MAX_DOCUMENTS`).
    pub documents_capped: bool,
    /// Сканирование отменено пользователем (например, долгий обход сетевой папки):
    /// результат частичный, его можно сохранить.
    pub cancelled: bool,
}

/// Имя файла как строка (lossy для не-UTF-8 имён).
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// mtime как epoch-миллисекунды (для сортировки RECENCY).
fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Ограничитель одновременного разбора «тяжёлых» файлов (> 1 МБ).
///
/// PDF/Office/архивы на больших файлах выделяют в разы больше своего размера; при
/// восьми потоках это гигабайтные пики. Такие файлы разбираем не более чем по два.
struct HeavyGate {
    free: std::sync::Mutex<usize>,
    cv: std::sync::Condvar,
}

impl HeavyGate {
    fn new(permits: usize) -> Self {
        Self {
            free: std::sync::Mutex::new(permits),
            cv: std::sync::Condvar::new(),
        }
    }

    fn acquire(&self) -> HeavyPermit<'_> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        while *free == 0 {
            free = self.cv.wait(free).unwrap_or_else(|e| e.into_inner());
        }
        *free -= 1;
        HeavyPermit { gate: self }
    }
}

struct HeavyPermit<'a> {
    gate: &'a HeavyGate,
}

impl Drop for HeavyPermit<'_> {
    fn drop(&mut self) {
        let mut free = self.gate.free.lock().unwrap_or_else(|e| e.into_inner());
        *free += 1;
        self.gate.cv.notify_one();
    }
}

/// Файлы больше этого размера считаются «тяжёлыми» для одновременного разбора.
const HEAVY_FILE_BYTES: u64 = 1024 * 1024;

/// Ограничитель одновременного разбора крупных файлов для потокового скана (GUI):
/// не даёт восьми потокам разбирать восемь больших PDF одновременно.
pub struct HeavyLimiter(HeavyGate);

impl HeavyLimiter {
    pub fn new_default() -> Self {
        Self(HeavyGate::new(heavy_limit()))
    }

    /// Выполняет `f`, занимая слот для «тяжёлого» файла (если `heavy`).
    pub fn run<R>(&self, heavy: bool, f: impl FnOnce() -> R) -> R {
        let _permit = if heavy { Some(self.0.acquire()) } else { None };
        f()
    }
}

/// Сколько потоков разбора: все логические ядра, но не больше 12
/// (`GDESKTOP_PARSE_THREADS` переопределяет).
fn parse_threads() -> usize {
    std::env::var("GDESKTOP_PARSE_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .min(12)
        })
}

/// Сколько крупных файлов разбирать одновременно (половина ядер, 2..=4;
/// `GDESKTOP_HEAVY_FILES` переопределяет). Один DWG на 15 МБ — это ~460 МБ пика.
fn heavy_limit() -> usize {
    std::env::var("GDESKTOP_HEAVY_FILES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or_else(|| {
            (std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                / 2)
            .clamp(2, 4)
        })
}

/// Ловит панику парсера: один повреждённый файл не должен обрывать скан всего каталога.
fn guarded<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(_) => Err(io::Error::other("паника при разборе файла")),
    }
}

/// Бюджет текста на один скан: сколько байт содержимого суммарно читать.
///
/// Весь извлечённый текст живёт в документах и в постингах индекса. Для индекса всего
/// диска это гигабайты, поэтому после исчерпания бюджета файлы индексируются только по
/// имени — иначе процесс съедает память и падает (OOM).
#[derive(Debug)]
pub struct ContentBudget {
    remaining: std::sync::atomic::AtomicU64,
}

impl ContentBudget {
    /// Бюджет на `bytes` байт содержимого.
    pub fn new(bytes: u64) -> Self {
        Self {
            remaining: std::sync::atomic::AtomicU64::new(bytes),
        }
    }

    /// Сколько ещё можно прочитать.
    pub fn remaining(&self) -> u64 {
        self.remaining.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Списывает прочитанный текст; `false` — бюджет уже кончился (текст не читался).
    pub fn charge(&self, bytes: u64) -> bool {
        let mut current = self.remaining();
        loop {
            if current == 0 {
                return false;
            }
            let next = current.saturating_sub(bytes);
            match self.remaining.compare_exchange_weak(
                current,
                next,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }
}

/// Лимита числа документов по умолчанию нет: индексируются все найденные файлы.
/// Переменная `GDESKTOP_MAX_DOCUMENTS` может задать предел добровольно.
pub fn default_max_documents() -> usize {
    std::env::var("GDESKTOP_MAX_DOCUMENTS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(usize::MAX)
}

/// Бюджета текста по умолчанию нет: содержимое читается у всех файлов.
/// `GDESKTOP_CONTENT_BUDGET_MB` может задать предел добровольно (МБ).
pub fn default_content_budget() -> u64 {
    std::env::var("GDESKTOP_CONTENT_BUDGET_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .map(|mb| mb * 1024 * 1024)
        .unwrap_or(u64::MAX)
}

/// Собирает документы для одного файла: обычно один, но zip/mbox/PST раскрываются в несколько.
fn build_documents_cached(
    id: DocId,
    path: &Path,
    skip_extensions: &[String],
    cache: &HashMap<&str, &Document>,
    budget: &ContentBudget,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<Vec<(Document, bool)>> {
    let meta = fs::metadata(path)?;
    build_documents_with_meta(
        id,
        path,
        skip_extensions,
        cache,
        budget,
        meta.len(),
        mtime_ms(&meta),
        cancel,
    )
}

/// Как `build_documents_cached`, но с уже полученными `size`/`mtime` (без второго
/// `stat` по сетевому диску).
#[allow(clippy::too_many_arguments)]
fn build_documents_with_meta(
    id: DocId,
    path: &Path,
    skip_extensions: &[String],
    cache: &HashMap<&str, &Document>,
    budget: &ContentBudget,
    size: u64,
    mtime: i64,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<Vec<(Document, bool)>> {
    let name = file_name(path);
    let kind = classify::classify(&name, skip_extensions);
    if kind == classify::Kind::Zip {
        return match build_zip_documents(path, size, mtime, budget)? {
            Some(docs) => Ok(docs.into_iter().map(|doc| (doc, false)).collect()),
            // Архив не читается (повреждён/временно занят): сохраняем прежние
            // документы из него, чтобы поиск не терял текст.
            None => {
                let prefix = format!("{}!", path.to_string_lossy());
                let previous: Vec<(Document, bool)> = cache
                    .values()
                    .filter(|doc| doc.path.starts_with(&prefix))
                    .map(|doc| ((*doc).clone(), true))
                    .collect();
                Ok(previous)
            }
        };
    }
    if kind == classify::Kind::Mbox {
        return build_mbox_documents(path, cache, budget, size, mtime);
    }
    if matches!(kind, classify::Kind::Pst | classify::Kind::Ost) {
        return build_outlook_documents(path, cache, budget, size, mtime, cancel);
    }
    build_document_with_meta(id, path, skip_extensions, cache, budget, size, mtime)
        .map(|pair| vec![pair])
}

/// Элементы Outlook PST/OST — каждый отдельным документом (`pst://<путь>#<Entry.id>`).
fn build_outlook_documents(
    path: &Path,
    cache: &HashMap<&str, &Document>,
    budget: &ContentBudget,
    size: u64,
    mtime: i64,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<Vec<(Document, bool)>> {
    let prefix = pst::outlook_doc_prefix(path);
    if budget.remaining() == 0 {
        return Ok(Vec::new());
    }
    let docs = match pst::read_outlook_documents(path, mtime, cancel) {
        Ok(docs) => docs,
        Err(err) => {
            // Временная ошибка (файл занят Outlook, сбой парсера): в не-потоковом
            // скане сохраняем ранее извлечённые элементы из кэша.
            let previous: Vec<(Document, bool)> = cache
                .values()
                .filter(|doc| doc.path.starts_with(&prefix))
                .map(|doc| ((*doc).clone(), true))
                .collect();
            if !previous.is_empty() {
                return Ok(previous);
            }
            return Err(io::Error::other(err));
        }
    };
    let mut kept = Vec::with_capacity(docs.len());
    for doc in docs {
        if !doc.content.is_empty() && !budget.charge(doc.content.len() as u64) {
            break;
        }
        kept.push((doc, false));
    }
    let _ = size;
    Ok(kept)
}

/// Документы писем из `.mbox` — каждое письмо отдельным документом (как в GDS),
/// с метаданными для фильтров `subject:`/`from:`/`to:`.
fn build_mbox_documents(
    path: &Path,
    cache: &HashMap<&str, &Document>,
    budget: &ContentBudget,
    size: u64,
    mtime: i64,
) -> io::Result<Vec<(Document, bool)>> {
    let path_string = path.to_string_lossy();
    let prefix = format!("{path_string}#");
    if budget.remaining() == 0 {
        return Ok(Vec::new());
    }
    let messages = parsers::read_mbox_messages(path, size, 512).unwrap_or_default();
    if messages.is_empty() && size > 0 {
        // Файл не читается — сохраняем уже извлечённые письма.
        let previous: Vec<(Document, bool)> = cache
            .values()
            .filter(|doc| doc.path.starts_with(&prefix))
            .map(|doc| ((*doc).clone(), true))
            .collect();
        if !previous.is_empty() {
            return Ok(previous);
        }
        return Ok(Vec::new());
    }
    let docs: Vec<Document> = messages
        .into_iter()
        .enumerate()
        .map(|(i, (mail, body))| {
            let subject = mail.subject.clone();
            let mut content = String::new();
            for (field, value) in [
                ("from", &mail.from),
                ("to", &mail.to),
                ("cc", &mail.cc),
                ("bcc", &mail.bcc),
                ("subject", &subject),
            ] {
                if !value.trim().is_empty() {
                    content.push_str(field);
                    content.push_str(": ");
                    content.push_str(value);
                    content.push('\n');
                }
            }
            content.push_str(&body);
            Document {
                id: 0,
                path: format!("{prefix}{i}"),
                file_name: if subject.trim().is_empty() {
                    "message".to_string()
                } else {
                    subject.clone()
                },
                category: Category::Email,
                size: body.len() as u64,
                mtime_ms: mtime,
                title: if subject.trim().is_empty() {
                    None
                } else {
                    Some(subject)
                },
                content,
                email: Some(Box::new(mail)),
            }
        })
        .collect();
    Ok(docs.into_iter().map(|doc| (doc, false)).collect())
}

/// Документы текстовых файлов внутри zip (пути вида `archive.zip!inner/file.txt`).
/// `None` — архив не открылся (ошибка разбора); пустой вектор — текста внутри нет.
fn build_zip_documents(
    path: &Path,
    size: u64,
    mtime: i64,
    budget: &ContentBudget,
) -> io::Result<Option<Vec<Document>>> {
    if budget.remaining() == 0 {
        return Ok(Some(Vec::new()));
    }
    let Some(entries) = parsers::read_zip_text_entries(path, size) else {
        return Ok(None);
    };
    budget.charge(entries.iter().map(|e| e.text.len() as u64).sum());
    let archive = path.to_string_lossy();
    Ok(Some(
        entries
            .into_iter()
            .map(|entry| {
                let inner_name = entry
                    .name
                    .rsplit('/')
                    .next()
                    .unwrap_or(entry.name.as_str())
                    .to_string();
                Document {
                    id: 0,
                    path: format!("{archive}!{}", entry.name),
                    file_name: inner_name,
                    category: classify::category_for(&entry.name),
                    size: entry.size,
                    mtime_ms: mtime,
                    title: entry.title,
                    content: entry.text,
                    email: None,
                }
            })
            .collect(),
    ))
}

/// Собирает один документ; если файл не изменился (mtime+size), берёт его из кэша
/// без перечитывания содержимого. Возвращает `(документ, переиспользован)`.
///
/// Метаданные (`size`, `mtime`) уже получены вызывающим — без повторного `stat`.
#[allow(clippy::too_many_arguments)]
fn build_document_with_meta(
    id: DocId,
    path: &Path,
    skip_extensions: &[String],
    cache: &HashMap<&str, &Document>,
    budget: &ContentBudget,
    size: u64,
    mtime: i64,
) -> io::Result<(Document, bool)> {
    let path_string = path.to_string_lossy().into_owned();
    let name = file_name(path);
    let kind = classify::classify(&name, skip_extensions);

    if let Some(prev) = cache.get(path_string.as_str())
        && prev.mtime_ms == mtime
        && prev.size == size
    {
        // Документ без текста (например, содержимое не попало в бюджет прошлого скана)
        // переразбираем, если бюджет позволяет: иначе значение из файла не найдётся
        // даже после исправлений парсеров и повторной индексации.
        let retry_empty =
            prev.content.trim().is_empty() && kind_wants_text(&kind) && budget.remaining() > 0;
        if !retry_empty {
            let doc = Document {
                id,
                ..(*prev).clone()
            };
            return Ok((doc, true));
        }
    }

    // Бюджет текста исчерпан — индексируем только имя/заголовок (иначе OOM на большом
    // диске). Метаданные письма тоже не читаем: это чтение всего файла.
    if budget.remaining() == 0 {
        return Ok((
            Document {
                id,
                path: path_string,
                category: classify::category_for(&name),
                file_name: name,
                size,
                mtime_ms: mtime,
                title: None,
                content: String::new(),
                email: None,
            },
            false,
        ));
    }
    // Текст и метаданные письма — из одного прохода по файлу (P2-9).
    let (mut extracted, parsed_email) = parsers::extract_with_size(path, kind, size);
    // Списываем прочитанный текст с общего бюджета скана (по умолчанию бюджета нет).
    if !extracted.content.is_empty() {
        budget.charge(extracted.content.len() as u64);
    }
    // Временная ошибка чтения/разбора не должна «стирать» уже проиндексированный
    // текст: если файл непустой, а результат пустой — оставляем прежнее содержимое.
    let mut text_reused = false;
    let prev = cache.get(path_string.as_str()).copied();
    if let Some(prev) = prev
        && keep_previous_text(&extracted, size, prev)
    {
        extracted = parsers::Extracted {
            content: prev.content.clone(),
            title: prev.title.clone(),
        };
        text_reused = true;
    }
    // Если разбор не удался, метаданные письма берём из прежней версии документа.
    let email = parsed_email
        .map(Box::new)
        .or_else(|| prev.and_then(|doc| doc.email.clone()));
    Ok((
        Document {
            id,
            path: path_string,
            category: classify::category_for(&name),
            file_name: name,
            size,
            mtime_ms: mtime,
            title: extracted.title,
            content: extracted.content,
            email,
        },
        text_reused,
    ))
}

/// Стоит ли сохранить текст предыдущей версии документа: файл непустой, новый текст
/// пустой (ошибка чтения/разбора), а раньше текст был.
fn keep_previous_text(extracted: &parsers::Extracted, size: u64, prev: &Document) -> bool {
    size > 0 && extracted.content.trim().is_empty() && !prev.content.trim().is_empty()
}

/// Типы, у которых содержимое вообще может быть извлечено (для повторного разбора
/// документов без текста при инкрементальном скане).
fn kind_wants_text(kind: &classify::Kind) -> bool {
    !matches!(
        kind,
        classify::Kind::Skip
            | classify::Kind::Image
            | classify::Kind::Audio
            | classify::Kind::NameOnly
    )
}

/// Живой прогресс сканирования (для GUI/CLI): сколько файлов всего и сколько обработано.
///
/// Обновляется из параллельного обхода (`rayon`), читается из другого потока.
#[derive(Debug, Default)]
pub struct ScanProgress {
    /// Сколько файлов будет обработано (становится известным после обхода каталогов).
    total: std::sync::atomic::AtomicU64,
    /// Сколько файлов уже обработано.
    done: std::sync::atomic::AtomicU64,
    /// Сколько файлов найдено в ходе обхода (растёт, пока total ещё неизвестен).
    discovered: std::sync::atomic::AtomicU64,
    /// Сколько файлов переиспользовано из прежнего индекса (не перечитывались).
    reused: std::sync::atomic::AtomicU64,
    /// Файл, который разбирается прямо сейчас (для строки статуса).
    /// `ArcSwapOption`: чтение/запись без мьютекса — рабочие потоки не ждут
    /// друг друга на каждом файле, а UI просто видит последний снимок.
    current: arc_swap::ArcSwapOption<String>,
}

impl ScanProgress {
    /// Всего файлов-кандидатов (0 — обход ещё идёт).
    pub fn total(&self) -> u64 {
        self.total.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Уже обработано файлов.
    pub fn done(&self) -> u64 {
        self.done.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Найдено файлов во время обхода (для сетевых папок обход сам может идти минутами).
    pub fn discovered(&self) -> u64 {
        self.discovered.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Сколько файлов взято из прежнего индекса без повторного чтения.
    pub fn reused(&self) -> u64 {
        self.reused.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Увеличивает счётчик найденных файлов на 1.
    pub fn bump_discovered(&self) {
        self.discovered
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Устанавливает общее число файлов и сбрасывает счётчики прохода.
    pub fn set_total_and_reset(&self, total: u64) {
        self.total
            .store(total, std::sync::atomic::Ordering::Relaxed);
        self.done.store(0, std::sync::atomic::Ordering::Relaxed);
        self.reused.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Восстанавливает прогресс после resume с чекпоинта: уже пройденный
    /// префикс списка считается обработанным без повторного чтения файлов.
    pub fn set_initial_done(&self, done: u64, reused: u64) {
        self.done.store(done, std::sync::atomic::Ordering::Relaxed);
        self.reused
            .store(reused, std::sync::atomic::Ordering::Relaxed);
    }

    /// Увеличивает счётчик обработанных файлов на 1.
    pub fn bump_done(&self) {
        self.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Увеличивает счётчик переиспользованных файлов на 1.
    pub fn bump_reused(&self) {
        self.reused
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Запоминает файл, который разбирается сейчас (для диагностики «зависаний»).
    pub fn set_current(&self, path: &std::path::Path) {
        self.current.store(Some(std::sync::Arc::new(
            path.to_string_lossy().into_owned(),
        )));
    }

    /// Файл в работе, если он известен.
    pub fn current(&self) -> Option<String> {
        self.current
            .load_full()
            .map(|s| (*s).clone())
            .filter(|s| !s.is_empty())
    }

    /// Доля выполнения 0.0..=1.0 (`None`, пока неизвестно общее число).
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total();
        if total == 0 {
            return None;
        }
        Some((self.done() as f32 / total as f32).clamp(0.0, 1.0))
    }
}

/// Сканирует корни и возвращает документы в детерминированном порядке (по пути).
pub fn scan(config: &ScanConfig) -> ScanReport {
    scan_incremental(config, &[])
}

/// Инкрементальное сканирование: неизменённые файлы (по mtime+size) переиспользуются
/// из `previous` без перечитывания содержимого.
pub fn scan_incremental(config: &ScanConfig, previous: &[Document]) -> ScanReport {
    scan_incremental_with_progress(config, previous, &ScanProgress::default())
}

/// Как [`scan_incremental`], но с отчётом о прогрессе в `progress`.
pub fn scan_incremental_with_progress(
    config: &ScanConfig,
    previous: &[Document],
    progress: &ScanProgress,
) -> ScanReport {
    scan_incremental_controlled(config, previous, progress, None)
}

/// Результат обхода каталогов: файлы-кандидаты после отсева по расширениям.
#[derive(Debug, Default)]
pub struct CrawlReport {
    pub files: Vec<PathBuf>,
    pub skipped_by_extension: u64,
    pub documents_capped: bool,
    pub cancelled: bool,
}

/// Обходит корни и возвращает кандидатов (без разбора содержимого).
///
/// Список можно сохранить (`storage::save_scan_list`) и разбирать частями в нескольких
/// сеансах: обход большого сетевого дерева занимает десятки минут.
pub fn crawl_candidates(
    config: &ScanConfig,
    progress: &ScanProgress,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> CrawlReport {
    let crawl_opts = crawl::CrawlOptions {
        skip_dirs: config.skip_dirs.clone(),
    };
    // Лимит документов: иначе индекс миллионов файлов исчерпывает память (постинги).
    // Обход ограничиваем на лету, чтобы не держать миллионы путей.
    let max_documents = default_max_documents();
    let bump = || progress.bump_discovered();
    let (files, walk_truncated, walk_cancelled) = crawl::collect_files_controlled(
        &config.roots,
        &crawl_opts,
        max_documents,
        Some(&bump),
        cancel,
    );
    if walk_cancelled {
        return CrawlReport {
            cancelled: true,
            ..CrawlReport::default()
        };
    }
    let mut skipped_by_extension = 0u64;
    let mut candidates: Vec<PathBuf> = Vec::new();
    for path in files {
        let name = file_name(&path);
        if classify::classify(&name, &config.skip_extensions) == classify::Kind::Skip {
            skipped_by_extension += 1;
        } else {
            candidates.push(path);
        }
    }
    // Лимит документов сработал ещё на обходе, или после отсева по расширениям.
    let documents_capped = walk_truncated || candidates.len() > max_documents;
    if candidates.len() > max_documents {
        candidates.truncate(max_documents);
    }
    progress.total.store(
        candidates.len() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    CrawlReport {
        files: candidates,
        skipped_by_extension,
        documents_capped,
        cancelled: false,
    }
}

/// Разбирает список файлов-кандидатов; `hook` получает документы каждой порции
/// (например, чтобы сохранять промежуточный результат), `false` из него — остановка.
pub fn parse_candidates(
    config: &ScanConfig,
    files: Vec<PathBuf>,
    previous: &[Document],
    progress: &ScanProgress,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut hook: Option<DocumentHook<'_>>,
) -> ScanReport {
    let cache: HashMap<&str, &Document> = previous.iter().map(|d| (d.path.as_str(), d)).collect();
    let candidates = files;
    progress.total.store(
        candidates.len() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    progress.done.store(0, std::sync::atomic::Ordering::Relaxed);
    progress
        .reused
        .store(0, std::sync::atomic::Ordering::Relaxed);

    // Бюджет текста: не даём индексу всего диска съесть всю память.
    let budget = ContentBudget::new(default_content_budget());

    let mut documents = Vec::with_capacity(candidates.len());
    let mut errors = 0u64;
    let mut reused = 0u64;
    let mut error_samples: Vec<(String, String)> = Vec::new();
    crate::mem::debug(&format!("перед разбором: {} кандидатов", candidates.len()));
    // Парсим в отдельном пуле с ограниченным числом потоков: каждый поток держит
    // разобранный файл в памяти, и 16 потоков на больших PDF дают гигабайтные пики.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(parse_threads())
        .build()
        .ok();
    // Не больше нескольких «тяжёлых» (крупных) файлов одновременно — иначе пики
    // памяти в гигабайты (разбор DWG 15 МБ ≈ 460 МБ). Но и не два на 12 ядрах:
    // это простой большинства ядер на папках с крупными чертежами.
    let heavy_gate = HeavyGate::new(heavy_limit());

    // Обрабатываем чанками: не держим одновременно результаты и документы для всего
    // диска (на C:\ это сотни тысяч файлов и гигабайты памяти).
    const CHUNK: usize = 512;
    let mut cancelled = false;
    for (chunk_index, chunk) in candidates.chunks(CHUNK).enumerate() {
        if cancel
            .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(false)
        {
            cancelled = true;
            break;
        }
        let base = chunk_index * CHUNK;
        let chunk_start = documents.len();
        let parse_chunk = || -> Vec<io::Result<Vec<(Document, bool)>>> {
            chunk
                .par_iter()
                .enumerate()
                .map(|(offset, path)| {
                    // Отмена проверяется и внутри чанка: один чанк — 512 файлов,
                    // и без этого пауза «по активности» ждала бы его конца минутами.
                    if cancel
                        .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                        .unwrap_or(false)
                    {
                        progress
                            .done
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return Ok(Vec::new());
                    }
                    let _heavy = if std::fs::metadata(path)
                        .map(|m| m.len() > HEAVY_FILE_BYTES)
                        .unwrap_or(false)
                    {
                        Some(heavy_gate.acquire())
                    } else {
                        None
                    };
                    let result = guarded(|| {
                        progress.set_current(path);
                        build_documents_cached(
                            (base + offset) as DocId,
                            path,
                            &config.skip_extensions,
                            &cache,
                            &budget,
                            cancel,
                        )
                    });
                    progress
                        .done
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    result
                })
                .collect()
        };
        let results = match &pool {
            Some(pool) => pool.install(parse_chunk),
            None => parse_chunk(),
        };
        for (offset, r) in results.into_iter().enumerate() {
            match r {
                Ok(found) => {
                    for (doc, was_reused) in found {
                        if was_reused {
                            reused += 1;
                            progress
                                .reused
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        documents.push(doc);
                    }
                }
                Err(e) => {
                    errors += 1;
                    if error_samples.len() < 10 {
                        let path = candidates
                            .get(base + offset)
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "<unknown>".into());
                        error_samples.push((path, e.to_string()));
                    }
                }
            }
        }
        // Промежуточный результат этой порции — наружу (периодическое сохранение).
        if let Some(callback) = hook.as_mut()
            && !documents[chunk_start..].is_empty()
            && !callback(&documents[chunk_start..])
        {
            cancelled = true;
            break;
        }
        if chunk_index % 64 == 0 {
            crate::mem::debug(&format!(
                "чанк {} (файлов {}/{}), документов {}",
                chunk_index,
                base + chunk.len(),
                candidates.len(),
                documents.len()
            ));
        }
    }
    // Идентификаторы — по порядку в итоговом списке (zip раскрывается в несколько docs).
    for (id, doc) in documents.iter_mut().enumerate() {
        doc.id = id as DocId;
    }

    let content_budget_exhausted = budget.remaining() == 0;
    let files_found = candidates.len() as u64;
    ScanReport {
        documents,
        skipped_by_extension: 0,
        errors,
        files_found,
        reused,
        error_samples,
        content_budget_exhausted,
        documents_capped: false,
        cancelled,
    }
}

/// Сканирование с возможностью отмены (например, долгий обход сетевой папки).
///
/// При отмене возвращается частичный результат (`cancelled = true`), который можно
/// сохранить: уже найденные документы не теряются.
pub fn scan_incremental_controlled(
    config: &ScanConfig,
    previous: &[Document],
    progress: &ScanProgress,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> ScanReport {
    let crawl = crawl_candidates(config, progress, cancel);
    if crawl.cancelled {
        return ScanReport {
            cancelled: true,
            files_found: progress.discovered(),
            ..ScanReport::default()
        };
    }
    let skipped_by_extension = crawl.skipped_by_extension;
    let mut report = parse_candidates(config, crawl.files, previous, progress, cancel, None);
    report.files_found = report.files_found.saturating_add(skipped_by_extension);
    report.skipped_by_extension = skipped_by_extension;
    report.documents_capped = crawl.documents_capped;
    report
}

/// Как [`scan_incremental_controlled`], но по готовому списку файлов (обход уже сделан)
/// и с приёмником порций документов: позволяет сохранять прогресс по ходу разбора.
pub fn scan_incremental_list(
    config: &ScanConfig,
    files: Vec<PathBuf>,
    previous: &[Document],
    progress: &ScanProgress,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    hook: DocumentHook<'_>,
) -> ScanReport {
    parse_candidates(config, files, previous, progress, cancel, Some(hook))
}

/// Результат потоковой проверки одного файла.
pub enum StreamFile {
    /// Файл не менялся (mtime/size совпали) — его содержимое уже в индексе.
    Unchanged(u64),
    /// Файл новый или изменённый — разобран заново. `container` заполнен для
    /// архивов/`.mbox`: их внутренние документы лежат в `docs_meta` под ключами
    /// `path!entry` / `path#N`, поэтому сам контейнер учитывается отдельно.
    Parsed {
        docs: Vec<Document>,
        container: Option<crate::storage::ContainerInfo>,
    },
}

/// Потоковая проверка/разбор одного файла: неизменённые файлы пропускаются по
/// mtime+size из `prev` (метаданные без содержимого), поэтому в памяти не
/// накапливаются тексты миллионов документов. Контейнеры (zip/mbox) проверяются
/// по `containers` — их внутренние документы не совпадают с путём архива.
///
/// Разбор защищён `guarded` (паника парсера превращается в ошибку файла, а не
/// обрывает весь проход) и, если передан `limiter`, ограничен по числу
/// одновременно разбираемых крупных файлов.
pub fn stream_file(
    path: &Path,
    id: DocId,
    skip_extensions: &[String],
    prev: &crate::storage::DocInfoMap,
    containers: &crate::storage::ContainerMap,
    budget: &ContentBudget,
    limiter: Option<&HeavyLimiter>,
) -> io::Result<StreamFile> {
    stream_file_controlled(
        path,
        id,
        skip_extensions,
        prev,
        containers,
        budget,
        limiter,
        None,
    )
}

/// Как [`stream_file`], но с проверкой отмены (в том числе во время разбора
/// PST/OST в воркере — процесс убивается, если пользователь поставил паузу).
#[allow(clippy::too_many_arguments)]
pub fn stream_file_controlled(
    path: &Path,
    id: DocId,
    skip_extensions: &[String],
    prev: &crate::storage::DocInfoMap,
    containers: &crate::storage::ContainerMap,
    budget: &ContentBudget,
    limiter: Option<&HeavyLimiter>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<StreamFile> {
    let meta = fs::metadata(path)?;
    let size = meta.len();
    let mtime = mtime_ms(&meta);
    let key = path.to_string_lossy();
    let name = file_name(path);
    let kind = classify::classify(&name, skip_extensions);
    let is_container = matches!(
        kind,
        classify::Kind::Zip | classify::Kind::Mbox | classify::Kind::Pst | classify::Kind::Ost
    );
    if is_container {
        if let Some(info) = containers.get(key.as_ref())
            && info.mtime_ms == mtime
            && info.size == size
        {
            return Ok(StreamFile::Unchanged(0));
        }
    } else if let Some(old) = prev.get(key.as_ref())
        && old.mtime_ms == mtime
        && old.size == size
    {
        return Ok(StreamFile::Unchanged(old.hash));
    }
    let heavy = size > HEAVY_FILE_BYTES;
    let parse = || {
        guarded(|| {
            let cache: HashMap<&str, &Document> = HashMap::new();
            build_documents_with_meta(
                id,
                path,
                skip_extensions,
                &cache,
                budget,
                size,
                mtime,
                cancel,
            )
        })
    };
    let docs = match limiter {
        Some(limiter) => limiter.run(heavy, parse),
        None => parse(),
    }?;
    // Транзиентная ошибка/пустой разбор не должен затирать ранее извлечённый
    // текст: для непустого файла с прежним непустым содержимым в индексе
    // возвращаем Unchanged (старый документ остаётся, следующий проход повторит
    // разбор, т.к. mtime/size в docs_meta не обновлены). Для архивов/`.mbox`
    // судим по существующей записи контейнера.
    let parsed_empty = docs.iter().all(|(doc, _)| doc.content.trim().is_empty());
    if parsed_empty && size > 0 {
        if is_container {
            if containers.contains_key(key.as_ref()) {
                return Ok(StreamFile::Unchanged(0));
            }
        } else if kind_wants_text(&kind)
            && let Some(old) = prev.get(key.as_ref())
            && old.hash != 0
        {
            return Ok(StreamFile::Unchanged(old.hash));
        }
    }
    let container = is_container.then_some(crate::storage::ContainerInfo {
        mtime_ms: mtime,
        size,
    });
    Ok(StreamFile::Parsed {
        docs: docs.into_iter().map(|(doc, _)| doc).collect(),
        container,
    })
}

#[cfg(test)]
mod tests;
