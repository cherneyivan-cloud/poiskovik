//! Диагностика blockfile-кэша: `cargo run --example cache_probe -- <Cache_Data> [limit]`.

use std::path::Path;

fn main() {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: cache_probe <Cache_Data> [limit]");
        return;
    };
    let limit: usize = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    match poiskovik::indexer::browser_cache::read_blockfile_cache_with(Path::new(&dir), limit, true)
    {
        Ok(pages) => {
            println!("страниц: {}", pages.len());
            for page in pages {
                let body: String = page.body.chars().take(80).collect();
                println!(
                    "URL: {}\n  type={} body={:?}",
                    page.url, page.content_type, body
                );
            }
        }
        Err(e) => println!("ошибка: {e}"),
    }
}
