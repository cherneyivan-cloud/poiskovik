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
