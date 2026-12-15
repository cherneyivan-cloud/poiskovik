//! Токенизация текста — единый модуль для индексатора и поисковика.
//!
//! Правила заданы из `docs/oracle.md` (разделы 2.3, 3):
//! - токен — последовательность Unicode-букв/цифр (сепараторы: пробелы, пунктуация,
//!   `_`, `-`); кириллица и прочие алфавиты — часть токена (как у живого оригинала,
//!   где русские запросы находили результаты);
//! - нормализация — нижний регистр (юникодный);
//! - стемминг (`tokenize_stemmed`): рус/англ через Snowball — индекс и запрос режут
//!   слова одинаково, поэтому `reports` находит `report`;
//! - позиция — порядковый номер токена в документе (для фраз и близости).

use std::sync::OnceLock;

use rust_stemmers::{Algorithm, Stemmer};

fn russian_stemmer() -> &'static Stemmer {
    static S: OnceLock<Stemmer> = OnceLock::new();
    S.get_or_init(|| Stemmer::create(Algorithm::Russian))
}

fn english_stemmer() -> &'static Stemmer {
    static S: OnceLock<Stemmer> = OnceLock::new();
    S.get_or_init(|| Stemmer::create(Algorithm::English))
}

/// Один токен с позицией в исходном тексте.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Нормализованный термин (нижний регистр).
    pub term: String,
    /// Порядковый номер токена в документе (0-based), нужен для фразовых запросов.
    pub position: u32,
}

/// Является ли символ частью токена (буквы/цифры Unicode).
///
/// `_` и `-` считаются разделителями: имена файлов вида `gadmarc_name.txt` должны
/// находиться по слову `gadmarc` (как у оригинала), а `-` — работать как исключение.
#[inline]
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// CJK-символ (китайский/японский/корейский): такие письменности не разделяют слова
/// пробелами, поэтому каждый иероглиф индексируется отдельным токеном-униграммой.
#[inline]
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // хирагана/катакана
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xAC00..=0xD7AF // хангыль
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

/// Разбивает текст на токены, нормализует их в нижний регистр и присваивает позиции.
///
/// CJK: каждый иероглиф — униграмма, плюс биграммы соседних иероглифов (улучшает
/// поиск двухсложных слов, где нет пробелов).
pub fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut position: u32 = 0;
    let mut current = String::new();
    let mut prev_cjk: Option<char> = None;

    for ch in text.chars() {
        if is_cjk(ch) {
            // Каждый иероглиф — отдельный токен; предыдущее слово завершаем.
            if !current.is_empty() {
                tokens.push(Token {
                    term: lowercase(current.as_str()),
                    position,
                });
                position += 1;
                current.clear();
            }
            tokens.push(Token {
                term: ch.to_string(),
                position,
            });
            let char_position = position;
            position += 1;
            if let Some(prev) = prev_cjk {
                // Биграмма «привязана» к позиции первого иероглифа и не сдвигает
                // нумерацию: иначе фразы из иероглифов не совпадают.
                let bigram: String = [prev, ch].iter().collect();
                tokens.push(Token {
                    term: bigram,
                    position: char_position.saturating_sub(1),
                });
            }
            prev_cjk = Some(ch);
        } else if is_word_char(ch) {
            prev_cjk = None;
            current.push(ch);
        } else {
            prev_cjk = None;
            if !current.is_empty() {
                tokens.push(Token {
                    term: lowercase(current.as_str()),
                    position,
                });
                position += 1;
                current.clear();
            }
        }
    }
    if !current.is_empty() {
        tokens.push(Token {
            term: lowercase(current.as_str()),
            position,
        });
    }
    tokens
}

/// CJK-биграмма (ровно два иероглифа). Такие термины не участвуют в фразах: позиции
/// биграмм привязаны к первому символу, а последовательность задают униграммы.
pub fn is_cjk_bigram(term: &str) -> bool {
    let mut chars = term.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(a), Some(b), None) => is_cjk(a) && is_cjk(b),
        _ => false,
    }
}

/// Приводит строку к нижнему регистру (юникод). Отдельная функция, чтобы индекс и
/// запросы гарантированно использовали одну и ту же нормализацию.
pub fn lowercase(s: &str) -> String {
    s.chars().flat_map(|c| c.to_lowercase()).collect()
}

/// Уникальные термины в порядке первого появления (удобно для инд��ксации имени файла).
pub fn unique_terms(text: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for tok in tokenize(text) {
        if !seen.contains(&tok.term) {
            seen.push(tok.term);
        }
    }
    seen
}

/// Стемминг термина: кириллица → русский Snowball, латиница → английский.
///
/// Стемятся только чисто буквенные слова длиной ≥ 3 (числа, смешанные и короткие
/// токены остаются как есть).
pub fn stem(term: &str) -> String {
    if term.chars().count() < 3 || !term.chars().all(char::is_alphabetic) {
        return term.to_string();
    }
    let has_cyrillic = term.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    let has_latin = term.chars().any(|c| c.is_ascii_alphabetic());
    match (has_cyrillic, has_latin) {
        (true, false) => russian_stemmer().stem(term).into_owned(),
        (false, true) => english_stemmer().stem(term).into_owned(),
        _ => term.to_string(),
    }
}

/// Как [`tokenize`], но со стеммингом каждого термина (для индекса и запроса).
pub fn tokenize_stemmed(text: &str) -> Vec<Token> {
    tokenize(text)
        .into_iter()
        .map(|mut tok| {
            tok.term = stem(&tok.term);
            tok
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_punctuation_and_spaces() {
        let toks = tokenize("Hello, World!");
        let terms: Vec<_> = toks.iter().map(|t| t.term.as_str()).collect();
        assert_eq!(terms, ["hello", "world"]);
    }

    #[test]
    fn splits_on_underscore_and_hyphen() {
        let toks = tokenize("file_name.ext Rust-2.0");
        let terms: Vec<_> = toks.iter().map(|t| t.term.as_str()).collect();
        assert_eq!(terms, ["file", "name", "ext", "rust", "2", "0"]);
    }

    #[test]
    fn supports_cyrillic() {
        let toks = tokenize("Привет, мир!!  Отчёт №5.");
        let terms: Vec<_> = toks.iter().map(|t| t.term.as_str()).collect();
        assert_eq!(terms, ["привет", "мир", "отчёт", "5"]);
    }

    #[test]
    fn lowercases_unicode() {
        let toks = tokenize("CAFÉ Straße");
        let terms: Vec<_> = toks.iter().map(|t| t.term.as_str()).collect();
        assert_eq!(terms, ["café", "straße"]);
    }

    #[test]
    fn empty_and_symbols_only() {
        assert!(tokenize("").is_empty());
        assert!(tokenize("  ---  |||  ").is_empty());
    }

    #[test]
    fn positions_are_sequential() {
        let toks = tokenize("a b (c)");
        let positions: Vec<_> = toks.iter().map(|t| t.position).collect();
        assert_eq!(positions, [0, 1, 2]);
    }

    #[test]
    fn unique_terms_in_order() {
        assert_eq!(unique_terms("b a b c"), vec!["b", "a", "c"]);
    }

    #[test]
    fn index_and_query_share_normalization() {
        // Единая нормализация: термин из индекса всегда равен термину из запроса.
        let idx = tokenize("Привет Всем");
        let q = tokenize(&lowercase("ПРИВЕТ ВСЕМ"));
        assert_eq!(idx, q);
    }

    #[test]
    fn stemming_english() {
        assert_eq!(stem("reports"), "report");
        assert_eq!(stem("running"), "run");
        assert_eq!(stem("zebrabody"), "zebrabodi");
        // Числа и короткие слова не стемятся.
        assert_eq!(stem("2026"), "2026");
        assert_eq!(stem("a"), "a");
    }

    #[test]
    fn stemming_russian() {
        // Snowball Russian усекает окончания.
        assert!(stem("квартальный").starts_with("квартальн"));
        assert_eq!(stem("отчёт"), "отчёт");
    }

    #[test]
    fn stemmed_index_matches_inflected_query() {
        let idx = tokenize_stemmed("quarterly reports");
        let q = tokenize_stemmed("report");
        assert!(idx.iter().any(|t| t.term == q[0].term));
    }

    #[test]
    fn splits_cjk_into_unigrams_and_bigrams() {
        let toks = tokenize("中文搜索");
        let terms: Vec<_> = toks.iter().map(|t| t.term.as_str()).collect();
        assert_eq!(terms, ["中", "文", "中文", "搜", "文搜", "索", "搜索"]);
        // Позиции: биграммы не сдвигают нумерацию униграмм (иначе фразы не совпадают).
        let positions: Vec<(String, u32)> =
            toks.iter().map(|t| (t.term.clone(), t.position)).collect();
        assert_eq!(
            positions,
            vec![
                ("中".to_string(), 0),
                ("文".to_string(), 1),
                ("中文".to_string(), 0),
                ("搜".to_string(), 2),
                ("文搜".to_string(), 1),
                ("索".to_string(), 3),
                ("搜索".to_string(), 2),
            ]
        );
        // Запрос из двух иероглифов (униграммы + биграмма) совпадёт с документом.
        assert_eq!(tokenize_stemmed("中文").len(), 3);
    }
}
