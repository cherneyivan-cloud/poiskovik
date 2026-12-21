//! Обработчики CLI-команд: импорт истории/закладок/кэша/почты, настройки,
//! автозапуск и фоновый `watch`.

use super::*;

pub(super) fn load_tb_messages(
    db: Option<&str>,
    profile: Option<&str>,
    limit: usize,
) -> Result<(Vec<indexer::thunderbird::GlodaMessage>, String), String> {
    if let Some(profile) = profile {
        let profile = std::path::PathBuf::from(profile);
        let messages = indexer::thunderbird::read_profile_messages(&profile, limit)?;
        return Ok((messages, profile.display().to_string()));
    }
    if let Some(db) = db {
        let db = std::path::PathBuf::from(db);
        let messages = indexer::thunderbird::read_gloda(&db, limit)?;
        return Ok((messages, db.display().to_string()));
    }
    if let Some(db) = indexer::thunderbird::default_gloda_paths()
        .into_iter()
        .find(|p| p.exists())
    {
        let messages = indexer::thunderbird::read_gloda(&db, limit)?;
        return Ok((messages, db.display().to_string()));
    }
    if let Some(profile) = indexer::thunderbird::default_profile_dirs()
        .into_iter()
        .find(|p| p.is_dir())
    {
        let messages = indexer::thunderbird::read_profile_messages(&profile, limit)?;
        return Ok((messages, profile.display().to_string()));
    }
    Err("Профиль Thunderbird не найден (ни global-messages-db.sqlite, ни mbox-папок).".into())
}

/// Показывает и/или импортирует почту Thunderbird: gloda-база или mbox-папки профиля.
pub(super) fn run_tb(
    db: Option<&str>,
    profile: Option<&str>,
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let (messages, source) = match load_tb_messages(db, profile, limit) {
        Ok(found) => found,
        Err(e) => {
            println!("{e}");
            return Ok(());
        }
    };
    if messages.is_empty() {
        println!("В '{source}' нет писем с текстом.");
        return Ok(());
    }
    if json {
        let array: Vec<serde_json::Value> = messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "subject": m.subject,
                    "from": m.from,
                    "to": m.to,
                    "body": m.body,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Прочитано писем: {} ({source})", messages.len());
        for m in messages.iter().take(5) {
            println!("  {}", truncate_chars(&m.subject, 70));
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        docs.retain(|d| !d.path.starts_with("tb://"));
        let base_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for (offset, m) in messages.iter().enumerate() {
            docs.push(Document {
                id: base_id + offset as u64,
                path: format!("tb://{source}#{offset}"),
                file_name: if m.subject.trim().is_empty() {
                    "message".into()
                } else {
                    truncate_chars(&m.subject, 80)
                },
                category: Category::Email,
                size: m.body.len() as u64,
                mtime_ms: 0,
                title: if m.subject.trim().is_empty() {
                    None
                } else {
                    Some(m.subject.clone())
                },
                content: format!("subject: {}\n{}\n{}", m.subject, m.from, m.body),
                email: Some(Box::new(poiskovik::core::EmailMeta {
                    subject: m.subject.clone(),
                    from: m.from.clone(),
                    to: m.to.clone(),
                    ..Default::default()
                })),
            });
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            messages.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и/или импортирует почту Outlook из PST/OST.
pub(super) fn run_pst(
    file: &str,
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let messages = match indexer::pst::read_pst(std::path::Path::new(file), limit) {
        Ok(messages) => messages,
        Err(e) => {
            println!("{e}");
            println!("Подсказка: закройте Outlook (он держит PST эксклюзивно) и повторите.");
            return Ok(());
        }
    };
    if messages.is_empty() {
        // Диагностика: контейнер открылся, но писем с текстом нет (пустой PST,
        // только контакты/календарь либо нестандартные элементы).
        match indexer::pst::describe_pst(std::path::Path::new(file)) {
            Ok(info) => println!(
                "В '{file}' нет писем с текстом (контейнер: {}, элементов: {}{}).",
                info.format,
                info.entries,
                info.display_name
                    .as_deref()
                    .map(|n| format!(", имя: {n}"))
                    .unwrap_or_default()
            ),
            Err(_) => println!("В '{file}' нет писем с текстом."),
        }
        return Ok(());
    }
    if json {
        let array: Vec<serde_json::Value> = messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "subject": m.subject,
                    "from": m.from,
                    "to": m.to,
                    "cc": m.cc,
                    "date": m.date,
                    "body": m.body,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Прочитано писем: {}", messages.len());
        for m in messages.iter().take(5) {
            println!(
                "  {} — {}",
                truncate_chars(&m.subject, 60),
                truncate_chars(&m.from, 50)
            );
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        docs.retain(|d| !d.path.starts_with("pst://"));
        let base_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for (offset, m) in messages.iter().enumerate() {
            let content = format!(
                "from: {}\nto: {}\ncc: {}\nsubject: {}\n{}",
                m.from, m.to, m.cc, m.subject, m.body
            );
            docs.push(Document {
                id: base_id + offset as u64,
                path: format!("pst://{file}#{offset}"),
                file_name: if m.subject.trim().is_empty() {
                    "message".to_string()
                } else {
                    truncate_chars(&m.subject, 80)
                },
                category: Category::Email,
                size: m.body.len() as u64,
                mtime_ms: 0,
                title: if m.subject.trim().is_empty() {
                    None
                } else {
                    Some(m.subject.clone())
                },
                content,
                email: Some(Box::new(poiskovik::core::EmailMeta {
                    from: m.from.clone(),
                    to: m.to.clone(),
                    cc: m.cc.clone(),
                    bcc: String::new(),
                    subject: m.subject.clone(),
                })),
            });
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            messages.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и/или импортирует закладки браузеров в индекс.
pub(super) fn run_bookmarks(
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let entries = indexer::bookmarks::collect_bookmarks(limit);
    if json {
        let array: Vec<serde_json::Value> = entries
            .iter()
            .map(|b| {
                serde_json::json!({
                    "title": b.title,
                    "url": b.url,
                    "folder": b.folder,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Найдено закладок: {}", entries.len());
        for b in entries.iter().take(5) {
            let folder = if b.folder.is_empty() {
                String::new()
            } else {
                format!(" [{}]", b.folder)
            };
            println!("  {}{folder} — {}", truncate_chars(&b.title, 60), b.url);
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        let mut next_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for b in entries.iter() {
            let content = if b.folder.is_empty() {
                format!("{} {}", b.title, b.url)
            } else {
                format!("{} {} {}", b.folder, b.title, b.url)
            };
            upsert_web(
                &mut docs,
                &mut next_id,
                &b.url,
                Some(b.title.clone()),
                content,
                0,
            );
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            entries.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и сохраняет настройки (папки для индексирования).
pub(super) fn run_settings(
    paths: &[String],
    show: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let settings = storage::load_settings(dir);
    let existing = storage::dedupe_roots(&settings.roots);
    if !show && paths.is_empty() {
        // без аргументов — показываем
        println!("Папки для индексирования:");
        if existing.is_empty() {
            println!("  (не заданы; выполните poiskovik-cli settings C:\\путь)");
        }
        for root in &existing {
            println!("  {root}");
        }
        return Ok(());
    }
    if !show {
        let cleaned: Vec<String> = storage::dedupe_roots(paths);
        storage::save_settings(
            dir,
            &storage::Settings {
                roots: cleaned.clone(),
                ..storage::Settings::default()
            },
        )?;
        println!("Настройки сохранены ({} папок):", cleaned.len());
        for root in &cleaned {
            println!("  {root}");
        }
        println!("Проиндексируйте их: poiskovik-cli index");
        return Ok(());
    }
    println!("Папки для индексирования:");
    if existing.is_empty() {
        println!("  (не заданы; выполните poiskovik-cli settings C:\\путь)");
    }
    for root in &existing {
        println!("  {root}");
    }
    Ok(())
}

/// Показывает и/или импортирует страницы из blockfile-кэша браузеров.
pub(super) fn run_cache(
    dir_arg: Option<&str>,
    limit: usize,
    assets: bool,
    import: bool,
    json: bool,
    index_dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut dirs: Vec<std::path::PathBuf> = match dir_arg {
        Some(d) => vec![std::path::PathBuf::from(d)],
        None => indexer::browser_cache::default_cache_dirs()
            .into_iter()
            .filter(|p| p.exists())
            .collect(),
    };
    if dirs.is_empty() {
        println!(
            "Кэш браузеров не найден. Укажите каталог: poiskovik-cli cache --dir <...\\Cache_Data>."
        );
        return Ok(());
    }
    let mut pages: Vec<indexer::browser_cache::CachedPage> = Vec::new();
    for path in dirs.drain(..) {
        match indexer::browser_cache::read_blockfile_cache_with(&path, limit, assets) {
            Ok(found) => {
                println!("{}: страниц {}", path.display(), found.len());
                pages.extend(found);
            }
            Err(e) => println!("{}: {e}", path.display()),
        }
    }
    // Один URL может встретиться в нескольких кэшах — оставляем самое длинное тело.
    let mut by_url: std::collections::HashMap<String, indexer::browser_cache::CachedPage> =
        std::collections::HashMap::new();
    for page in pages {
        match by_url.get(&page.url) {
            Some(existing) if existing.body.len() >= page.body.len() => {}
            _ => {
                by_url.insert(page.url.clone(), page);
            }
        }
    }
    let mut pages: Vec<_> = by_url.into_values().collect();
    pages.sort_by(|a, b| a.url.cmp(&b.url));
    if pages.is_empty() {
        println!("Текстовых страниц в кэше нет (возможно, кэш уже очищен или занят браузером).");
        return Ok(());
    }
    if json {
        let array: Vec<serde_json::Value> = pages
            .iter()
            .map(|p| {
                serde_json::json!({
                    "url": p.url,
                    "content_type": p.content_type,
                    "body": truncate_chars(&p.body, 500),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Прочитано страниц: {}", pages.len());
        for p in pages.iter().take(5) {
            let body: String = p.body.chars().take(60).collect();
            println!(
                "  {} [{}] {}",
                truncate_chars(&p.url, 80),
                p.content_type,
                body
            );
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(index_dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(index_dir)?;
        let mut base_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        let mut updated = 0usize;
        let mut added = 0usize;
        for page in &pages {
            let is_html = page.content_type.contains("html");
            let content = if is_html {
                indexer::parsers::html_to_text(&page.body)
            } else {
                page.body.clone()
            };
            let title = if is_html {
                indexer::parsers::extract_title(&page.body)
            } else {
                None
            };
            if let Some(doc) = docs.iter_mut().find(|d| d.path == page.url) {
                if !content.is_empty() {
                    doc.content = content;
                    if doc.title.is_none() {
                        doc.title = title;
                    }
                    updated += 1;
                }
            } else {
                docs.push(Document {
                    id: base_id,
                    path: page.url.clone(),
                    file_name: truncate_chars(&page.url, 120),
                    category: Category::Web,
                    size: page.body.len() as u64,
                    mtime_ms: 0,
                    title,
                    content,
                    email: None,
                });
                base_id += 1;
                added += 1;
            }
        }
        storage::save(index_dir, &docs)?;
        println!(
            "Импортировано в индекс: добавлено {added}, обновлено {updated} (всего документов: {}).",
            docs.len()
        );
    }
    Ok(())
}

/// Показывает и/или импортирует веб-историю браузеров в индекс.
pub(super) fn run_history(
    limit: usize,
    import: bool,
    json: bool,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let entries = indexer::history::collect_history(limit);
    if json {
        let array: Vec<serde_json::Value> = entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "title": e.title,
                    "url": e.url,
                    "mtime_ms": e.mtime_ms,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&array)?);
    } else {
        println!("Найдено записей истории: {}", entries.len());
        for e in entries.iter().take(5) {
            let title = truncate_chars(&e.title, 60);
            println!("  {title} — {}", e.url);
        }
    }
    if import {
        let _lock = storage::IndexLock::try_acquire(dir)?
            .ok_or("индекс занят другим процессом (watch или GUI)")?;
        let mut docs = storage::load_for_update(dir)?;
        let mut next_id = docs.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        for e in entries.iter() {
            upsert_web(
                &mut docs,
                &mut next_id,
                &e.url,
                Some(e.title.clone()),
                format!("{} {}", e.title, e.url),
                e.mtime_ms,
            );
        }
        storage::save(dir, &docs)?;
        println!(
            "Импортировано в индекс: {} (всего документов: {})",
            entries.len(),
            docs.len()
        );
    }
    Ok(())
}

/// Управление автозапуском при входе (Windows: `HKCU\...\CurrentVersion\Run`).
/// Этап V1 плана снижения размера кеша: бэкап легаси-файлов, перепаковка
/// `docs_meta` в сжатый GDDMETA2, удаление устаревших служебных файлов и GC
/// сиротских сегментов Tantivy. Индекс должен быть не занят другим процессом.
pub(super) fn run_compact_meta(
    dir: &std::path::Path,
    backup_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let rep = storage::compact_meta(dir, std::path::Path::new(backup_dir))?;
    println!(
        "Метаданные скомпактизированы: {} документов; {:.2} МиБ -> {:.2} МиБ; бэкап: {}",
        rep.documents,
        rep.bytes_before as f64 / (1024.0 * 1024.0),
        rep.bytes_after as f64 / (1024.0 * 1024.0),
        rep.backup_dir.display()
    );
    Ok(())
}

pub(super) fn run_optimize(
    dir: &std::path::Path,
    backup_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let backup = std::path::PathBuf::from(backup_dir);
    match storage::optimize_cache(dir, &backup) {
        Ok(rep) => {
            println!(
                "Оптимизация кеша: {} документов в docs_meta; {:.2} МиБ -> {:.2} МиБ",
                rep.docs_meta_docs,
                rep.total_before as f64 / (1024.0 * 1024.0),
                rep.total_after as f64 / (1024.0 * 1024.0)
            );
            if rep.migrated_scan_files > 0 {
                println!(
                    "Список обхода сжат в scan_candidates.bin: {} файл(ов)",
                    rep.migrated_scan_files
                );
            }
            println!("Бэкап: {}", rep.backup_dir.display());
            if !rep.backed_up.is_empty() {
                println!("Скопировано в бэкап: {} файл(ов)", rep.backed_up.len());
            }
            if !rep.removed_legacy.is_empty() {
                println!(
                    "Удалено из активного индекса: {}",
                    rep.removed_legacy.join(", ")
                );
            }
            if rep.tantivy_gc {
                println!("GC сиротских сегментов Tantivy выполнен");
            }
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// Этап V2: сборка кандидата схемы v2 из старого docstore + docs_meta.
pub(super) fn run_prepare_v2(
    dir: &std::path::Path,
    next_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    match storage::build_v2_candidate(dir, std::path::Path::new(next_dir)) {
        Ok(rep) => {
            println!(
                "Кандидат v2 готов: {} документов (исходно {}); {} -> {} сегментов; батчей {}; {:.2} МиБ -> {:.2} МиБ",
                rep.documents,
                rep.source_documents,
                rep.segments_before,
                rep.segments_after,
                rep.batches,
                rep.bytes_before as f64 / (1024.0 * 1024.0),
                rep.bytes_after as f64 / (1024.0 * 1024.0)
            );
            if rep.resumed_from > 0 {
                println!("Продолжено с чекпоинта: {} документов", rep.resumed_from);
            }
            println!("Кандидат: {}", next_dir);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// Этап V2: атомарное переключение на кандидат с бэкапом старого индекса.
pub(super) fn run_promote_v2(
    dir: &std::path::Path,
    next_dir: &str,
    backup_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::promote_v2_candidate(
        dir,
        std::path::Path::new(next_dir),
        std::path::Path::new(backup_dir),
    )?;
    println!(
        "Индекс переключён на v2; бэкап старого индекса: {}",
        backup_dir
    );
    Ok(())
}

/// Этап V2: откат на бэкап старого индекса.
pub(super) fn run_rollback_v2(
    dir: &std::path::Path,
    backup_dir: &str,
    failed_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::rollback_v2_candidate(
        dir,
        std::path::Path::new(backup_dir),
        std::path::Path::new(failed_dir),
    )?;
    println!(
        "Выполнен откат на {}; откатываемый индекс сохранён в {}",
        backup_dir, failed_dir
    );
    Ok(())
}

/// Этап V3: сборка кандидата с дедупликацией контента.
pub(super) fn run_prepare_v3(
    dir: &std::path::Path,
    next_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    match storage::build_v3_candidate(dir, std::path::Path::new(next_dir)) {
        Ok(rep) => {
            println!(
                "Кандидат v3 готов: {} документов (исходно {}); {} -> {} сегментов; батчей {}; {:.2} МиБ -> {:.2} МиБ",
                rep.documents,
                rep.source_documents,
                rep.segments_before,
                rep.segments_after,
                rep.batches,
                rep.bytes_before as f64 / (1024.0 * 1024.0),
                rep.bytes_after as f64 / (1024.0 * 1024.0)
            );
            let dups = storage::load_dups(std::path::Path::new(next_dir));
            if !dups.is_empty() {
                let grouped: usize = dups.values().map(Vec::len).sum();
                println!("Групп дубликатов: {}, путей-копий: {}", dups.len(), grouped);
            }
            if rep.resumed_from > 0 {
                println!("Продолжено с чекпоинта: {} документов", rep.resumed_from);
            }
            println!("Кандидат: {}", next_dir);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn run_promote_v3(
    dir: &std::path::Path,
    next_dir: &str,
    backup_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::promote_v2_candidate(
        dir,
        std::path::Path::new(next_dir),
        std::path::Path::new(backup_dir),
    )?;
    println!(
        "Индекс переключён на v3; бэкап старого индекса: {}",
        backup_dir
    );
    Ok(())
}

pub(super) fn run_rollback_v3(
    dir: &std::path::Path,
    backup_dir: &str,
    failed_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::rollback_v2_candidate(
        dir,
        std::path::Path::new(backup_dir),
        std::path::Path::new(failed_dir),
    )?;
    println!(
        "Выполнен откат на {}; откатываемый индекс сохранён в {}",
        backup_dir, failed_dir
    );
    Ok(())
}

/// Этап V4: сборка кандидата V3 с zstd-сжатием docstore (A/B).
pub(super) fn run_prepare_v4(
    dir: &std::path::Path,
    next_dir: &str,
    zstd_level: i32,
    block_size: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    match storage::build_v4_candidate(dir, std::path::Path::new(next_dir), zstd_level, block_size) {
        Ok(rep) => {
            println!(
                "Кандидат v4 готов (zstd level {}, block {}): {} документов; {} -> {} сегментов; батчей {}; {:.2} МиБ -> {:.2} МиБ",
                zstd_level,
                block_size,
                rep.documents,
                rep.segments_before,
                rep.segments_after,
                rep.batches,
                rep.bytes_before as f64 / (1024.0 * 1024.0),
                rep.bytes_after as f64 / (1024.0 * 1024.0)
            );
            let dups = storage::load_dups(std::path::Path::new(next_dir));
            if !dups.is_empty() {
                let grouped: usize = dups.values().map(Vec::len).sum();
                println!("Групп дубликатов: {}, путей-копий: {}", dups.len(), grouped);
            }
            if rep.resumed_from > 0 {
                println!("Продолжено с чекпоинта: {} документов", rep.resumed_from);
            }
            println!("Кандидат: {}", next_dir);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn run_promote_v4(
    dir: &std::path::Path,
    next_dir: &str,
    backup_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::promote_v2_candidate(
        dir,
        std::path::Path::new(next_dir),
        std::path::Path::new(backup_dir),
    )?;
    println!(
        "Индекс переключён на v4; бэкап старого индекса: {}",
        backup_dir
    );
    Ok(())
}

pub(super) fn run_rollback_v4(
    dir: &std::path::Path,
    backup_dir: &str,
    failed_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::rollback_v2_candidate(
        dir,
        std::path::Path::new(backup_dir),
        std::path::Path::new(failed_dir),
    )?;
    println!(
        "Выполнен откат на {}; откатываемый индекс сохранён в {}",
        backup_dir, failed_dir
    );
    Ok(())
}

/// Этап V5: сборка кандидата с внешним content-addressed store.
pub(super) fn run_prepare_v5(
    dir: &std::path::Path,
    next_dir: &str,
    zstd_level: i32,
    block_size: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    match storage::build_v5_candidate(dir, std::path::Path::new(next_dir), zstd_level, block_size) {
        Ok(rep) => {
            println!(
                "Кандидат v5 готов (content store zstd, docstore zstd level {}, block {}): {} документов; {} -> {} сегментов; батчей {}; {:.2} МиБ -> {:.2} МиБ",
                zstd_level,
                block_size,
                rep.documents,
                rep.segments_before,
                rep.segments_after,
                rep.batches,
                rep.bytes_before as f64 / (1024.0 * 1024.0),
                rep.bytes_after as f64 / (1024.0 * 1024.0)
            );
            let store = storage::ContentStore::load(std::path::Path::new(next_dir));
            println!("Content store: {} уникальных текстов", store.len());
            let dups = storage::load_dups(std::path::Path::new(next_dir));
            if !dups.is_empty() {
                let grouped: usize = dups.values().map(Vec::len).sum();
                println!("Групп дубликатов: {}, путей-копий: {}", dups.len(), grouped);
            }
            if rep.resumed_from > 0 {
                println!("Продолжено с чекпоинта: {} документов", rep.resumed_from);
            }
            println!("Кандидат: {}", next_dir);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn run_promote_v5(
    dir: &std::path::Path,
    next_dir: &str,
    backup_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::promote_v2_candidate(
        dir,
        std::path::Path::new(next_dir),
        std::path::Path::new(backup_dir),
    )?;
    println!(
        "Индекс переключён на v5; бэкап старого индекса: {}",
        backup_dir
    );
    Ok(())
}

pub(super) fn run_rollback_v5(
    dir: &std::path::Path,
    backup_dir: &str,
    failed_dir: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    storage::rollback_v2_candidate(
        dir,
        std::path::Path::new(backup_dir),
        std::path::Path::new(failed_dir),
    )?;
    println!(
        "Выполнен откат на {}; откатываемый индекс сохранён в {}",
        backup_dir, failed_dir
    );
    Ok(())
}

pub(super) fn run_autostart(
    action: &str,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    match action {
        "on" => match poiskovik::autostart::enable() {
            Ok(()) => {
                let exe = poiskovik::autostart::launch_executable()?;
                println!("Автозапуск включён: {}", exe.display());
                let mut settings = storage::load_settings(dir);
                settings.autostart = true;
                let _ = storage::save_settings(dir, &settings);
            }
            Err(e) => println!("Не удалось включить автозапуск: {e}"),
        },
        "off" => match poiskovik::autostart::disable() {
            Ok(()) => {
                println!("Автозапуск выключен");
                let mut settings = storage::load_settings(dir);
                settings.autostart = false;
                let _ = storage::save_settings(dir, &settings);
            }
            Err(e) => println!("Не удалось выключить автозапуск: {e}"),
        },
        _ => match poiskovik::autostart::stored_command() {
            Ok(Some(command)) => println!("Автозапуск: включён ({command})"),
            Ok(None) => println!("Автозапуск: выключен"),
            Err(e) => println!("Автозапуск: неизвестно ({e})"),
        },
    }
    Ok(())
}

/// Обновляет веб-документ по URL, не затирая уже извлечённый текст (например, из
/// кэша страниц) и не удаляя записи других источников.
pub(super) fn upsert_web(
    docs: &mut Vec<Document>,
    next_id: &mut u64,
    url: &str,
    title: Option<String>,
    content: String,
    mtime_ms: i64,
) {
    let title = title.filter(|t| !t.trim().is_empty());
    if let Some(doc) = docs.iter_mut().find(|d| d.path == url) {
        if doc.title.is_none() {
            doc.title = title;
        }
        if doc.content.trim().is_empty() {
            doc.size = content.len() as u64;
            doc.content = content;
        }
        if doc.mtime_ms == 0 {
            doc.mtime_ms = mtime_ms;
        }
        return;
    }
    docs.push(Document {
        id: *next_id,
        path: url.to_string(),
        file_name: url.to_string(),
        category: Category::Web,
        size: content.len() as u64,
        mtime_ms,
        title,
        content,
        email: None,
    });
    *next_id += 1;
}

pub(super) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

fn readd_preserved_docs(documents: &mut Vec<Document>, preserved: Vec<Document>) {
    if preserved.is_empty() {
        return;
    }
    let existing: std::collections::HashSet<String> =
        documents.iter().map(|doc| doc.path.clone()).collect();
    let before = documents.len();
    documents.extend(
        preserved
            .into_iter()
            .filter(|doc| !existing.contains(&doc.path)),
    );
    if documents.len() != before {
        for (id, doc) in documents.iter_mut().enumerate() {
            doc.id = id as u64;
        }
    }
}

/// Следит за изменениями файлов и инкрементально обновляет индекс.
pub(super) fn run_watch(
    paths: &[String],
    dir: &std::path::Path,
    debounce: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    use notify::Watcher;

    let normalized = storage::dedupe_roots(paths);
    if normalized.is_empty() {
        println!("poiskovik-cli watch: укажите каталоги для слежения.");
        return Ok(());
    }
    let disabled = storage::dedupe_roots(&storage::load_settings(dir).disabled_roots);
    let active = storage::active_roots(&normalized, &disabled);
    if active.is_empty() {
        println!("poiskovik-cli watch: все указанные каталоги выключены из обновления.");
        return Ok(());
    }
    let paths = active.as_slice();
    if poiskovik::search::tantivy_engine::enabled() {
        return run_watch_streaming(paths, dir, debounce);
    }
    let roots: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    let config = ScanConfig::with_defaults(roots.clone());
    // Держим блокировку записи на всё время работы watch: параллельные index/импорт
    // или второй watch не должны перезаписывать индекс.
    let _lock = storage::IndexLock::try_acquire(dir)?
        .ok_or("индекс занят другим процессом (index/GUI уже пишет)")?;

    let mut documents = storage::load_for_update(dir)?;
    let preserved_initial: Vec<Document> = documents
        .iter()
        .filter(|doc| storage::path_is_preserved(&doc.path, &active, &disabled))
        .cloned()
        .collect();
    let mut report = indexer::scan_incremental(&config, &documents);
    report
        .documents
        .retain(|doc| !storage::path_is_preserved(&doc.path, &active, &disabled));
    documents = storage::merge_scanned(report.documents, documents);
    readd_preserved_docs(&mut documents, preserved_initial);
    storage::save(dir, &documents)?;
    // Снимок сразу после стартового скана: `search`/`serve` не будут пересобирать индекс.
    if !poiskovik::search::tantivy_engine::enabled() {
        let _ = storage::save_index(dir, &Index::build(documents.clone()));
    }
    println!("Начальный индекс: {} документов", documents.len());

    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    for root in &roots {
        watcher.watch(root, notify::RecursiveMode::Recursive)?;
    }
    println!("Слежение за изменениями (Ctrl+C для выхода)…");
    // Периодическая полная сверка: события могут теряться (сеть, переполнение очереди).
    const FULL_SYNC: Duration = Duration::from_secs(600);
    let mut last_full = std::time::Instant::now();
    // Снимок postings пишем не на каждое событие (это сборка индекса по всем документам),
    // а не чаще, чем раз в 30 секунд, и после полной сверки (P2-3).
    const SNAPSHOT_EVERY: Duration = Duration::from_secs(30);
    let mut last_snapshot = std::time::Instant::now() - SNAPSHOT_EVERY;

    loop {
        match rx.recv() {
            Ok(Ok(event)) => {
                // Дебаунс: подождать всплеск событий и собрать все затронутые пути.
                std::thread::sleep(Duration::from_secs(debounce.max(1)));
                let mut changed: std::collections::HashSet<PathBuf> =
                    event.paths.iter().cloned().collect();
                while let Ok(Ok(e)) = rx.try_recv() {
                    changed.extend(e.paths);
                }
                let changed: Vec<PathBuf> = changed
                    .into_iter()
                    .filter(|path| {
                        !storage::path_is_preserved(&path.to_string_lossy(), &active, &disabled)
                    })
                    .collect();
                if changed.is_empty() {
                    continue;
                }

                let preserved_now: Vec<Document> = documents
                    .iter()
                    .filter(|doc| storage::path_is_preserved(&doc.path, &active, &disabled))
                    .cloned()
                    .collect();
                let mut reread = 0usize;
                let mut removed = 0usize;
                for path in changed {
                    let path_string = path.to_string_lossy().into_owned();
                    if path.is_dir() {
                        let mut report =
                            indexer::scan(&ScanConfig::with_defaults(vec![path.clone()]));
                        if report.errors > 0 {
                            eprintln!(
                                "watch: {} ошибок в {path_string}, каталог пропущен",
                                report.errors
                            );
                            continue;
                        }
                        report.documents.retain(|doc| {
                            !storage::path_is_preserved(&doc.path, &active, &disabled)
                        });
                        reread += report.documents.len();
                        replace_dir_docs(&mut documents, &path_string, report.documents);
                    } else if path.is_file() {
                        let mut report =
                            indexer::scan(&ScanConfig::with_defaults(vec![path.clone()]));
                        if report.errors > 0 {
                            eprintln!("watch: ошибка чтения {path_string}, пропущено");
                            continue;
                        }
                        report.documents.retain(|doc| {
                            !storage::path_is_preserved(&doc.path, &active, &disabled)
                        });
                        reread += report.documents.len();
                        replace_file_docs(&mut documents, &path_string, report.documents);
                    } else {
                        // Удалён или недоступен: убираем документы (и содержимое zip).
                        remove_path_docs(&mut documents, &path_string);
                        removed += 1;
                    }
                }
                readd_preserved_docs(&mut documents, preserved_now);

                // Раз в FULL_SYNC — полная сверка (удалённые файлы, пропущенные события).
                if last_full.elapsed() > FULL_SYNC {
                    let preserved_full: Vec<Document> = documents
                        .iter()
                        .filter(|doc| storage::path_is_preserved(&doc.path, &active, &disabled))
                        .cloned()
                        .collect();
                    let mut report = indexer::scan_incremental(&config, &documents);
                    report
                        .documents
                        .retain(|doc| !storage::path_is_preserved(&doc.path, &active, &disabled));
                    documents = storage::merge_scanned(report.documents, documents);
                    readd_preserved_docs(&mut documents, preserved_full);
                    last_full = std::time::Instant::now();
                    println!("watch: полная сверка индекса");
                }

                // Транзиентная ошибка (файл занят другим процессом) не должна убить
                // watcher: логируем и продолжаем следить.
                match storage::save(dir, &documents) {
                    Ok(()) => {
                        println!(
                            "[{:?}] перечитано файлов: {reread}, удалено: {removed}, документов: {}",
                            event.kind,
                            documents.len()
                        );
                        // Снимок — редко и после полной сверки, чтобы `search`/`serve`
                        // не пересобирали индекс каждый раз (P2-3).
                        let after_full = last_full.elapsed() < SNAPSHOT_EVERY;
                        let snapshot_ok = if poiskovik::search::tantivy_engine::enabled() {
                            true
                        } else {
                            storage::save_index(dir, &Index::build(documents.clone())).is_ok()
                        };
                        if (after_full || last_snapshot.elapsed() >= SNAPSHOT_EVERY) && snapshot_ok
                        {
                            last_snapshot = std::time::Instant::now();
                        }
                    }
                    Err(e) => eprintln!("не удалось сохранить индекс (продолжаю): {e}"),
                }
            }
            Ok(Err(e)) => eprintln!("ошибка watcher: {e}"),
            Err(_) => break,
        }
    }
    Ok(())
}

/// Вотчер для Tantivy-режима: начальный потоковый скан + инкрементальное
/// применение событий через `IncrementalWorker` (тот же путь, что в GUI).
pub(super) fn run_watch_streaming(
    paths: &[String],
    dir: &std::path::Path,
    debounce: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    use notify::Watcher;

    let progress = poiskovik::indexer::ScanProgress::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let disabled = storage::dedupe_roots(&storage::load_settings(dir).disabled_roots);
    let active = storage::active_roots(paths, &disabled);
    let outlook_dirs = poiskovik::indexer::pst::outlook_watch_dirs();
    let summary = poiskovik::indexer::streaming::index_folders_streaming_preserving_with_outlook(
        dir, &active, &disabled, &progress, &cancel,
    )?;
    // Корни сохраняем, как и обычный index: сервер/поиск знают настройки.
    storage::save_roots(dir, paths)?;
    let mut settings = storage::load_settings(dir);
    settings.roots = paths.to_vec();
    storage::save_settings(dir, &settings)?;
    println!("Начальный индекс: {} документов", summary.documents);

    let mut worker = poiskovik::indexer::incremental::IncrementalWorker::new_with_disabled(
        dir.to_path_buf(),
        active.clone(),
        disabled.clone(),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    for root in &active {
        watcher.watch(std::path::Path::new(root), notify::RecursiveMode::Recursive)?;
    }
    for dir in &outlook_dirs {
        watcher.watch(dir, notify::RecursiveMode::NonRecursive)?;
    }
    println!("Слежение за изменениями (Ctrl+C для выхода)…");
    const FULL_SYNC: Duration = Duration::from_secs(600);
    let mut last_full = std::time::Instant::now();

    loop {
        match rx.recv() {
            Ok(Ok(event)) => {
                std::thread::sleep(Duration::from_secs(debounce.max(1)));
                let mut changed: std::collections::HashSet<PathBuf> =
                    event.paths.iter().cloned().collect();
                while let Ok(Ok(e)) = rx.try_recv() {
                    changed.extend(e.paths);
                }
                let changed: Vec<PathBuf> = changed.into_iter().collect();
                match worker.apply(&changed, None)? {
                    poiskovik::indexer::incremental::ApplyOutcome::Applied(sum) => println!(
                        "[{:?}] файлов: {}, документов: {}, удалено: {}, ошибок: {}",
                        event.kind, sum.updated_files, sum.updated_docs, sum.removed, sum.errors
                    ),
                    poiskovik::indexer::incremental::ApplyOutcome::Busy => {
                        println!("watch: индекс занят другим проходом, батч пропущен")
                    }
                }
                if last_full.elapsed() > FULL_SYNC {
                    let progress = poiskovik::indexer::ScanProgress::default();
                    let cancel = std::sync::atomic::AtomicBool::new(false);
                    match poiskovik::indexer::streaming::index_folders_streaming_preserving_with_outlook(
                        dir, &active, &disabled, &progress, &cancel,
                    ) {
                        Ok(sum) => println!(
                            "watch: полная сверка индекса — {} документов",
                            sum.documents
                        ),
                        Err(e) => eprintln!("watch: ошибка полной сверки: {e}"),
                    }
                    last_full = std::time::Instant::now();
                }
            }
            Ok(Err(e)) => eprintln!("ошибка watcher: {e}"),
            Err(_) => break,
        }
    }
    Ok(())
}

/// Ключ пути для сравнения (на Windows — без учёта регистра).
pub(super) fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// Заменяет документы конкретного файла (включая раскрытые записи `file.zip!inner`).
pub(super) fn replace_file_docs(
    documents: &mut Vec<Document>,
    path: &str,
    new_docs: Vec<Document>,
) {
    let key = path_key(path);
    let zip_prefix = format!("{key}!");
    documents.retain(|doc| {
        let p = path_key(&doc.path);
        p != key && !p.starts_with(&zip_prefix)
    });
    documents.extend(new_docs);
}

/// Заменяет документы каталога (и вложенных) — например, после создания/удаления папки.
pub(super) fn replace_dir_docs(documents: &mut Vec<Document>, dir: &str, new_docs: Vec<Document>) {
    let key = path_key(dir);
    let separators = ["\\", "/"];
    documents.retain(|doc| {
        let p = path_key(&doc.path);
        if p == key {
            return false;
        }
        !separators
            .iter()
            .any(|sep| p.starts_with(&format!("{key}{sep}")))
    });
    documents.extend(new_docs);
}

/// Удаляет документы файла/архива/каталога (включая `file.zip!inner` и содержимое папки).
pub(super) fn remove_path_docs(documents: &mut Vec<Document>, path: &str) {
    let key = path_key(path);
    let zip_prefix = format!("{key}!");
    documents.retain(|doc| {
        let p = path_key(&doc.path);
        if p == key || p.starts_with(&zip_prefix) {
            return false;
        }
        !["\\", "/"]
            .iter()
            .any(|sep| p.starts_with(&format!("{key}{sep}")))
    });
}
