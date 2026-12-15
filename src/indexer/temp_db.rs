//! Временные базы браузеров/почты: приватный каталог, уникальные имена, RAII-очистка.
//!
//! Снимки истории, закладок и gloda — это личные данные. Держим их не в общем
//! `%TEMP%`, а в подкаталоге индекса (пользовательский профиль), с уникальным именем
//! и удалением при выходе из области видимости, включая `-wal`/`-shm`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Возраст, после которого копия в `tmp` считается осиротевшей (сутки).
const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Чистит `tmp` один раз за процесс: чужие живые копии моложе суток не трогаем.
fn sweep_stale_once(root: &Path) {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    sweep_stale(root);
}

/// Удаляет в `root` файлы старше [`STALE_AFTER`] (ошибки игнорируются).
fn sweep_stale(root: &Path) {
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .unwrap_or_default();
        if age >= STALE_AFTER {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Временная копия БД; удаляется вместе с `-wal`/`-shm` при `Drop`.
pub struct TempDb {
    path: PathBuf,
}

impl TempDb {
    /// Создаёт путь для копии в каталоге `<индекс>/tmp`.
    pub fn new(tag: &str) -> std::io::Result<Self> {
        let root = crate::storage::index_dir().join("tmp");
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Каталог только для владельца (на Unix; на Windows права наследуются).
            let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
        }
        // Осиротевшие копии от жёстких падений (kill -9/BSOD) — чувствительные данные;
        // вычищаем один раз за процесс (P2-2 из docs/architecture-review-3.md).
        sweep_stale_once(&root);

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tag: String = tag
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let name = format!("{tag}_{}_{nanos}_{seq}.db", std::process::id());
        Ok(Self {
            path: root.join(name),
        })
    }

    /// Путь, по которому нужно создавать копию.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn sidecar(&self, suffix: &str) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.sidecar("-wal"));
        let _ = std::fs::remove_file(self.sidecar("-shm"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_db_is_unique_and_cleaned_up() {
        let a = TempDb::new("unit").unwrap();
        let b = TempDb::new("unit").unwrap();
        assert_ne!(a.path(), b.path(), "имена должны быть уникальны");
        assert!(
            a.path()
                .starts_with(crate::storage::index_dir().join("tmp"))
        );
        std::fs::write(a.path(), b"data").unwrap();
        std::fs::write(a.sidecar("-wal"), b"wal").unwrap();
        let path = a.path().to_path_buf();
        drop(a);
        assert!(!path.exists(), "основной файл не удалён");
        assert!(!path.with_extension("db-wal").exists());
    }

    #[test]
    fn stale_temp_files_are_swept() {
        let root = crate::storage::index_dir().join("tmp");
        std::fs::create_dir_all(&root).unwrap();
        let old = root.join("old_stale.db");
        let fresh = root.join("fresh_live.db");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&fresh, b"new").unwrap();
        // Сдвигаем mtime старого файла за порог (сутки+).
        let old_time = std::time::SystemTime::now()
            .checked_sub(STALE_AFTER + std::time::Duration::from_secs(3600))
            .unwrap();
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(old_time).unwrap();
        drop(file);
        sweep_stale(&root);
        assert!(!old.exists(), "старый файл должен быть удалён");
        assert!(fresh.exists(), "свежий файл трогать нельзя");
        let _ = std::fs::remove_file(&fresh);
    }
}
