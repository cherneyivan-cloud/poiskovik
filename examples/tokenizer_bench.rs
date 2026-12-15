//! Микробенчмарк токенизатора: текущий `GdTokenizer` (Vec<Token> + String на токен)
//! против streaming-варианта с переиспользуемыми буферами.
//!
//! ```text
//! cargo run --release --example tokenizer_bench -- <файл.txt> [повторов]
//! ```

use std::time::Instant;

use rust_stemmers::{Algorithm, Stemmer};

use poiskovik::tokenizer::{is_word_char, stem};

fn russian_stemmer() -> &'static Stemmer {
    static S: std::sync::OnceLock<Stemmer> = std::sync::OnceLock::new();
    S.get_or_init(|| Stemmer::create(Algorithm::Russian))
}
fn english_stemmer() -> &'static Stemmer {
    static S: std::sync::OnceLock<Stemmer> = std::sync::OnceLock::new();
    S.get_or_init(|| Stemmer::create(Algorithm::English))
}

fn lowercase_into(raw: &str, out: &mut String) {
    out.clear();
    for c in raw.chars() {
        for lc in c.to_lowercase() {
            out.push(lc);
        }
    }
}

/// Быстрый стемминг в переиспользуемый буфер: один проход по символам для проверки
/// «все буквы, длина >= 3, есть кириллица/латиница» вместо трёх проходов.
fn fast_stem_into(lowered: &str, out: &mut String) {
    let mut chars = 0usize;
    let mut all_alpha = true;
    let mut has_cyr = false;
    let mut has_lat = false;
    for c in lowered.chars() {
        chars += 1;
        if !c.is_alphabetic() {
            all_alpha = false;
        } else if ('\u{0400}'..='\u{04FF}').contains(&c) {
            has_cyr = true;
        } else if c.is_ascii_alphabetic() {
            has_lat = true;
        }
    }
    out.clear();
    if chars < 3 || !all_alpha {
        out.push_str(lowered);
        return;
    }
    match (has_cyr, has_lat) {
        (true, false) => out.push_str(russian_stemmer().stem(lowered).as_ref()),
        (false, true) => out.push_str(english_stemmer().stem(lowered).as_ref()),
        _ => out.push_str(lowered),
    }
}

fn old_tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let push = |from: usize, to: usize, tokens: &mut Vec<String>| {
        let raw = &text[from..to];
        if raw.is_empty() {
            return;
        }
        let lowered = poiskovik::tokenizer::lowercase(raw);
        let term = stem(&lowered);
        if !term.is_empty() {
            tokens.push(term);
        }
    };
    for (idx, ch) in text.char_indices() {
        if is_word_char(ch) {
            start.get_or_insert(idx);
        } else if let Some(from) = start.take() {
            push(from, idx, &mut tokens);
        }
    }
    if let Some(from) = start {
        push(from, text.len(), &mut tokens);
    }
    tokens
}

fn new_tokenize(text: &str, lower: &mut String, term: &mut String, out: &mut Vec<String>) {
    out.clear();
    let mut start: Option<usize> = None;
    let emit =
        |from: usize, to: usize, lower: &mut String, term: &mut String, out: &mut Vec<String>| {
            let raw = &text[from..to];
            if raw.is_empty() {
                return;
            }
            lowercase_into(raw, lower);
            fast_stem_into(lower, term);
            if !term.is_empty() {
                out.push(term.clone());
            }
        };
    for (idx, ch) in text.char_indices() {
        if is_word_char(ch) {
            start.get_or_insert(idx);
        } else if let Some(from) = start.take() {
            emit(from, idx, lower, term, out);
        }
    }
    if let Some(from) = start {
        emit(from, text.len(), lower, term, out);
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("нужен файл текста");
    let repeats: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(5);
    let text = std::fs::read_to_string(&path).expect("чтение текста");
    println!("file={} bytes={} repeats={repeats}", path, text.len());

    // Проверка идентичности первых 20000 токенов.
    let old_sample = old_tokenize(&text);
    let mut lower = String::new();
    let mut term = String::new();
    let mut new_sample = Vec::new();
    new_tokenize(&text, &mut lower, &mut term, &mut new_sample);
    println!(
        "tokens old={} new={} equal={}",
        old_sample.len(),
        new_sample.len(),
        old_sample == new_sample
    );

    let mut best_old = f64::MAX;
    let mut best_new = f64::MAX;
    let mut tokens = 0usize;
    let mut sink = 0usize;
    for _ in 0..repeats {
        let t = Instant::now();
        let v = old_tokenize(&text);
        let d = t.elapsed().as_secs_f64();
        tokens = v.len();
        sink += v[0].len();
        best_old = best_old.min(d);

        let t = Instant::now();
        let v = old_tokenize(&text);
        let d = t.elapsed().as_secs_f64();
        let _ = v;
        best_old = best_old.min(d);

        let mut lower = String::new();
        let mut term = String::new();
        let mut v = Vec::new();
        let t = Instant::now();
        new_tokenize(&text, &mut lower, &mut term, &mut v);
        let d = t.elapsed().as_secs_f64();
        sink += v[0].len();
        best_new = best_new.min(d);
    }
    let _ = sink;
    println!(
        "old={:.3}s ({:.0} tok/s) new={:.3}s ({:.0} tok/s) speedup={:.2}x",
        best_old,
        tokens as f64 / best_old.max(1e-9),
        best_new,
        tokens as f64 / best_new.max(1e-9),
        best_old / best_new.max(1e-9)
    );
}
