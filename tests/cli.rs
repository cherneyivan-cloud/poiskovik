//! Интеграционные тесты CLI: реальные вызовы бинаря `poiskovik`.
//!
//! Проверяют сквозной сценарий `index → search → status`, диагностику повреждённого
//! индекса и подсказку для запроса из одних фильтров.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_poiskovik-cli")
}

fn temp_index_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "poiskovik_cli_{tag}_{}_{}",
        std::process::id(),
        unique()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin())
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .output()
        .expect("запуск poiskovik");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn index_search_status_end_to_end() {
    let dir = temp_index_dir("e2e");
    let dir_s = dir.to_string_lossy().into_owned();

    let (ok, out, err) = run(&["--index-dir", &dir_s, "index", "tests/corpus"]);
    assert!(ok, "index не прошёл: {err}");
    assert!(out.contains("Документов в индексе"), "вывод index: {out}");

    let (ok, out, err) = run(&["--index-dir", &dir_s, "search", "gadmarc", "-n", "5"]);
    assert!(ok, "search не прошёл: {err}");
    assert!(
        out.contains("gadmarc_three.txt"),
        "ожидался gadmarc_three.txt в выводе: {out}"
    );

    let (ok, out, _) = run(&["--index-dir", &dir_s, "status"]);
    assert!(ok);
    assert!(out.contains("документов"), "вывод status: {out}");

    let (ok, out, err) = run(&["--index-dir", &dir_s, "status", "--json"]);
    assert!(ok, "stderr: {err}");
    assert!(out.contains("\"documents\""), "вывод status --json: {out}");
    assert!(out.contains("\"index_present\": true"), "вывод: {out}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_index_is_reported_as_error() {
    let dir = temp_index_dir("corrupt");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.json"), b"{ broken json").unwrap();
    let dir_s = dir.to_string_lossy().into_owned();

    let (ok, _out, err) = run(&["--index-dir", &dir_s, "search", "test"]);
    assert!(!ok, "повреждённый индекс должен приводить к ошибке");
    assert!(err.contains("поврежд"), "stderr: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_index_prints_hint() {
    let dir = temp_index_dir("missing");
    let dir_s = dir.to_string_lossy().into_owned();
    let (ok, out, _) = run(&["--index-dir", &dir_s, "search", "test"]);
    assert!(ok, "отсутствие индекса — не ошибка, а подсказка");
    assert!(out.contains("Индекс не найден"), "вывод: {out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn filter_only_query_returns_results() {
    let dir = temp_index_dir("filteronly");
    let dir_s = dir.to_string_lossy().into_owned();
    run(&["--index-dir", &dir_s, "index", "tests/corpus"]);
    // Запрос из одного фильтра теперь допустим (кандидаты — все документы).
    let (ok, out, err) = run(&["--index-dir", &dir_s, "search", "filetype:txt", "-n", "3"]);
    assert!(ok, "stderr: {err}");
    assert!(out.contains("Найдено"), "вывод: {out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn index_without_args_reuses_roots() {
    let dir = temp_index_dir("roots");
    let dir_s = dir.to_string_lossy().into_owned();
    let (ok, _, _) = run(&["--index-dir", &dir_s, "index", "tests/corpus"]);
    assert!(ok);
    let (ok, out, err) = run(&["--index-dir", &dir_s, "index"]);
    assert!(ok, "stderr: {err}");
    assert!(out.contains("Сканирование"), "вывод: {out}");
    assert!(!out.contains("каталоги не указаны"), "вывод: {out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn search_json_output() {
    let dir = temp_index_dir("json");
    let dir_s = dir.to_string_lossy().into_owned();
    run(&["--index-dir", &dir_s, "index", "tests/corpus"]);
    let (ok, out, err) = run(&[
        "--index-dir",
        &dir_s,
        "search",
        "gadmarc",
        "-n",
        "1",
        "--json",
    ]);
    assert!(ok, "stderr: {err}");
    assert!(out.contains("\"title\": \"gadmarc_"), "вывод: {out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_are_used_by_index() {
    let index = temp_index_dir("settings_index");
    let corpus = temp_index_dir("settings_corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("note.txt"), "zebrasettings").unwrap();
    let index_s = index.to_string_lossy().into_owned();
    let corpus_s = corpus.to_string_lossy().into_owned();

    let (ok, out, err) = run(&["--index-dir", &index_s, "settings", &corpus_s]);
    assert!(ok, "settings: {err}");
    assert!(out.contains("Настройки сохранены"), "вывод: {out}");

    let (ok, out, err) = run(&["--index-dir", &index_s, "settings", "--show"]);
    assert!(ok, "settings --show: {err}");
    assert!(out.contains(&corpus_s), "вывод: {out}");

    // `index` без аргументов берёт папки из настроек.
    let (ok, out, err) = run(&["--index-dir", &index_s, "index"]);
    assert!(ok, "index: {err}");
    assert!(out.contains("Документов в индексе"), "вывод: {out}");
    let (ok, out, err) = run(&["--index-dir", &index_s, "search", "zebrasettings", "--json"]);
    assert!(ok, "search: {err}");
    assert!(out.contains("note.txt"), "вывод: {out}");

    let _ = std::fs::remove_dir_all(&index);
    let _ = std::fs::remove_dir_all(&corpus);
}

#[test]
fn reindex_keeps_imported_mail() {
    let index = temp_index_dir("keepmail");
    let profile = temp_index_dir("tbprofile");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join("Inbox"),
        "From - Mon Nov 24 09:00:00 2026\nSubject: Zebra mail\nFrom: a@example.com\n\nmail body needle\n",
    )
    .unwrap();
    let index_s = index.to_string_lossy().into_owned();
    let profile_s = profile.to_string_lossy().into_owned();

    let (ok, _, err) = run(&["--index-dir", &index_s, "index", "tests/corpus"]);
    assert!(ok, "index: {err}");
    let (ok, _, err) = run(&[
        "--index-dir",
        &index_s,
        "tb",
        "--profile",
        &profile_s,
        "--import",
    ]);
    assert!(ok, "tb: {err}");

    // Повторная индексация каталога не должна стереть импортированную почту.
    let (ok, _, err) = run(&["--index-dir", &index_s, "index", "tests/corpus"]);
    assert!(ok, "повторный index: {err}");
    let (ok, out, err) = run(&["--index-dir", &index_s, "search", "Zebra", "--json"]);
    assert!(ok, "search: {err}");
    assert!(
        out.contains("tb://"),
        "импортированное письмо исчезло после переиндексации: {out}"
    );

    let _ = std::fs::remove_dir_all(&index);
    let _ = std::fs::remove_dir_all(&profile);
}

#[test]
fn parser_worker_protocol_returns_pdf_content_and_title() {
    use std::io::{Read, Write};
    let mut child = Command::new(bin())
        .arg("--extract-worker")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("воркер");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/sample.pdf");
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    stdin.write_all(&[2u8]).unwrap();
    stdin
        .write_all(&(bytes.len() as u64).to_le_bytes())
        .unwrap();
    stdin.write_all(&bytes).unwrap();
    stdin.flush().unwrap();

    let mut len_b = [0u8; 8];
    stdout.read_exact(&mut len_b).unwrap();
    let len = u64::from_le_bytes(len_b) as usize;
    let mut content = vec![0u8; len];
    stdout.read_exact(&mut content).unwrap();
    let mut title_len_b = [0u8; 8];
    stdout.read_exact(&mut title_len_b).unwrap();
    let title_len = u64::from_le_bytes(title_len_b) as usize;
    let mut title = vec![0u8; title_len];
    stdout.read_exact(&mut title).unwrap();
    assert!(!content.is_empty(), "PDF-текст извлечён воркером");
    let _ = title;
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "воркер завершился без ошибки");
}

#[cfg(debug_assertions)]
#[test]
fn pdf_parser_timeout_kills_worker_and_logs_skip() {
    let dir = temp_index_dir("pdf_timeout");
    let corpus = dir.join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/sample.pdf"),
        corpus.join("slow.pdf"),
    )
    .unwrap();
    let index = dir.join("index");
    let index_s = index.to_string_lossy().into_owned();
    let corpus_s = corpus.to_string_lossy().into_owned();
    let started = std::time::Instant::now();
    let out = Command::new(bin())
        .args(["--index-dir", &index_s, "index", &corpus_s])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GDESKTOP_OUTLOOK_DIR", "")
        .env("GDESKTOP_PDF_TIMEOUT_SECS", "1")
        .env("GDESKTOP_PARSER_TEST_STALL_MS", "5000")
        .output()
        .expect("poiskovik");
    assert!(
        out.status.success(),
        "индексация должна продолжиться после таймаута: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(8),
        "зависший PDF не должен блокировать индексацию"
    );
    let log = std::fs::read_to_string(index.join("pdf_skipped.log")).unwrap_or_default();
    assert!(
        log.contains("таймаут") && log.contains("slow.pdf"),
        "пропуск PDF залогирован: {log:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn autostart_status_works() {
    let (ok, out, err) = run(&["autostart", "status"]);
    assert!(ok, "stderr: {err}");
    assert!(out.contains("Автозапуск"), "вывод: {out}");
}

#[test]
fn disabled_root_is_not_rescanned_and_docs_are_kept() {
    let index = temp_index_dir("disabled_index");
    let a_base = temp_index_dir("disabled_a");
    let b_base = temp_index_dir("disabled_b");
    let a = a_base.join("docs_a");
    let b = b_base.join("docs_b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("keep.txt"), "zebraactive").unwrap();
    std::fs::write(b.join("old.txt"), "penguinkeep").unwrap();
    let index_s = index.to_string_lossy().into_owned();
    let a_s = a.to_string_lossy().into_owned();
    let b_s = b.to_string_lossy().into_owned();

    let (ok, _out, err) = run(&["--index-dir", &index_s, "index", &a_s, &b_s]);
    assert!(ok, "первичная индексация: {err}");
    let (ok, out, err) = run(&["--index-dir", &index_s, "search", "penguinkeep", "--json"]);
    assert!(ok, "поиск до выключения: {err}");
    assert!(out.contains("old.txt"), "вывод: {out}");

    let mut settings = poiskovik::storage::load_settings(&index);
    let b_root = settings
        .roots
        .iter()
        .find(|r| poiskovik::storage::root_covers(r, &b_s))
        .cloned()
        .expect("корень B сохранён в настройках");
    settings.disabled_roots = vec![b_root.clone()];
    poiskovik::storage::save_settings(&index, &settings).unwrap();

    // В выключенной папке файл меняется/добавляется, в активной — обновляется.
    std::fs::remove_file(b.join("old.txt")).unwrap();
    std::fs::write(b.join("new.txt"), "penguinnew").unwrap();
    std::fs::write(a.join("keep.txt"), "zebraactiveupdated").unwrap();

    let (ok, out, err) = run(&["--index-dir", &index_s, "index"]);
    assert!(ok, "повторная индексация: {err}\n{out}");

    let (ok, out, err) = run(&["--index-dir", &index_s, "search", "penguinkeep", "--json"]);
    assert!(ok, "поиск старого документа: {err}");
    assert!(
        out.contains("old.txt"),
        "документ выключенной папки сохранён: {out}"
    );
    let (ok, out, err) = run(&["--index-dir", &index_s, "search", "penguinnew", "--json"]);
    assert!(ok, "поиск нового документа: {err}");
    assert!(
        !out.contains("new.txt"),
        "выключенная папка не пересканируется: {out}"
    );
    let (ok, out, err) = run(&[
        "--index-dir",
        &index_s,
        "search",
        "zebraactiveupdated",
        "--json",
    ]);
    assert!(ok, "поиск обновлённого документа: {err}");
    assert!(out.contains("keep.txt"), "активная папка обновилась: {out}");

    let after = poiskovik::storage::load_settings(&index);
    assert!(
        after.roots.iter().any(|r| r == &b_root),
        "выключенный корень остаётся в настройках: {:?}",
        after.roots
    );

    // Если выключены все папки, index не подменяет настройки папками по умолчанию.
    let mut all_disabled = after.clone();
    all_disabled.disabled_roots = all_disabled.roots.clone();
    poiskovik::storage::save_settings(&index, &all_disabled).unwrap();
    let (ok, out, err) = run(&["--index-dir", &index_s, "index"]);
    assert!(ok, "индексация при всех выключенных: {err}");
    assert!(out.contains("Нет активных папок"), "вывод: {out}");
    let still = poiskovik::storage::load_settings(&index);
    assert_eq!(still.roots, all_disabled.roots);

    let _ = std::fs::remove_dir_all(&index);
    let _ = std::fs::remove_dir_all(&a_base);
    let _ = std::fs::remove_dir_all(&b_base);
}

#[test]
fn outlook_pst_test_mode_index_search_and_worker() {
    let root = temp_index_dir("outlook_root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/outlook/mail.pst"),
        root.join("mail.pst"),
    )
    .unwrap();
    let root_s = root.to_string_lossy().into_owned();
    let index = temp_index_dir("outlook_index");
    let index_s = index.to_string_lossy().into_owned();

    let run_outlook =
        |args: &[&str], outlook_dir: Option<&str>, enabled: bool| -> (bool, String, String) {
            let mut cmd = Command::new(bin());
            cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
            if enabled {
                cmd.env_remove("GDESKTOP_OUTLOOK");
            } else {
                cmd.env("GDESKTOP_OUTLOOK", "0");
            }
            match outlook_dir {
                Some(dir) => {
                    cmd.env("GDESKTOP_OUTLOOK_DIR", dir);
                }
                None => {
                    cmd.env("GDESKTOP_OUTLOOK_DIR", "");
                }
            }
            let out = cmd.output().expect("запуск poiskovik");
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };

    // Индексация Outlook включена по умолчанию (без GDESKTOP_OUTLOOK).
    let (ok, out, err) = run_outlook(&["--index-dir", &index_s, "index", &root_s], None, true);
    assert!(ok, "index Outlook не прошёл: {err}\n{out}");

    let search_json = |query: &str| -> Vec<serde_json::Value> {
        let (ok, out, err) = run_outlook(
            &[
                "--index-dir",
                &index_s,
                "search",
                query,
                "--json",
                "-n",
                "10",
            ],
            None,
            true,
        );
        assert!(ok, "search '{query}' не прошёл: {err}\n{out}");
        serde_json::from_slice::<Vec<serde_json::Value>>(out.as_bytes())
            .unwrap_or_else(|e| panic!("ожидался JSON для '{query}': {e}\n{out}"))
    };

    let hits = search_json("Analytical");
    assert_eq!(hits.len(), 1, "поиск по телу: {hits:?}");
    assert_eq!(hits[0]["title"], "Engine notes — draft");
    assert!(
        hits[0]["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("pst://")),
        "путь Outlook: {}",
        hits[0]["path"]
    );

    let hits = search_json("from:ada");
    assert_eq!(
        hits.len(),
        2,
        "фильтр from: (расширенный синтаксис по умолчанию): {hits:?}"
    );
    assert!(
        hits.iter().any(|h| h["title"] == "Engine notes — draft"),
        "ожидалось письмо от Ada: {hits:?}"
    );

    let hits = search_json("subject:Newsletter");
    assert_eq!(hits.len(), 1, "фильтр subject:: {hits:?}");
    assert_eq!(hits[0]["title"], "Newsletter");

    assert!(search_json("from:grace").is_empty());
    assert!(search_json("to:grace@example.com").len() == 4);
    assert!(search_json("cc:charles").len() == 4);
    assert_eq!(search_json("category:email").len(), 4);

    // GDESKTOP_OUTLOOK=0 отключает индексацию Outlook (PST пропускается).
    let index_off = temp_index_dir("outlook_off_index");
    let index_off_s = index_off.to_string_lossy().into_owned();
    let (ok, _out, err) = run_outlook(
        &["--index-dir", &index_off_s, "index", &root_s],
        None,
        false,
    );
    assert!(ok, "index с отключённым Outlook: {err}");
    let (ok, out, err) = run_outlook(
        &[
            "--index-dir",
            &index_off_s,
            "search",
            "Analytical",
            "--json",
        ],
        None,
        false,
    );
    assert!(ok, "search с отключённым Outlook: {err}");
    let hits: Vec<serde_json::Value> = serde_json::from_slice(out.as_bytes()).unwrap();
    assert!(
        hits.is_empty(),
        "PST не должен индексироваться при GDESKTOP_OUTLOOK=0: {hits:?}"
    );

    // Автопоиск Outlook-каталога (без явного корня с PST).
    let auto_outlook_dir = temp_index_dir("outlook_auto_dir");
    std::fs::create_dir_all(&auto_outlook_dir).unwrap();
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/outlook/mail.pst"),
        auto_outlook_dir.join("mail.pst"),
    )
    .unwrap();
    let auto_root = temp_index_dir("outlook_auto_root");
    std::fs::create_dir_all(&auto_root).unwrap();
    let auto_root_s = auto_root.to_string_lossy().into_owned();
    let auto_outlook_s = auto_outlook_dir.to_string_lossy().into_owned();
    let index_auto = temp_index_dir("outlook_auto_index");
    let index_auto_s = index_auto.to_string_lossy().into_owned();
    let (ok, out, err) = run_outlook(
        &["--index-dir", &index_auto_s, "index", &auto_root_s],
        Some(&auto_outlook_s),
        true,
    );
    assert!(ok, "автопоиск Outlook-каталога: {err}\n{out}");
    let (ok, out, err) = run_outlook(
        &[
            "--index-dir",
            &index_auto_s,
            "search",
            "Analytical",
            "--json",
        ],
        Some(&auto_outlook_s),
        true,
    );
    assert!(ok, "поиск после автопоиска Outlook: {err}");
    let hits: Vec<serde_json::Value> = serde_json::from_slice(out.as_bytes()).unwrap();
    assert_eq!(hits.len(), 1, "PST найден автоматически: {hits:?}");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&index);
    let _ = std::fs::remove_dir_all(&index_off);
    let _ = std::fs::remove_dir_all(&auto_outlook_dir);
    let _ = std::fs::remove_dir_all(&auto_root);
    let _ = std::fs::remove_dir_all(&index_auto);
}
