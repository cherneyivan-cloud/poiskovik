//! `poiskovik` — Rust-аналог Google Desktop Search.
//!
//! Слои (см. `PLAN.md`):
//! - [`core`] — модели данных (документ, категории);
//! - [`tokenizer`] — токенизация текста (общая для индекса и поиска);
//! - [`indexer`] — сканирование и извлечение текста (фаза 2);
//! - [`search`] — разбор запросов и ранжирование (фаза 3);
//! - [`storage`] — персистентный индекс (фаза 3–4);
//! - [`hotkeys`] — распознавание глобальных хоткеев (общее для всех ОС).

pub mod autostart;
pub mod core;
pub mod format;
pub mod hotkeys;
pub mod indexer;
pub mod mem;
pub mod panic_log;
pub mod search;
pub mod storage;
pub mod tokenizer;
pub mod update;
pub mod web;

/// Версия движка (показывается в `poiskovik-cli status` и логах).
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
