//! Стоимость запуска дочернего процесса извлечения DWG.
//!
//! ```text
//! cargo run --release --example spawn_bench -- target\release\poiskovik.exe file.dwg 10
//! ```

use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let exe = args.next().unwrap_or_default();
    let file = args.next().unwrap_or_default();
    let runs: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(5);

    let started = Instant::now();
    let mut out_len = 0usize;
    for _ in 0..runs {
        let output = std::process::Command::new(&exe)
            .arg("--extract-dwg")
            .arg(&file)
            .output()
            .expect("spawn");
        out_len = output.stdout.len();
    }
    let per = started.elapsed().as_secs_f64() / runs as f64;
    println!(
        "{} запусков: {:.3} с/шт (всего {:.2?}), вывод {} байт",
        runs,
        per,
        started.elapsed(),
        out_len
    );
}
