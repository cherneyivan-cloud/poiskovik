//! Расширенный синтаксис локального поиска (операторы Google, адаптированные
//! к файлам на диске).
//!
//! - `И` / `AND` / пробел — все условия (по умолчанию);
//! - `ИЛИ` / `OR` — любое из условий;
//! - `НЕ` / `NOT` / `-слово` — исключение;
//! - `"точная фраза"` — слова подряд; `«нестрогая фраза»` и `'...'` — все слова
//!   фразы в любом порядке;
//! - `filetype:pdf` / `ext:dwg`, `intitle:слово` / `name:слово`,
//!   `inurl:папка` / `path:` (путь), `allintext:слова`, `allintitle:`,
//!   `allinurl:`, `under:`, `category:`;
//! - `AROUND(N)` — слова не дальше N слов друг от друга;
//! - `define:`, `cache:`, `related:` — в локальном индексе ищут слово как текст;
//!   `machine:` игнорируется.
//!
//! Разбор не зависит от движка: AST компилируется в Tantivy-запрос в
//! `tantivy_engine.rs`.

/// Поле, к которому относится оператор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Расширение файла (`filetype:pdf`).
    Ext,
    /// Имя файла (`intitle:план`, `name:`).
    Name,
    /// Путь (`inurl:ГИП`, `path:`).
    Path,
    /// Содержимое (`allintext:`).
    Content,
    /// Категория документа (`category:web`).
    Category,
    /// Сайт (`site:`) — для локальных файлов не применим.
    Site,
    /// Поля почты (`from:`, `to:`, `cc:`, `bcc:`, `subject:`).
    From,
    To,
    Cc,
    Bcc,
    Subject,
}

/// Узел разобранного запроса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// Слово.
    Term(String),
    /// Фраза: `strict` — точная последовательность.
    Phrase {
        words: Vec<String>,
        strict: bool,
    },
    /// `AROUND(N)` — слова не дальше N слов друг от друга.
    Near {
        words: Vec<String>,
        slop: u32,
    },
    /// Поле: значение (все слова значения обязательны).
    Field(Field, String),
    /// `under:`/`in:` — каталог и подкаталоги.
    Under(String),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    /// Оператор, неприменимый локально (`machine:`).
    Nothing,
}

impl Expr {
    /// Пустой запрос (без условий).
    pub fn is_empty(&self) -> bool {
        match self {
            Expr::And(items) | Expr::Or(items) => items.iter().all(Expr::is_empty),
            Expr::Nothing => true,
            Expr::Not(inner) => inner.is_empty(),
            _ => false,
        }
    }

    /// Слова, которые нужно подсветить в сниппете (без отрицаний).
    pub fn highlight_words(&self, out: &mut Vec<String>) {
        match self {
            Expr::Term(word) => out.push(word.clone()),
            Expr::Phrase { words, .. } => out.extend(words.iter().cloned()),
            Expr::Near { words, .. } => out.extend(words.iter().cloned()),
            Expr::Field(_, value) => out.extend(value.split_whitespace().map(str::to_string)),
            Expr::Under(_) | Expr::Nothing => {}
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    item.highlight_words(out);
                }
            }
            Expr::Not(_) => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Phrase { words: Vec<String>, strict: bool },
    Op(Field, String),
    Under(String),
    And,
    Or,
    Not,
    LParen,
    RParen,
    Around(u32),
    Nothing,
}

fn words_of(text: &str) -> Vec<String> {
    crate::tokenizer::tokenize(text)
        .into_iter()
        .map(|t| t.term)
        .filter(|t| !t.is_empty())
        .collect()
}

fn parse_around(text: &str) -> Option<u32> {
    let text = text.to_ascii_lowercase();
    let inner = text.strip_prefix("around(")?.strip_suffix(')')?;
    inner.trim().parse().ok()
}

fn classify_word(raw: &str) -> Token {
    let lower = raw.to_lowercase();
    match lower.as_str() {
        "and" | "и" => return Token::And,
        "or" | "или" => return Token::Or,
        "not" | "не" => return Token::Not,
        _ => {}
    }
    if let Some(slop) = parse_around(&lower) {
        return Token::Around(slop);
    }
    // `~3` — короткая запись AROUND(3).
    if let Some(slop) = lower.strip_prefix('~').and_then(|v| v.parse().ok()) {
        return Token::Around(slop);
    }
    let Some((op, value)) = raw.split_once(':') else {
        return Token::Word(raw.to_string());
    };
    let value = value.trim().trim_matches('"').trim().to_string();
    match op.to_ascii_lowercase().as_str() {
        "filetype" | "ext" => Token::Op(Field::Ext, value.trim_start_matches('.').into()),
        "intitle" | "name" | "title" | "allintitle" => Token::Op(Field::Name, value),
        "inurl" | "inpath" | "path" | "allinurl" => Token::Op(Field::Path, value),
        "intext" | "allintext" | "content" => Token::Op(Field::Content, value),
        "category" | "type" => Token::Op(Field::Category, value.to_ascii_lowercase()),
        "site" => Token::Op(Field::Site, value),
        "in" | "under" => Token::Under(value),
        // Локальный аналог: ищем слово как обычный текст.
        "define" | "cache" | "related" => Token::Word(value),
        "machine" => Token::Nothing,
        "from" => Token::Op(Field::From, value),
        "to" => Token::Op(Field::To, value),
        "cc" => Token::Op(Field::Cc, value),
        "bcc" => Token::Op(Field::Bcc, value),
        "subject" => Token::Op(Field::Subject, value),
        _ => Token::Word(raw.to_string()),
    }
}

fn tokenize_input(input: &str) -> Vec<Token> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '"' | '«' | '\'' => {
                let (open, close) = match c {
                    '"' => ('"', '"'),
                    '«' => ('«', '»'),
                    _ => ('\'', '\''),
                };
                let _ = open;
                i += 1;
                let mut text = String::new();
                while i < chars.len() && chars[i] != close {
                    text.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
                // Кавычки в стиле «…» нестрогие; апострофы тоже.
                let strict = c == '"';
                tokens.push(Token::Phrase {
                    words: words_of(&text),
                    strict,
                });
            }
            '-' if !chars.get(i + 1).is_some_and(|ch| ch.is_ascii_digit()) => {
                tokens.push(Token::Not);
                i += 1;
            }
            _ => {
                // Слово; кавычки внутри (`intitle:"как выбрать"`) удерживают пробелы.
                let mut word = String::new();
                let mut quote: Option<char> = None;
                while i < chars.len() {
                    let ch = chars[i];
                    if let Some(close) = quote {
                        word.push(ch);
                        i += 1;
                        if ch == close {
                            quote = None;
                        }
                        continue;
                    }
                    if ch == '"' || ch == '«' || ch == '\'' {
                        quote = Some(match ch {
                            '"' => '"',
                            '«' => '»',
                            _ => '\'',
                        });
                        word.push(ch);
                        i += 1;
                        continue;
                    }
                    if ch.is_whitespace() || ch == '(' || ch == ')' {
                        break;
                    }
                    word.push(ch);
                    i += 1;
                }
                if !word.is_empty() {
                    // `AROUND(3)` (и `AROUND (3)`) — близость слов.
                    let mut j = i;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if word.eq_ignore_ascii_case("around") && chars.get(j) == Some(&'(') {
                        let mut k = j + 1;
                        let mut number = String::new();
                        while k < chars.len() && chars[k].is_ascii_digit() {
                            number.push(chars[k]);
                            k += 1;
                        }
                        if chars.get(k) == Some(&')')
                            && let Ok(slop) = number.parse::<u32>()
                        {
                            tokens.push(Token::Around(slop));
                            i = k + 1;
                            continue;
                        }
                    }
                    tokens.push(classify_word(&word));
                }
            }
        }
    }
    tokens
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn eat(&mut self, token: &Token) -> bool {
        if self.peek() == Some(token) {
            self.pos += 1;
            return true;
        }
        false
    }

    /// `или` имеет самый низкий приоритет.
    fn parse_or(&mut self) -> Expr {
        let mut items = vec![self.parse_and()];
        while self.eat(&Token::Or) {
            items.push(self.parse_and());
        }
        if items.len() == 1 {
            items.pop().unwrap_or(Expr::And(Vec::new()))
        } else {
            Expr::Or(items)
        }
    }

    /// Неявное `И`: подряд идущие условия без оператора.
    fn parse_and(&mut self) -> Expr {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None | Some(Token::RParen) | Some(Token::Or) => break,
                Some(Token::And) => {
                    self.pos += 1;
                }
                Some(Token::Around(_)) => break,
                Some(_) => {
                    let item = self.parse_unary();
                    if !matches!(item, Expr::Nothing) {
                        items.push(item);
                    }
                }
            }
        }
        match items.len() {
            0 => Expr::And(Vec::new()),
            1 => items.pop().unwrap_or(Expr::And(Vec::new())),
            _ => Expr::And(items),
        }
    }

    fn parse_unary(&mut self) -> Expr {
        if self.eat(&Token::Not) {
            return Expr::Not(Box::new(self.parse_unary()));
        }
        let mut left = self.parse_primary();
        while let Some(Token::Around(slop)) = self.peek().cloned() {
            self.pos += 1;
            let right = self.parse_primary();
            left = combine_near(left, right, slop);
        }
        left
    }

    fn parse_primary(&mut self) -> Expr {
        match self.next() {
            Some(Token::LParen) => {
                let expr = self.parse_or();
                let _ = self.eat(&Token::RParen);
                expr
            }
            Some(Token::Phrase { words, strict }) => Expr::Phrase { words, strict },
            Some(Token::Word(word)) => Expr::Term(word),
            Some(Token::Op(field, value)) => Expr::Field(field, value),
            Some(Token::Under(value)) => Expr::Under(value),
            Some(Token::Nothing) => Expr::Nothing,
            _ => Expr::And(Vec::new()),
        }
    }
}

fn as_words(expr: Expr) -> Option<Vec<String>> {
    match expr {
        Expr::Term(word) => Some(vec![word]),
        Expr::Phrase {
            words,
            strict: true,
        } => Some(words),
        _ => None,
    }
}

fn combine_near(left: Expr, right: Expr, slop: u32) -> Expr {
    match (as_words(left.clone()), as_words(right.clone())) {
        (Some(mut l), Some(r)) => {
            l.extend(r);
            Expr::Near { words: l, slop }
        }
        _ => Expr::And(vec![left, right]),
    }
}

/// Разбирает строку запроса в дерево условий.
pub fn parse(input: &str) -> Expr {
    let tokens = tokenize_input(input);
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_or();
    if parser.pos < parser.tokens.len() {
        // Хвост после закрывающей скобки — разбираем как продолжение (мягко).
        let mut items = vec![expr];
        while parser.pos < parser.tokens.len() {
            items.push(parser.parse_or());
        }
        return Expr::And(items);
    }
    expr
}

/// Все слова нижнего уровня (для подсветки совпадений).
pub fn highlight_words(expr: &Expr) -> Vec<String> {
    let mut words = Vec::new();
    expr.highlight_words(&mut words);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_and() {
        let expr = parse("смета отчёт");
        assert_eq!(
            expr,
            Expr::And(vec![Expr::Term("смета".into()), Expr::Term("отчёт".into())])
        );
    }

    #[test]
    fn explicit_and_or_not() {
        let expr = parse("смета И (отчёт ИЛИ письмо) НЕ черновик");
        assert_eq!(
            expr,
            Expr::And(vec![
                Expr::Term("смета".into()),
                Expr::Or(vec![
                    Expr::Term("отчёт".into()),
                    Expr::Term("письмо".into())
                ]),
                Expr::Not(Box::new(Expr::Term("черновик".into()))),
            ])
        );
        // Латиница и символы.
        assert_eq!(
            parse("a AND b OR NOT c"),
            Expr::Or(vec![
                Expr::And(vec![Expr::Term("a".into()), Expr::Term("b".into())]),
                Expr::Not(Box::new(Expr::Term("c".into()))),
            ])
        );
    }

    #[test]
    fn quotes_strict_and_loose() {
        let strict = parse(r#""как выбрать""#);
        assert_eq!(
            strict,
            Expr::Phrase {
                words: vec!["как".into(), "выбрать".into()],
                strict: true
            }
        );
        let loose = parse("«как выбрать»");
        assert_eq!(
            loose,
            Expr::Phrase {
                words: vec!["как".into(), "выбрать".into()],
                strict: false
            }
        );
        let apostrophe = parse("'смета на ремонт'");
        assert!(matches!(apostrophe, Expr::Phrase { strict: false, .. }));
    }

    #[test]
    fn minus_excludes_but_numbers_stay() {
        assert_eq!(
            parse("смета -черновик"),
            Expr::And(vec![
                Expr::Term("смета".into()),
                Expr::Not(Box::new(Expr::Term("черновик".into())))
            ])
        );
        assert_eq!(parse("-11236,03"), Expr::Term("-11236,03".into()));
    }

    #[test]
    fn field_operators() {
        assert_eq!(
            parse("filetype:dwg план"),
            Expr::And(vec![
                Expr::Field(Field::Ext, "dwg".into()),
                Expr::Term("план".into())
            ])
        );
        assert_eq!(
            parse(r#"intitle:"как выбрать" pdf"#),
            Expr::And(vec![
                Expr::Field(Field::Name, "как выбрать".into()),
                Expr::Term("pdf".into())
            ])
        );
        assert_eq!(
            parse("inurl:ГИП allintext:смета отчёт"),
            Expr::And(vec![
                Expr::Field(Field::Path, "ГИП".into()),
                Expr::Field(Field::Content, "смета".into()),
                Expr::Term("отчёт".into())
            ])
        );
        assert_eq!(parse("under:\"C:\\work\""), Expr::Under("C:\\work".into()));
        assert_eq!(parse("machine:HOME-PC смета"), Expr::Term("смета".into()));
        assert_eq!(parse("define:алгоритм"), Expr::Term("алгоритм".into()));
        assert_eq!(
            parse("from:ada subject:dinner cc:grace"),
            Expr::And(vec![
                Expr::Field(Field::From, "ada".into()),
                Expr::Field(Field::Subject, "dinner".into()),
                Expr::Field(Field::Cc, "grace".into()),
            ])
        );
    }

    #[test]
    fn around_builds_near() {
        assert_eq!(
            parse(r#""кино" AROUND(3) "Москва""#),
            Expr::Near {
                words: vec!["кино".into(), "москва".into()],
                slop: 3,
            }
        );
    }

    #[test]
    fn highlight_collects_positive_words() {
        let expr = parse(r#"смета ИЛИ "отчёт за год" -черновик"#);
        let words = highlight_words(&expr);
        assert!(words.contains(&"смета".to_string()));
        assert!(words.contains(&"отчёт".to_string()));
        assert!(!words.contains(&"черновик".to_string()));
    }
}
