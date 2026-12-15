//! Сравнение: запуск процесса на каждый DWG vs постоянный воркер `--extract-dwg-worker`.
//!
//! ```text
//! cargo run --release --example dwg_worker_bench -- target\release\poiskovik.exe file.dwg 20
//! ```

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let exe = args.next().unwrap_or_default();
    let file = args.next().unwrap_or_default();
    let runs: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(10);

    // 1) Процесс на каждый файл.
    let started = Instant::now();
    let mut out_len = 0usize;
    for _ in 0..runs {
        let output = Command::new(&exe)
            .arg("--extract-dwg")
            .arg(&file)
            .output()
            .expect("spawn");
        out_len = output.stdout.len();
    }
    let per_spawn = started.elapsed().as_secs_f64() / runs as f64;

    // 2) Постоянный воркер.
    let started = Instant::now();
    let mut child = Command::new(&exe)
        .arg("--extract-dwg-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn worker");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");
    let path_bytes = file.as_bytes();
    let mut worker_len = 0usize;
    for _ in 0..runs {
        stdin
            .write_all(&(path_bytes.len() as u64).to_le_bytes())
            .unwrap();
        stdin.write_all(path_bytes).unwrap();
        stdin.flush().unwrap();
        let mut len_b = [0u8; 8];
        stdout.read_exact(&mut len_b).unwrap();
        let len = u64::from_le_bytes(len_b) as usize;
        let mut buf = vec![0u8; len];
        stdout.read_exact(&mut buf).unwrap();
        worker_len = buf.len();
    }
    let per_worker = started.elapsed().as_secs_f64() / runs as f64;
    let _ = child.kill();
    let _ = child.wait();

    println!(
        "на файл: процесс={:.3} с ({} Б), воркер={:.3} с ({} Б), ускорение={:.1}x",
        per_spawn,
        out_len,
        per_worker,
        worker_len,
        per_spawn / per_worker.max(1e-9)
    );
}
