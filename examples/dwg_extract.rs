//! Диагностика: извлечь текст из DWG/DXF и показать первые строки.
//!
//! `cargo run --release --example dwg_extract -- "C:\path\file.dwg"`

use std::path::PathBuf;

use poiskovik::indexer::classify::classify;
use poiskovik::indexer::parsers::extract;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(std::env::args().nth(1).ok_or("укажите файл DWG/DXF")?);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let kind = classify(&name, &[]);
    println!("kind: {kind:?}");
    let extracted = extract(&path, kind);
    println!("content: {} байт", extracted.content.len());
    println!("title: {:?}", extracted.title);
    for line in extracted.content.lines().take(2000) {
        println!("{line}");
    }
    Ok(())
}
