//! Диагностика проверки обновлений: `cargo run --example update_check -- [версия]`.

fn main() {
    let current = std::env::args()
        .nth(1)
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    match poiskovik::update::check_for_update(&current) {
        Ok(Some(info)) => println!(
            "доступно обновление: {} ({}) — {}",
            info.version, info.tag, info.url
        ),
        Ok(None) => println!("обновлений нет (текущая версия {current})"),
        Err(e) => {
            eprintln!("ошибка проверки обновлений: {e}");
            std::process::exit(1);
        }
    }
}
