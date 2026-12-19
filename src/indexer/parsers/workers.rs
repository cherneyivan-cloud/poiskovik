//! Пул тяжёлых парсеров DWG/PDF: дочерние процессы, таймауты, idle-TTL.
//!
//! Вынесено из `indexer/parsers.rs`: протокол `--extract-worker`,
//! `--extract-dwg-worker`, `WorkerKind`, `ParserPool`/`PooledParser`.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerKind {
    Dwg,
    Pdf,
}

impl WorkerKind {
    pub(super) fn tag(self) -> u8 {
        match self {
            WorkerKind::Dwg => 1,
            WorkerKind::Pdf => 2,
        }
    }

    pub(super) fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(WorkerKind::Dwg),
            2 => Some(WorkerKind::Pdf),
            _ => None,
        }
    }

    pub(super) fn log_name(self) -> &'static str {
        match self {
            WorkerKind::Dwg => "dwg",
            WorkerKind::Pdf => "pdf",
        }
    }

    pub(super) fn timeout_env(self) -> &'static str {
        match self {
            WorkerKind::Dwg => "GDESKTOP_DWG_TIMEOUT_SECS",
            WorkerKind::Pdf => "GDESKTOP_PDF_TIMEOUT_SECS",
        }
    }

    pub(super) fn parse_inline(self, path: &Path, size: u64) -> Extracted {
        match self {
            WorkerKind::Dwg => read_dwg_inline(path, size),
            WorkerKind::Pdf => read_pdf_inline(path, size),
        }
    }
}

/// Запускает разбор тяжёлого файла (DWG/PDF) в постоянном воркере
/// (`--extract-worker`) с таймаутом на файл.
///
/// `None` — не удалось запустить процесс (тогда разбираем на месте),
/// `Some(пусто)` — файл пропущен (таймаут/сбой), повторно не пробуем.
pub(super) fn read_isolated(kind: WorkerKind, path: &Path) -> Option<Extracted> {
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

pub(super) fn worker_loop(legacy: bool, default_kind: WorkerKind) {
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
pub(super) struct ParserWorker {
    pub(super) child: std::process::Child,
    pub(super) stdin: std::process::ChildStdin,
    pub(super) rx: std::sync::mpsc::Receiver<Result<(String, Option<String>), String>>,
}

/// Исполняемый файл для воркера тяжёлых парсеров. По умолчанию — только
/// `poiskovik`/`poiskovik` (тестовые и примерные бинарники не реализуют
/// `--extract-worker`, для них разбор идёт на месте); можно явно задать
/// `GDESKTOP_WORKER_EXE`.
pub(super) fn worker_exe() -> Option<std::path::PathBuf> {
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
    pub(super) fn spawn() -> Option<Self> {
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
                // Воркер пишет байты String (валидный UTF-8): переносим буфер
                // без второй полной копии текста на больших PDF/DWG.
                let content = String::from_utf8(buf)
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                if tx.send(Ok((content, title))).is_err() {
                    break;
                }
            }
        });
        Some(Self { child, stdin, rx })
    }

    pub(super) fn extract(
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
pub(super) struct ParserPool {
    /// Свободные воркеры и время их последнего использования.
    idle: Vec<(ParserWorker, std::time::Instant)>,
    total: usize,
    limit: usize,
}

/// Простаивающий воркер (`poiskovik.exe --extract-worker`) завершается через
/// этот интервал, чтобы после индексации не оставались лишние копии процесса.
pub(super) const PARSER_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
pub(super) const PARSER_REAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) static PARSER_POOL: std::sync::OnceLock<(
    std::sync::Mutex<ParserPool>,
    std::sync::Condvar,
)> = std::sync::OnceLock::new();
pub(super) static PARSER_REAPER: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Делит свободных воркеров на оставшихся и простаивающих дольше `ttl`.
pub(super) fn split_idle_workers(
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

pub(super) fn parser_pool() -> &'static (std::sync::Mutex<ParserPool>, std::sync::Condvar) {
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
pub(super) struct PooledParser {
    worker: Option<ParserWorker>,
    healthy: bool,
}

impl PooledParser {
    pub(super) fn acquire() -> Option<Self> {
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
pub(super) fn log_parser_skip(kind: WorkerKind, message: &str) {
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
