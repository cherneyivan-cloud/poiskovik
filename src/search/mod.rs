//! Поиск: разбор запросов (операторы), инвертированный индекс и ранжирование.
//!
//! Правила — `docs/oracle.md` разделы 3.1–3.4, 6.5.

pub mod advanced;
pub mod index;
pub mod query;
pub mod tantivy_engine;

pub use index::{Index, SearchHit, SearchOptions};

/// Слова фильтра по папке: нижний регистр, единый разделитель, без пустых.
pub fn folder_filter_terms(filter: &str) -> Vec<String> {
    filter
        .trim()
        .to_lowercase()
        .replace('/', "\\")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// Совпадает ли каталог файла с фильтром по имени/части пути папки.
///
/// Имя файла в проверке не участвует; все слова фильтра должны встречаться
/// в пути каталога (без учёта регистра, `/` и `\` равнозначны).
pub fn dir_matches(path: &str, filter: &str) -> bool {
    let terms = folder_filter_terms(filter);
    if terms.is_empty() {
        return true;
    }
    let dir = path
        .rsplit_once(['\\', '/'])
        .map(|(d, _)| d)
        .unwrap_or(path);
    let dir = dir.to_lowercase().replace('/', "\\");
    terms.iter().all(|term| dir.contains(term))
}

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
