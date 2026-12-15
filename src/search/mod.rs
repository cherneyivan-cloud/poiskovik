//! Поиск: разбор запросов (операторы), инвертированный индекс и ранжирование.
//!
//! Правила — `docs/oracle.md` разделы 3.1–3.4, 6.5.

pub mod advanced;
pub mod index;
pub mod query;
pub mod tantivy_engine;

pub use index::{Index, SearchHit, SearchOptions};

/// Поисковый движок: прежний in-memory или дисковый Tantivy (P2-5).
pub enum Engine {
    Legacy(Index),
    Tantivy(tantivy_engine::TantivyEngine),
}

impl Engine {
    pub fn len(&self) -> usize {
        match self {
            Engine::Legacy(i) => i.len(),
            Engine::Tantivy(t) => t.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn search(&self, query: &str, opts: &SearchOptions) -> Vec<SearchHit> {
        match self {
            Engine::Legacy(i) => i.search(query, opts),
            Engine::Tantivy(t) => t.search(query, opts),
        }
    }

    pub fn search_with_total(&self, query: &str, opts: &SearchOptions) -> (Vec<SearchHit>, usize) {
        match self {
            Engine::Legacy(i) => i.search_with_total(query, opts),
            Engine::Tantivy(t) => t.search_with_total(query, opts),
        }
    }

    /// Пути документов (для статуса папок; без копирования текстов).
    pub fn all_paths(&self) -> Vec<String> {
        match self {
            Engine::Legacy(i) => i.documents().iter().map(|d| d.path.clone()).collect(),
            Engine::Tantivy(t) => t.all_paths(),
        }
    }
}

/// Режим сортировки результатов (oracle 3.1): по релевантности или по дате.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ranking {
    /// Сортировка по релевантности (используется в UI/Quick Find).
    #[default]
    Relevance,
    /// Сортировка по дате изменения (режим RECENCY_RANKING в GDS).
    Recency,
}
