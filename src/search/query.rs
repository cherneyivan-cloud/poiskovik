//! Разбор поискового запроса с операторами GDS.
//!
//! Правила — `docs/oracle.md` разделы 3.1–3.2, 6.5:
//! - несколько слов = AND (все обязательны);
//! - `"фраза"` — точная последовательность;
//! - `-слово` — исключить; `-filetype:`/`-category:`/`-under:`/`-in:`/`-site:` —
//!   отрицательные фильтры (документ под фильтр не попадает);
//! - запрос только из исключений (`-tmp`) означает «все документы, кроме этих»;
//! - `filetype:`, `under:`, `in:`, `site:` — фильтры;
//! - `subject:`, `from:`, `to:`, `cc:`, `bcc:` — поля почты (в нашей версии документы
//!   почты не индексируются, поэтому такие фильтры не находят файлы);
//! - `machine:` — игнорируется (поиск в пределах одной машины).

use crate::tokenizer::{stem, tokenize, tokenize_stemmed};

/// Отрицательный фильтр (`-filetype:pdf`, `-under:tmp`, …).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NegativeFilter {
    Filetype(String),
    Category(String),
    Under(String),
    InDir(String),
    Site(String),
}

/// Разобранный запрос.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    /// Положительные термины (нормализованные и стеммированные).
    pub terms: Vec<String>,
    /// Поверхностные (без стемминга) термины положительных условий — для подсветки.
    pub surface: Vec<String>,
    /// Фразы как последовательности терминов.
    pub phrases: Vec<Vec<String>>,
    /// Исключаемые термины (оператор `-`).
    pub excludes: Vec<String>,
    /// Отрицательные фильтры (`-filetype:`, `-category:`, `-under:`, `-in:`, `-site:`).
    pub negative_filters: Vec<NegativeFilter>,
    /// `filetype:расширение` (без точки, нижний регистр).
    pub filetype: Option<String>,
    /// `under:каталог` — каталог и все подкаталоги.
    pub under: Option<String>,
    /// `in:каталог` — только этот каталог без подкаталогов.
    pub in_dir: Option<String>,
    /// `site:` — веб-история конкретного сайта.
    pub site: Option<String>,
    /// `category:`/`type:` — категория результата (`file`, `email`, `web`, …).
    pub category: Option<String>,
    /// Поля почты: (имя поля, значение). В файловом индексе не находят совпадений.
    pub email_fields: Vec<(String, String)>,
}

impl ParsedQuery {
    /// Есть ли положительные условия (термины или фразы).
    pub fn has_positive(&self) -> bool {
        !self.terms.is_empty() || !self.phrases.is_empty()
    }

    /// Есть ли вообще условия поиска (термины, фразы, фильтры или поля почты).
    pub fn has_conditions(&self) -> bool {
        self.has_positive()
            || !self.excludes.is_empty()
            || !self.negative_filters.is_empty()
            || !self.email_fields.is_empty()
            || self.filetype.is_some()
            || self.under.is_some()
            || self.in_dir.is_some()
            || self.site.is_some()
            || self.category.is_some()
    }
}

fn strip_quotes(s: &str) -> &str {
    let s = s.trim();
    let s = s.strip_prefix('"').unwrap_or(s);
    s.strip_suffix('"').unwrap_or(s)
}

fn push_terms(dst: &mut Vec<String>, text: &str) {
    for tok in tokenize_stemmed(text) {
        if !tok.term.is_empty() {
            dst.push(tok.term);
        }
    }
}

/// Термины фразы: CJK-биграммы пропускаем (их позиции привязаны к первому символу,
/// последовательность для проверки фразы задают униграммы).
fn push_phrase_terms(dst: &mut Vec<String>, text: &str) {
    for tok in tokenize_stemmed(text) {
        if tok.term.is_empty() || crate::tokenizer::is_cjk_bigram(&tok.term) {
            continue;
        }
        dst.push(tok.term);
    }
}

fn push_surface(dst: &mut Vec<String>, text: &str) {
    for tok in tokenize(text) {
        if !tok.term.is_empty() {
            dst.push(tok.term);
        }
    }
}

/// Служебные слова, которые не стоит требовать в запросе из нескольких термов.
const STOPWORDS: &[&str] = &[
    // English
    "the",
    "a",
    "an",
    "and",
    "or",
    "of",
    "to",
    "in",
    "on",
    "for",
    "is",
    "are",
    "was",
    "were",
    "it",
    "this",
    "that",
    "with",
    "as",
    "at",
    "by",
    "be",
    "been",
    "but",
    "not",
    "no",
    "do",
    "does",
    "did", // Русский
    "и",
    "в",
    "во",
    "не",
    "что",
    "он",
    "на",
    "я",
    "с",
    "со",
    "как",
    "а",
    "то",
    "все",
    "она",
    "так",
    "его",
    "но",
    "да",
    "ты",
    "к",
    "у",
    "же",
    "вы",
    "за",
    "бы",
    "по",
    "только",
    "ее",
    "мне",
    "было",
    "вот",
    "от",
    "меня",
    "еще",
    "нет",
    "о",
    "из",
    "ему",
    "теперь",
    "когда",
    "даже",
    "ну",
    "ли",
    "если",
    "уже",
    "или",
    "ни",
    "быть",
    "был",
    "него",
    "до",
    "вас",
    "ним",
    "они",
    "мы",
    "для",
    "под",
    "без",
    "при",
    "про",
    "над",
    "через",
    "это",
    "этот",
    "эта",
    "эти",
    "тот",
    "та",
];

fn stopword_stems() -> &'static [String] {
    static S: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    S.get_or_init(|| STOPWORDS.iter().map(|w| stem(w)).collect())
}

fn is_stopword_stem(term: &str) -> bool {
    stopword_stems().iter().any(|s| s == term)
}

/// Разбирает строку запроса.
pub fn parse(input: &str) -> ParsedQuery {
    let mut q = ParsedQuery::default();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        // Фраза в кавычках.
        if chars[i] == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                s.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1; // закрывающая кавычка
            }
            let mut terms = Vec::new();
            push_phrase_terms(&mut terms, &s);
            if !terms.is_empty() {
                push_surface(&mut q.surface, &s);
                q.phrases.push(terms);
            }
            continue;
        }
        // Обычное слово (до пробела), но кавычки удерживают пробелы внутри значения:
        // `under:"C:\my work"` — один токен.
        let mut w = String::new();
        let mut in_quotes = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '"' {
                in_quotes = !in_quotes;
                w.push(c);
                i += 1;
                continue;
            }
            if c.is_whitespace() && !in_quotes {
                break;
            }
            w.push(c);
            i += 1;
        }
        process_word(&mut q, &w);
    }

    // Стоп-слова не участвуют в поиске и для одиночного термина тоже: иначе запрос
    // «the»/«в» ранжировал бы документы по сырому числу служебных слов (P1-5 из
    // docs/architecture-review-3.md). Фразы не трогаем — там важна точная
    // последовательность. Запрос из одних стоп-слов становится пустым.
    if !q.terms.is_empty() {
        q.surface.retain(|t| !is_stopword_stem(t));
        q.terms.retain(|t| !is_stopword_stem(t));
    }

    q
}

fn process_word(q: &mut ParsedQuery, w: &str) {
    // Ведущий минус — отрицание, но не для чисел: «-11236,03» — это значение
    // (отрицательная сумма), а не исключение термина из запроса.
    let (negated, word) = match w.strip_prefix('-') {
        Some(rest) if !rest.chars().next().is_some_and(|c| c.is_ascii_digit()) => (true, rest),
        _ => (false, w),
    };

    if let Some(colon) = word.find(':') {
        let (op, raw_val) = word.split_at(colon);
        let val = strip_quotes(&raw_val[1..]);
        let op = op.to_ascii_lowercase();
        // machine: — поиск в пределах одной машины: локально игнорируем целиком.
        if op == "machine" {
            return;
        }
        // Отрицательные фильтры: `-filetype:pdf`, `-category:web`, `-under:tmp`, …
        if negated {
            let value = val.trim();
            let filter = match op.as_str() {
                "filetype" if !value.is_empty() => Some(NegativeFilter::Filetype(
                    value.trim_start_matches('.').to_ascii_lowercase(),
                )),
                "category" | "type" if !value.is_empty() => {
                    Some(NegativeFilter::Category(value.to_ascii_lowercase()))
                }
                "under" if !value.is_empty() => Some(NegativeFilter::Under(value.to_string())),
                "in" if !value.is_empty() => Some(NegativeFilter::InDir(value.to_string())),
                "site" if !value.is_empty() => {
                    Some(NegativeFilter::Site(value.to_ascii_lowercase()))
                }
                _ => None,
            };
            if let Some(filter) = filter {
                q.negative_filters.push(filter);
                return;
            }
            // Неизвестный оператор с минусом — обычное исключение целого слова.
            push_terms(&mut q.excludes, word);
            return;
        }
        match op.as_str() {
            "filetype" => {
                q.filetype = Some(val.trim_start_matches('.').to_ascii_lowercase());
            }
            "under" => q.under = Some(val.to_string()),
            "in" => q.in_dir = Some(val.to_string()),
            "site" => q.site = Some(val.to_ascii_lowercase()),
            "category" | "type" => q.category = Some(val.to_ascii_lowercase()),
            "subject" | "from" | "to" | "cc" | "bcc" => {
                q.email_fields
                    .push((op.to_ascii_lowercase(), val.to_string()));
            }
            _ => {
                push_terms(&mut q.terms, w);
                push_surface(&mut q.surface, w);
            }
        }
        return;
    }
    if negated {
        push_terms(&mut q.excludes, word);
        return;
    }
    push_terms(&mut q.terms, w);
    push_surface(&mut q.surface, w);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_filter_is_parsed() {
        let q = parse("category:email отчёт");
        assert_eq!(q.category.as_deref(), Some("email"));
        assert_eq!(q.terms, ["отчёт"]);
        // `type:` — синоним.
        let q2 = parse("type:web doodle");
        assert_eq!(q2.category.as_deref(), Some("web"));
    }

    #[test]
    fn negative_numbers_are_not_exclusions() {
        let q = parse("-11236,03");
        assert!(q.excludes.is_empty(), "число с минусом не исключение");
        assert_eq!(q.terms, ["11236", "03"]);
        // Обычное отрицание слова по-прежнему работает.
        let q = parse("смета -черновик");
        assert_eq!(q.terms, ["смет"]);
        assert_eq!(q.excludes, ["черновик"]);
    }

    #[test]
    fn negative_filters_and_machine_operator() {
        let q = parse("-filetype:pdf report");
        assert_eq!(q.terms, ["report"]);
        assert_eq!(
            q.negative_filters,
            vec![NegativeFilter::Filetype("pdf".into())]
        );

        let q = parse("machine:HOME-PC test");
        assert_eq!(q.terms, ["test"], "machine: должен игнорироваться");

        let q = parse("-foo");
        assert!(q.has_conditions(), "запрос из исключений не пустой");
        assert_eq!(q.excludes, ["foo"]);
        assert!(q.negative_filters.is_empty());

        let q = parse("-category:web -under:tmp");
        assert_eq!(
            q.negative_filters,
            vec![
                NegativeFilter::Category("web".into()),
                NegativeFilter::Under("tmp".into())
            ]
        );
    }

    #[test]
    fn plain_terms_are_and() {
        let q = parse("rust test");
        assert_eq!(q.terms, ["rust", "test"]);
        assert!(q.phrases.is_empty());
        assert!(q.has_positive());
    }

    #[test]
    fn phrase_in_quotes() {
        let q = parse("report \"quarterly sales\" 2026");
        assert_eq!(q.terms, ["report", "2026"]);
        // Термины фразы стеммируются (quarterly → quarterli, sales → sale).
        assert_eq!(
            q.phrases,
            vec![vec!["quarter".to_string(), "sale".to_string()]]
        );
        assert_eq!(q.surface, ["report", "quarterly", "sales", "2026"]);
    }

    #[test]
    fn cjk_phrase_uses_unigrams_only() {
        let q = parse("\"搜索\"");
        assert_eq!(q.phrases, vec![vec!["搜".to_string(), "索".to_string()]]);
        assert!(q.surface.contains(&"搜索".to_string()));
    }

    #[test]
    fn minus_excludes() {
        let q = parse("gadmarc -three -tmp");
        assert_eq!(q.terms, ["gadmarc"]);
        assert_eq!(q.excludes, ["three", "tmp"]);
    }

    #[test]
    fn operators_parse() {
        let q = parse("report filetype:txt under:\"C:\\work\" in:\"C:\\recipes\" site:google.com");
        assert_eq!(q.filetype.as_deref(), Some("txt"));
        assert_eq!(q.under.as_deref(), Some("C:\\work"));
        assert_eq!(q.in_dir.as_deref(), Some("C:\\recipes"));
        assert_eq!(q.site.as_deref(), Some("google.com"));
        assert_eq!(q.terms, ["report"]);
    }

    #[test]
    fn quoted_operator_value_with_spaces() {
        let q = parse(r#"report under:"C:\my work" in:"C:\recipes dir""#);
        assert_eq!(q.under.as_deref(), Some(r"C:\my work"));
        assert_eq!(q.in_dir.as_deref(), Some(r"C:\recipes dir"));
        assert_eq!(q.terms, ["report"]);
    }

    #[test]
    fn email_fields_and_machine() {
        let q = parse("from:david subject:dinner machine:HOME-PC");
        assert!(q.terms.is_empty(), "machine: игнорируется целиком");
        assert_eq!(q.email_fields.len(), 2);
        assert_eq!(q.email_fields[0], ("from".to_string(), "david".to_string()));
    }

    #[test]
    fn empty_query_has_no_positive() {
        assert!(!parse("   ").has_positive());
    }

    #[test]
    fn stopwords_are_dropped_in_multi_term_query() {
        let q = parse("the report about the project");
        assert!(q.terms.iter().any(|t| t == "report"));
        assert!(q.terms.iter().any(|t| t == "project"));
        assert!(!q.terms.iter().any(|t| t == "the"));
    }

    #[test]
    fn single_stopword_query_is_empty() {
        // Одиночное стоп-слово не ранжирует по сырому числу «the» (P1-5) — запрос пуст.
        let q = parse("the");
        assert!(q.terms.is_empty());
        assert!(!q.has_conditions());
    }

    #[test]
    fn all_stopwords_query_becomes_empty() {
        // Запрос из одних служебных слов не оставляет терминов (P1-5).
        let q = parse("the and");
        assert!(q.terms.is_empty());
        assert!(!q.has_conditions());
    }
}
