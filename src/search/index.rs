//! Инвертированный индекс и поиск по нему.
//!
//! Ранжирование — `docs/oracle.md` разделы 3.1, 3.4, 6:
//! - вес поля: имя файла > мета-заголовок (HTML `<title>`) > путь > содержимое;
//! - частота термина в поле увеличивает вклад (буст частоты);
//! - при равенстве баллов — по пути (детерминизм);
//! - режим RECENCY сортирует по дате изменения;
//! - сниппет — фрагмент с первым совпавшим термином, с подсветкой `<b>`;
//! - дедупликация по пути.

use std::collections::{HashMap, HashSet};

use bincode::Options as _;

use crate::core::{Category, Document};
use crate::indexer::classify::extension;
use crate::search::Ranking;
use crate::search::query::{ParsedQuery, parse};
use crate::tokenizer::tokenize_stemmed;

/// Веса полей при ранжировании (oracle: имя > заголовок > путь > содержимое).
///
/// GDS индексирует и ищет по полному пути (проверено через COM Query API: запросы,
/// встречающиеся только в пути, находят файлы — см. `docs/calibration.md`). Поэтому
/// каталоги пути индексируются отдельным полем с малым весом; имя файла в него не
/// дублируется (оно уже в поле `name`).
const W_NAME: f64 = 100.0;
const W_TITLE: f64 = 80.0;
const W_PATH: f64 = 5.0;
const W_CONTENT: f64 = 1.0;

/// Параметры насыщения частоты содержимого (калибровка по GDS, см. docs/calibration.md).
const CONTENT_K1: f64 = 1.0;

/// Вес бонуса за близость терминов (многословные запросы).
///
/// A/B по эталону GDS (`docs/calibration.md`, многословный прогон): большая близость
/// ухудшает согласие (W=0.5 → τ 0.684; W=0 → 0.725), поэтому бонус оставлен как мягкий
/// тайбрейкер при почти равных баллах. W=0.05 дал лучший результат (τ 0.728).
const PROXIMITY_WEIGHT: f64 = 0.05;

/// Насыщение частоты термина для коротких полей (имя): `tf / (tf + k)`.
fn tf_saturate(tf: u32) -> f64 {
    let t = f64::from(tf);
    t / (t + 1.0)
}

/// Вклад содержимого: почти линейный рост по сырому tf.
///
/// Калибровка против GDS (COM Query API, `docs/calibration.md`): топ-10 эталона
/// монотонен по сырому числу вхождений термина — GDS **не нормализует** частоту на
/// длину документа (документ на 113 КБ с 91 вхождением опережает файл на 22 КБ с 27).
/// Насыщение BM25 сжимало такие документы в узкий диапазон и переворачивало порядок.
/// Поэтому: `tf / (tf + CONTENT_K1)` — растёт почти линейно до десятков вхождений,
/// но ограничена сверху (многократный повтор одного слова не доминирует бесконечно).
fn content_saturate(tf: u32) -> f64 {
    let t = f64::from(tf);
    t / (t + CONTENT_K1)
}

/// Вхождение термина в документ (по полям) с позициями для фраз.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct Posting {
    doc: u32,
    name: u32,
    title: u32,
    /// Вхождения термина в каталоги пути (без имени файла).
    #[serde(default)]
    path: u32,
    content: u32,
    /// Позиции термина в токенах имени.
    ///
    /// `Option<Box<[u32]>>`, а не `Vec`: пустых постингов на большом индексе десятки
    /// миллионов, и разница 24→8 байт на каждый — это сотни мегабайт памяти.
    #[serde(default)]
    name_pos: Option<Box<[u32]>>,
    /// Позиции термина в токенах содержимого.
    #[serde(default)]
    content_pos: Option<Box<[u32]>>,
}

/// Временный постинг при сборке индекса (Vec удобно наполнять), затем переводится в
/// компактный [`Posting`].
#[derive(Debug, Default)]
struct TermPosting {
    name: u32,
    title: u32,
    path: u32,
    content: u32,
    name_pos: Vec<u32>,
    content_pos: Vec<u32>,
}

/// Параметры поиска.
#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub ranking: Ranking,
    pub limit: usize,
    /// Схлопывать побайтово идентичные файлы (одинаковое содержимое): в результатах
    /// остаётся один, у него заполняются `copies` и `duplicate_paths`.
    pub dedupe_copies: bool,
    /// Схлопывать версии одного файла (`Отчёт.docx` и `Отчёт (1).docx` из одной папки):
    /// в результатах остаётся одна, у неё заполняются `versions` и `version_paths`.
    pub group_versions: bool,
    /// Схлопывать письма одного треда (`Re: Тема`): остаётся одно, у него заполняются
    /// `thread` и `thread_paths`.
    pub group_threads: bool,
    /// Расширенный синтаксис запроса: `И/ИЛИ/НЕ`, кавычки, `AROUND(N)`,
    /// операторы `filetype:`, `intitle:`, `inurl:`, `allintext:` и т.п.
    pub advanced: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            ranking: Ranking::Relevance,
            limit: 10,
            dedupe_copies: true,
            group_versions: true,
            group_threads: true,
            advanced: false,
        }
    }
}

/// Один результат поиска.
#[derive(Debug, Clone)]
pub struct SearchHit {
    /// Идентификатор документа в текущем индексе (для `doc_id` в HTTP-API).
    ///
    /// Эфемерный: это позиция документа в текущем поколении индекса, а не стабильный
    /// ключ. После переиндексации/добавления файлов значение может измениться.
    pub id: u64,
    pub path: String,
    pub file_name: String,
    pub title: String,
    pub category: Category,
    pub mtime_ms: i64,
    /// Размер файла в байтах (0 — неизвестно).
    pub size: u64,
    pub score: f64,
    pub snippet: String,
    /// Сколько всего одинаковых по содержимому файлов нашлось (1 — копий нет).
    pub copies: usize,
    /// Пути остальных копий (не больше [`MAX_DUPLICATE_PATHS`]).
    pub duplicate_paths: Vec<String>,
    /// Сколько всего версий файла (имя с маркером копии в той же папке; 1 — версий нет).
    pub versions: usize,
    /// Пути остальных версий (не больше [`MAX_DUPLICATE_PATHS`]).
    pub version_paths: Vec<String>,
    /// Сколько писем в треде (для почты; 1 — одно письмо).
    pub thread: usize,
    /// Пути остальных писем треда (не больше [`MAX_DUPLICATE_PATHS`]).
    pub thread_paths: Vec<String>,
    /// Сниппет без разметки (безопасен для XML/GUI).
    pub snippet_plain: String,
    /// Байтовый диапазон подсветки в `snippet_plain`.
    pub snippet_highlight: Option<(usize, usize)>,
}

/// Сколько путей копий хранить в результате (остальные видны только в `copies`).
pub const MAX_DUPLICATE_PATHS: usize = 10;

/// Стабильный хеш содержимого (FNV-1a 64): не зависит от версии Rust и платформы.
pub(crate) fn content_hash(content: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for byte in content.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Инвертированный индекс в памяти.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Index {
    docs: Vec<Document>,
    postings: HashMap<String, Vec<Posting>>,
    /// Хеши содержимого (0 — пустое содержимое, такие документы не схлопываются).
    #[serde(default)]
    hashes: Vec<u64>,
    /// Длина содержимого в токенах (сохраняется в снимке и используется при
    /// пересчёте длин для старых снимков; в текущей модели ранжирования не участвует).
    #[serde(default)]
    doc_len: Vec<u32>,
}

impl Index {
    /// Длины документов по постингам (fallback для снимков старого формата):
    /// суммарное число вхождений всех терминов в содержимое = число токенов.
    fn lengths_from_postings(postings: &HashMap<String, Vec<Posting>>, docs: usize) -> Vec<u32> {
        let mut len = vec![0u32; docs];
        for list in postings.values() {
            for p in list {
                if let Some(slot) = len.get_mut(p.doc as usize) {
                    *slot = slot.saturating_add(p.content);
                }
            }
        }
        len
    }

    /// Сериализует только постинги и хеши содержимого (документы остаются в `index.bin`).
    pub fn write_postings<W: std::io::Write>(&self, writer: W) -> std::io::Result<()> {
        #[derive(serde::Serialize)]
        struct PostingsRef<'a> {
            postings: &'a HashMap<String, Vec<Posting>>,
            hashes: &'a [u64],
            doc_len: &'a [u32],
        }
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .serialize_into(
                writer,
                &PostingsRef {
                    postings: &self.postings,
                    hashes: &self.hashes,
                    doc_len: &self.doc_len,
                },
            )
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Восстанавливает индекс из постингов (`postings.bin`) и документов (`index.bin`).
    ///
    /// Возвращает `None`, если число хешей не совпадает с числом документов (снимок от
    /// другого поколения/повреждён).
    pub fn read_postings<R: std::io::Read>(
        docs: Vec<Document>,
        reader: R,
        limit: u64,
    ) -> Option<Self> {
        #[derive(serde::Deserialize)]
        struct PostingsOwned {
            postings: HashMap<String, Vec<Posting>>,
            hashes: Vec<u64>,
            #[serde(default)]
            doc_len: Vec<u32>,
        }
        let data: PostingsOwned = bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .with_limit(limit)
            .deserialize_from(reader)
            .ok()?;
        if data.hashes.len() != docs.len() {
            return None;
        }
        // P0-1 (docs/architecture-review-3.md): повреждённый, но декодируемый снимок не
        // должен выводить за границы `docs` (паника в `Index::doc`) и ломать бинарный
        // поиск. Проверяем, что каждый `Posting.doc` внутри диапазона и постинги
        // по-прежнему отсортированы по `doc` (на это опирается `posting()`).
        let n = docs.len();
        for list in data.postings.values() {
            let mut prev: Option<u32> = None;
            for p in list {
                if (p.doc as usize) >= n {
                    return None;
                }
                if prev.is_some_and(|prev_doc| prev_doc >= p.doc) {
                    return None;
                }
                prev = Some(p.doc);
            }
        }
        let doc_len = if data.doc_len.len() == docs.len() {
            data.doc_len
        } else {
            Self::lengths_from_postings(&data.postings, docs.len())
        };
        Some(Self {
            docs,
            postings: data.postings,
            hashes: data.hashes,
            doc_len,
        })
    }
}

impl Index {
    /// Строит индекс по документам (порядок документов = порядок `doc.id`).
    pub fn build(docs: Vec<Document>) -> Self {
        let mut postings: HashMap<String, Vec<Posting>> = HashMap::new();
        let hashes: Vec<u64> = docs
            .iter()
            .map(|d| {
                if d.content.is_empty() {
                    0
                } else {
                    content_hash(&d.content)
                }
            })
            .collect();
        let mut doc_len: Vec<u32> = Vec::with_capacity(docs.len());
        for (i, doc) in docs.iter().enumerate() {
            // Собираем постинги через временный «builder» с Vec, а в окончательный
            // компактный вид (`Option<Box<[u32]>>`) переводим на вставке.
            let mut per_term: HashMap<String, TermPosting> = HashMap::new();

            // Имя файла не индексируем, если оно дублирует заголовок (email: тема в
            // `file_name` и `title`) или это web-документ, где `file_name` = полный URL
            // (он же в `path`) — иначе текст учитывается дважды (P1-4 из
            // docs/architecture-review-3.md).
            let name_duplicates_title = doc
                .title
                .as_deref()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case(doc.file_name.trim()));
            if doc.category != Category::Web && !name_duplicates_title {
                for tok in tokenize_stemmed(&doc.file_name) {
                    let p = per_term.entry(tok.term).or_default();
                    p.name += 1;
                    p.name_pos.push(tok.position);
                }
            }
            if let Some(title) = &doc.title {
                for tok in tokenize_stemmed(title) {
                    per_term.entry(tok.term).or_default().title += 1;
                }
            }
            // Каталоги пути (без имени файла): GDS ищет и по пути (см. docs/calibration.md).
            // Слишком короткие токены (буква диска, односимвольные каталоги) в путь не
            // берём — они дают шум и раздувают idf без пользы (P2-7).
            for tok in tokenize_stemmed(directory_part(&doc.path)) {
                if tok.term.chars().count() < 2 {
                    continue;
                }
                per_term.entry(tok.term).or_default().path += 1;
            }
            let mut content_tokens = 0u32;
            for tok in tokenize_stemmed(&doc.content) {
                content_tokens = content_tokens.saturating_add(1);
                let p = per_term.entry(tok.term).or_default();
                p.content += 1;
                p.content_pos.push(tok.position);
            }
            doc_len.push(content_tokens);

            for (term, p) in per_term {
                postings.entry(term).or_default().push(Posting {
                    doc: i as u32,
                    name: p.name,
                    title: p.title,
                    path: p.path,
                    content: p.content,
                    name_pos: (!p.name_pos.is_empty()).then(|| p.name_pos.into_boxed_slice()),
                    content_pos: (!p.content_pos.is_empty())
                        .then(|| p.content_pos.into_boxed_slice()),
                });
            }
        }
        Index {
            docs,
            postings,
            hashes,
            doc_len,
        }
    }

    /// Число документов в индексе.
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    /// Пуст ли индекс.
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Доступ к документам (для CLI/тестов).
    pub fn documents(&self) -> &[Document] {
        &self.docs
    }

    fn doc(&self, id: u32) -> &Document {
        &self.docs[id as usize]
    }

    /// Вхождение термина в конкретном документе (postings отсортированы по doc).
    fn posting(&self, doc: u32, term: &str) -> Option<&Posting> {
        let list = self.postings.get(term)?;
        list.binary_search_by_key(&doc, |p| p.doc)
            .ok()
            .map(|i| &list[i])
    }

    /// Выполняет поиск.
    pub fn search(&self, query: &str, opts: &SearchOptions) -> Vec<SearchHit> {
        self.search_with_total(query, opts).0
    }

    /// Поиск с общим числом совпадений (до лимита и схлопывания копий) —
    /// для `count` в HTTP-API, как в GDS.
    ///
    /// Если обычный поиск ничего не нашёл, пробуем «по части имени»: ввод
    /// `Доброква` находит `…Доброквашин…` (частичное совпадение по имени/заголовку).
    pub fn search_with_total(&self, query: &str, opts: &SearchOptions) -> (Vec<SearchHit>, usize) {
        let (hits, total) = self.search_with_total_inner(query, opts);
        if hits.is_empty()
            && let Some((fallback, count)) = self.name_contains_fallback(query, opts)
        {
            return (fallback, count);
        }
        (hits, total)
    }

    /// Раскрывает термины запроса в варианты: точное слово или все слова индекса с этим
    /// префиксом (частичный ввод: «Доброква» → «доброквашин»). Ограничение — 64 варианта.
    fn expand_groups(&self, terms: &[String]) -> Vec<Vec<String>> {
        const MAX_VARIANTS: usize = 64;
        terms
            .iter()
            .map(|term| {
                if self.postings.contains_key(term) {
                    return vec![term.clone()];
                }
                let mut variants: Vec<String> = self
                    .postings
                    .keys()
                    .filter(|k| k.starts_with(term.as_str()))
                    .take(MAX_VARIANTS)
                    .cloned()
                    .collect();
                variants.sort();
                variants
            })
            .collect()
    }

    /// Документы, содержащие любой из вариантов группы (объединение постингов).
    fn group_docs(&self, variants: &[String]) -> Vec<u32> {
        let mut docs: Vec<u32> = Vec::new();
        for v in variants {
            if let Some(list) = self.postings.get(v) {
                docs.extend(list.iter().map(|p| p.doc));
            }
        }
        docs.sort_unstable();
        docs.dedup();
        docs
    }

    fn search_with_total_inner(
        &self,
        query: &str,
        opts: &SearchOptions,
    ) -> (Vec<SearchHit>, usize) {
        let pq = parse(query);
        if !pq.has_conditions() {
            return (Vec::new(), 0);
        }

        // Префиксное раскрытие терминов: «Доброква» находит «Доброквашин» в тексте/имени.
        let groups = self.expand_groups(&pq.terms);
        if groups.iter().any(|g| g.is_empty()) {
            return (Vec::new(), 0);
        }

        // Быстрый путь: одно точное слово без фраз/фильтров. Идём прямо по posting-списку —
        // не нужно пересечение и бинарный поиск на каждый документ.
        let single_term_only = groups.len() == 1
            && groups[0].len() == 1
            && pq.phrases.is_empty()
            && pq.excludes.is_empty()
            && pq.negative_filters.is_empty()
            && pq.email_fields.is_empty()
            && pq.filetype.is_none()
            && pq.under.is_none()
            && pq.in_dir.is_none()
            && pq.site.is_none()
            && pq.category.is_none();
        if single_term_only {
            let term = &groups[0][0];
            let list = self
                .postings
                .get(term)
                .expect("точный термин есть в индексе");
            let total = list.len();
            let idf = self.idf(term);
            let mut scored: Vec<(u32, f64)> = list
                .iter()
                .map(|p| (p.doc, idf * self.field_score(p)))
                .collect();
            if opts.ranking == Ranking::Recency {
                scored.sort_by(|a, b| {
                    self.doc(b.0)
                        .mtime_ms
                        .cmp(&self.doc(a.0).mtime_ms)
                        .then_with(|| self.doc(a.0).path.cmp(&self.doc(b.0).path))
                });
            } else {
                scored.sort_by(|a, b| {
                    b.1.partial_cmp(&a.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| self.doc(a.0).path.cmp(&self.doc(b.0).path))
                        .then_with(|| self.doc(b.0).mtime_ms.cmp(&self.doc(a.0).mtime_ms))
                });
            }
            let hits = self.collect_hits(scored, &pq, opts);
            return (hits, total);
        }

        // Кандидаты: пересечение документов по группам терминов (варианты префикса —
        // объединение) и по точным терминам фраз. Начинаем с самых коротких списков.
        let mut group_docs: Vec<Vec<u32>> = groups.iter().map(|g| self.group_docs(g)).collect();
        for ph in &pq.phrases {
            for term in ph {
                let Some(list) = self.postings.get(term) else {
                    return (Vec::new(), 0);
                };
                group_docs.push(posting_docs_into(list));
            }
        }
        group_docs.sort_by_key(|d| d.len());
        // Запрос из одних фильтров (без терминов) — кандидаты: все документы.
        let mut docs: Vec<u32> = if let Some(first) = group_docs.first() {
            let mut d = first.clone();
            for list in &group_docs[1..] {
                if d.is_empty() {
                    return (Vec::new(), 0);
                }
                intersect_docs_in_place(&mut d, list);
            }
            d
        } else {
            (0..self.docs.len() as u32).collect()
        };

        // Исключения (оператор `-`).
        for ex in &pq.excludes {
            if let Some(list) = self.postings.get(ex) {
                let set: HashSet<u32> = list.iter().map(|p| p.doc).collect();
                docs.retain(|d| !set.contains(d));
            }
        }

        // Фильтры и фразы.
        docs.retain(|&d| self.matches_filters(d, &pq) && self.matches_phrases(d, &pq));
        let total = docs.len();

        let hits = match opts.ranking {
            Ranking::Relevance => {
                let mut scored: Vec<(u32, f64)> = docs
                    .into_iter()
                    .map(|d| {
                        let (mut score, chosen) = self.score_groups(d, &groups, &pq);
                        if chosen.len() >= 2 {
                            score += self.proximity_bonus(d, &chosen);
                        }
                        (d, score)
                    })
                    .collect();
                scored.sort_by(|a, b| {
                    b.1.partial_cmp(&a.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| self.doc(a.0).path.cmp(&self.doc(b.0).path))
                        .then_with(|| self.doc(b.0).mtime_ms.cmp(&self.doc(a.0).mtime_ms))
                });
                self.collect_hits(scored, &pq, opts)
            }
            Ranking::Recency => {
                // В режиме «по дате» баллы не нужны — не считаем score вовсе.
                docs.sort_by(|&a, &b| {
                    self.doc(b)
                        .mtime_ms
                        .cmp(&self.doc(a).mtime_ms)
                        .then_with(|| self.doc(a).path.cmp(&self.doc(b).path))
                });
                let ordered: Vec<(u32, f64)> = docs.into_iter().map(|d| (d, 0.0)).collect();
                self.collect_hits(ordered, &pq, opts)
            }
        };
        (hits, total)
    }

    /// Превращает упорядоченные пары в результаты, отбрасывая дубли путей и обрезая до лимита.
    ///
    /// Группы управляются независимыми флагами [`SearchOptions`]:
    /// - `dedupe_copies` — побайтово одинаковые файлы (`copies`, `duplicate_paths`);
    /// - `group_versions` — версии из одной папки (`Отчёт (1).docx`) → `versions`;
    /// - `group_threads` — письма одной темы (`Re: …`) → `thread`.
    ///
    /// Счётчики групп считаются по **всем** кандидатам, а не только по попавшим в
    /// выборку: копия/версия/письмо за `limit` всё равно увеличивает счётчик у
    /// выбранного представителя. Новые группы после заполнения лимита не заводятся —
    /// их представителя в результате всё равно нет.
    fn collect_hits(
        &self,
        ordered: Vec<(u32, f64)>,
        pq: &ParsedQuery,
        opts: &SearchOptions,
    ) -> Vec<SearchHit> {
        let limit = opts.limit;
        let mut seen_paths: HashSet<&str> = HashSet::new();
        let mut by_hash: HashMap<u64, usize> = HashMap::new();
        let mut by_version: HashMap<String, usize> = HashMap::new();
        let mut by_thread: HashMap<String, usize> = HashMap::new();
        let mut hits: Vec<SearchHit> = Vec::new();
        for (d, score) in ordered {
            let doc = self.doc(d);
            if !seen_paths.insert(doc.path.as_str()) {
                continue;
            }
            let full = hits.len() >= limit;
            let hash = self.hashes.get(d as usize).copied().unwrap_or(0);
            if opts.dedupe_copies
                && hash != 0
                && let Some(&idx) = by_hash.get(&hash)
            {
                let hit = &mut hits[idx];
                hit.copies += 1;
                if hit.duplicate_paths.len() < MAX_DUPLICATE_PATHS {
                    hit.duplicate_paths.push(doc.path.clone());
                }
                continue;
            }
            // Версии: то же имя без маркера копии («Отчёт (1).docx», «Отчёт - копия.docx»)
            // в той же папке. Содержимое при этом отличается — это не побайтовые копии.
            // Ключ (с аллокациями) нужен, только пока есть место в выборке (заводим
            // представителя) или пока есть показанные группы, куда кандидат может попасть.
            let version_key = if opts.group_versions && (!full || !by_version.is_empty()) {
                version_group_key(&doc.path, &doc.file_name)
            } else {
                None
            };
            if let Some(key) = &version_key
                && let Some(&idx) = by_version.get(key)
            {
                let hit = &mut hits[idx];
                hit.versions += 1;
                if hit.version_paths.len() < MAX_DUPLICATE_PATHS {
                    hit.version_paths.push(doc.path.clone());
                }
                continue;
            }
            // Треды почты: «Re: Бюджет», «Fwd: Бюджет» и «Бюджет» — одна цепочка.
            let thread_key = if opts.group_threads && (!full || !by_thread.is_empty()) {
                thread_group_key(doc)
            } else {
                None
            };
            if let Some(key) = &thread_key
                && let Some(&idx) = by_thread.get(key)
            {
                let hit = &mut hits[idx];
                hit.thread += 1;
                if hit.thread_paths.len() < MAX_DUPLICATE_PATHS {
                    hit.thread_paths.push(doc.path.clone());
                }
                continue;
            }
            if full {
                continue;
            }
            if let Some(key) = version_key {
                by_version.insert(key, hits.len());
            }
            if let Some(key) = thread_key {
                by_thread.insert(key, hits.len());
            }
            if hash != 0 {
                by_hash.insert(hash, hits.len());
            }
            hits.push(self.make_hit(d, doc, score, pq));
        }
        hits
    }

    /// Считает балл документа: Σ по терминам `idf(term) × (веса полей × насыщение tf)`.
    ///
    /// Вклад вхождения в документ по полям (без IDF): имя/заголовок насыщаются
    /// `tf/(tf+1)`, содержимое — BM25 с нормализацией на длину документа.
    fn field_score(&self, p: &Posting) -> f64 {
        W_NAME * tf_saturate(p.name)
            + W_TITLE * tf_saturate(p.title)
            + W_PATH * tf_saturate(p.path)
            + W_CONTENT * content_saturate(p.content)
    }

    /// Балл документа с учётом групп-вариантов префикса: по каждой группе берётся
    /// лучший вариант. Возвращает (балл, выбранные термины для бонуса близости).
    fn score_groups(
        &self,
        doc: u32,
        groups: &[Vec<String>],
        pq: &ParsedQuery,
    ) -> (f64, Vec<String>) {
        let mut total = 0.0;
        let mut chosen: Vec<String> = Vec::with_capacity(groups.len());
        for group in groups {
            let mut best: Option<(f64, &String)> = None;
            for term in group {
                if let Some(p) = self.posting(doc, term) {
                    let value = self.idf(term) * self.field_score(p);
                    if best.is_none_or(|(b, _)| value > b) {
                        best = Some((value, term));
                    }
                }
            }
            if let Some((value, term)) = best {
                total += value;
                chosen.push(term.clone());
            }
        }
        // Термины фраз учитываются как раньше.
        for ph in &pq.phrases {
            for term in ph {
                if let Some(p) = self.posting(doc, term) {
                    total += self.idf(term) * self.field_score(p);
                }
            }
        }
        (total, chosen)
    }

    /// IDF (`ln(1 + N/(1+df))`) снижает вклад частых слов; насыщение частоты мешает
    /// документу с тысячей повторов подавлять релевантный документ с одним. Содержимое
    /// ранжируется по сырому tf (без нормировки на длину) — так калибровано по GDS
    /// (`docs/calibration.md`).
    ///
    /// Обратная документная частота термина: `ln(1 + N/(1+df))`.
    fn idf(&self, term: &str) -> f64 {
        let df = self.postings.get(term).map(Vec::len).unwrap_or(0) as f64;
        let n = self.docs.len() as f64;
        (1.0 + n / (1.0 + df)).ln()
    }

    /// Бонус за близость терминов в содержимом: чем короче окно, охватывающее все
    /// термины запроса, тем выше балл. Работает только если у всех терминов есть
    /// позиции в содержимом (иначе 0).
    fn proximity_bonus(&self, doc: u32, terms: &[String]) -> f64 {
        let n = terms.len();
        if n < 2 {
            return 0.0;
        }
        let mut events: Vec<(u32, usize)> = Vec::new();
        for (ti, term) in terms.iter().enumerate() {
            let Some(posting) = self.posting(doc, term) else {
                return 0.0;
            };
            let Some(positions) = posting.content_pos.as_deref() else {
                return 0.0;
            };
            for &pos in positions {
                events.push((pos, ti));
            }
        }
        events.sort_unstable();

        let mut counts = vec![0usize; n];
        let mut covered = 0usize;
        let mut best = u32::MAX;
        let mut left = 0usize;
        for right in 0..events.len() {
            let ti = events[right].1;
            if counts[ti] == 0 {
                covered += 1;
            }
            counts[ti] += 1;
            while covered == n {
                let span = events[right].0 - events[left].0;
                best = best.min(span);
                let lt = events[left].1;
                counts[lt] -= 1;
                if counts[lt] == 0 {
                    covered -= 1;
                }
                left += 1;
            }
        }
        if best == u32::MAX {
            0.0
        } else {
            // Близость — мягкий сигнал, а не основной фактор: масштабируем средним idf
            // термов, чтобы бонус был сопоставим с вкладом одного термина в содержимое
            // (≤ idf), а не фиксированные 10, которые перебивали частоту (P1-5 из
            // docs/architecture-review-3.md).
            let idf_avg = terms.iter().map(|t| self.idf(t)).sum::<f64>() / n as f64;
            PROXIMITY_WEIGHT * idf_avg / (1.0 + f64::from(best))
        }
    }

    /// Проверяет фильтры-операторы.
    fn matches_filters(&self, doc: u32, pq: &ParsedQuery) -> bool {
        let d = self.doc(doc);
        if let Some(category) = &pq.category
            && !category_matches(d.category.as_xml_str(), category)
        {
            return false;
        }
        if let Some(ft) = &pq.filetype
            && !filetype_matches(&d.file_name, ft)
        {
            return false;
        }
        if let Some(under) = &pq.under
            && !path_under(&d.path, under)
        {
            return false;
        }
        if let Some(dir) = &pq.in_dir
            && !parent_matches(&d.path, dir)
        {
            return false;
        }
        if let Some(site) = &pq.site
            && !site_matches(d, site)
        {
            return false;
        }
        // Отрицательные фильтры: если документ под них попадает — исключаем.
        for filter in &pq.negative_filters {
            let excluded = match filter {
                crate::search::query::NegativeFilter::Filetype(ft) => {
                    filetype_matches(&d.file_name, ft)
                }
                crate::search::query::NegativeFilter::Category(category) => {
                    category_matches(d.category.as_xml_str(), category)
                }
                crate::search::query::NegativeFilter::Under(dir) => path_under(&d.path, dir),
                crate::search::query::NegativeFilter::InDir(dir) => parent_matches(&d.path, dir),
                crate::search::query::NegativeFilter::Site(site) => site_matches(d, site),
            };
            if excluded {
                return false;
            }
        }
        // Поля почты: применяются только к письмам; для файлов — не совпадают.
        if !pq.email_fields.is_empty() {
            let Some(em) = &d.email else {
                return false;
            };
            for (field, value) in &pq.email_fields {
                let hay = match field.as_str() {
                    "subject" => &em.subject,
                    "from" => &em.from,
                    "to" => &em.to,
                    "cc" => &em.cc,
                    "bcc" => &em.bcc,
                    _ => continue,
                };
                if !hay.to_lowercase().contains(&value.to_lowercase()) {
                    return false;
                }
            }
        }
        true
    }

    /// Проверяет все фразы запроса (в имени или в содержимом).
    fn matches_phrases(&self, doc: u32, pq: &ParsedQuery) -> bool {
        for ph in &pq.phrases {
            if ph.len() <= 1 {
                continue; // одиночное слово уже проверено пересечением
            }
            if !self.phrase_in(doc, ph, true) && !self.phrase_in(doc, ph, false) {
                return false;
            }
        }
        true
    }

    fn phrase_in(&self, doc: u32, phrase: &[String], in_name: bool) -> bool {
        let Some(first) = self.posting(doc, &phrase[0]) else {
            return false;
        };
        let starts = if in_name {
            first.name_pos.as_deref().unwrap_or(&[])
        } else {
            first.content_pos.as_deref().unwrap_or(&[])
        };
        'outer: for &start in starts {
            for (k, term) in phrase.iter().enumerate().skip(1) {
                let Some(p) = self.posting(doc, term) else {
                    continue 'outer;
                };
                let positions = if in_name {
                    p.name_pos.as_deref().unwrap_or(&[])
                } else {
                    p.content_pos.as_deref().unwrap_or(&[])
                };
                if positions.binary_search(&(start + k as u32)).is_err() {
                    continue 'outer;
                }
            }
            return true;
        }
        false
    }

    /// Запасной поиск «по части имени»: подстрока в имени файла или заголовке.
    ///
    /// Нужен, когда обычный (постинговый) поиск не дал ничего: ввод `Доброква`
    /// должен находить `…Доброквашин…`. Возвращает `None`, если запрос не подходит
    /// (пустой, с операторами `:`/`-`, слишком короткий).
    fn name_contains_fallback(
        &self,
        query: &str,
        opts: &SearchOptions,
    ) -> Option<(Vec<SearchHit>, usize)> {
        let raw = query.trim();
        if raw.len() < 2 || raw.len() > 120 || raw.contains(':') || raw.starts_with('-') {
            return None;
        }
        // (doc, база балла, в имени?, начало, конец) — точные байтовые границы в тексте.
        let mut found: Vec<(u32, f64, bool, usize, usize)> = Vec::new();
        for (idx, doc) in self.docs.iter().enumerate() {
            if let Some((a, b)) = find_ci(&doc.file_name, raw) {
                found.push((idx as u32, 100.0, true, a, b));
                continue;
            }
            if let Some((a, b)) = doc.title.as_deref().and_then(|t| find_ci(t, raw)) {
                found.push((idx as u32, 80.0, false, a, b));
            }
        }
        let total = found.len();
        if total == 0 {
            return None;
        }
        // Раньше совпадение в имени — выше; при равенстве — короче имя.
        found.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| {
                    self.doc(a.0)
                        .file_name
                        .len()
                        .cmp(&self.doc(b.0).file_name.len())
                })
                .then_with(|| self.doc(a.0).path.cmp(&self.doc(b.0).path))
        });
        found.truncate(opts.limit.max(1));
        let hits = found
            .into_iter()
            .map(|(idx, base, in_name, start, end)| {
                let doc = self.doc(idx);
                let source = if in_name {
                    doc.file_name.as_str()
                } else {
                    doc.title.as_deref().unwrap_or(&doc.file_name)
                };
                let (plain, highlight) = Self::name_snippet(source, start, end);
                let marked = match highlight {
                    Some((a, b)) => {
                        format!("{}<b>{}</b>{}", &plain[..a], &plain[a..b], &plain[b..])
                    }
                    None => plain.clone(),
                };
                SearchHit {
                    id: u64::from(idx),
                    path: doc.path.clone(),
                    file_name: doc.file_name.clone(),
                    title: doc.display_title().to_string(),
                    category: doc.category,
                    mtime_ms: doc.mtime_ms,
                    size: doc.size,
                    score: base + 10.0 / (1.0 + start as f64),
                    snippet: marked,
                    copies: 1,
                    duplicate_paths: Vec::new(),
                    versions: 1,
                    version_paths: Vec::new(),
                    thread: 1,
                    thread_paths: Vec::new(),
                    snippet_plain: plain,
                    snippet_highlight: highlight,
                }
            })
            .collect();
        Some((hits, total))
    }

    /// Окно вокруг совпадения в имени/заголовке: (текст, байтовый диапазон подсветки).
    fn name_snippet(source: &str, start: usize, end: usize) -> (String, Option<(usize, usize)>) {
        let from = floor_char_boundary(source, start.saturating_sub(40));
        let to = ceil_char_boundary(source, (end + 40).min(source.len()));
        let prefix = if from > 0 { "…" } else { "" };
        let suffix = if to < source.len() { "…" } else { "" };
        let plain = format!("{prefix}{}{suffix}", &source[from..to]);
        // Переводы строк/табуляция заменяются на пробел (1 байт → 1 байт), границы не смещаются.
        let plain: String = plain
            .chars()
            .map(|c| {
                if matches!(c, '\n' | '\r' | '\t') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let a = prefix.len() + (start - from);
        let b = a + (end - start);
        (plain, Some((a, b)))
    }

    fn make_hit(&self, doc_id: u32, doc: &Document, score: f64, pq: &ParsedQuery) -> SearchHit {
        let snippet = make_snippet(doc, pq);
        SearchHit {
            // `doc_id` = позиция в текущем поколении (а не исторический `doc.id`,
            // который у импортированных документов может иметь «дыры», P2-8).
            id: u64::from(doc_id),
            path: doc.path.clone(),
            file_name: doc.file_name.clone(),
            title: doc.display_title().to_string(),
            category: doc.category,
            mtime_ms: doc.mtime_ms,
            size: doc.size,
            score,
            snippet: snippet.marked,
            copies: 1,
            duplicate_paths: Vec::new(),
            versions: 1,
            version_paths: Vec::new(),
            thread: 1,
            thread_paths: Vec::new(),
            snippet_plain: snippet.plain,
            snippet_highlight: snippet.highlight,
        }
    }
}

/// Пересечение отсортированных списков документов «на месте».
fn intersect_docs_in_place(a: &mut Vec<u32>, b: &[u32]) {
    a.retain(|d| b.binary_search(d).is_ok());
}

/// Ключ группировки тредов почты: тема без префиксов `Re:`/`Fwd:`/`Ответ:`.
///
/// Письма одной темы (в т.ч. ответы и пересылки) считаются одной цепочкой, как в GDS.
pub(crate) fn thread_group_key(doc: &Document) -> Option<String> {
    if doc.category != Category::Email {
        return None;
    }
    let subject = doc.title.as_deref().unwrap_or(&doc.file_name);
    let base = strip_thread_prefixes(subject);
    let base = base.trim().to_lowercase();
    if base.is_empty() { None } else { Some(base) }
}

/// Убирает ведущие `Re:`, `Fwd:`, `Ответ:`, `Пере:` (в любом регистре и повторах).
fn strip_thread_prefixes(subject: &str) -> &str {
    const PREFIXES: &[&str] = &["re:", "fwd:", "fw:", "ответ:", "пере:", "пересл:"];
    let mut s = subject.trim();
    loop {
        let lower = s.to_lowercase();
        let mut stripped = false;
        for prefix in PREFIXES {
            if lower.starts_with(prefix) && s.is_char_boundary(prefix.len()) {
                s = s[prefix.len()..].trim_start();
                stripped = true;
                break;
            }
        }
        if !stripped {
            return s;
        }
    }
}

/// Нормализация пути для сравнения фильтров (в нижний регистр, прямые слэши).
fn normalize_path(p: &str) -> String {
    p.replace('/', "\\").to_lowercase()
}

/// Каталог пути без имени файла (`C:\a\b\f.txt` → `C:\a\b`); для URL — до последнего `/`.
fn directory_part(path: &str) -> &str {
    match path.rsplit_once(['\\', '/']) {
        Some((dir, _)) => dir,
        None => "",
    }
}

/// Ключ группировки версий: папка + имя без маркера копии.
///
/// Группируются только файлы из одной папки (`Отчёт.docx` и `Отчёт (1).docx`), поэтому
/// одноимённые файлы из разных проектов не склеиваются. Для URL (`http://…`) версий нет.
pub(crate) fn version_group_key(path: &str, file_name: &str) -> Option<String> {
    if path.contains("://") {
        return None;
    }
    let dir = path
        .rsplit_once(['\\', '/'])
        .map(|(d, _)| d)
        .unwrap_or_default();
    Some(format!(
        "{}|{}",
        dir.to_lowercase(),
        version_base_name(file_name).to_lowercase()
    ))
}

/// Имя файла без маркеров копии: `Отчёт (1).docx` → `Отчёт.docx`, `report - copy.txt` →
/// `report.txt`, `report_v2.pdf` → `report.pdf`.
fn version_base_name(name: &str) -> String {
    let (stem, ext) = split_name(name);
    format!("{}{}", strip_copy_marker(stem), ext)
}

/// Делит имя на основу и расширение (расширение — до 8 символов без пробелов).
fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 9 && !name[i + 1..].contains(char::is_whitespace) => {
            (&name[..i], &name[i..])
        }
        _ => (name, ""),
    }
}

/// Снимает все хвостовые маркеры копии/версии с основы имени.
fn strip_copy_marker(stem: &str) -> &str {
    let mut current = stem.trim_end();
    while let Some(next) = strip_one_marker(current) {
        current = next;
    }
    current
}

/// Снимает один хвостовой маркер: `" (1)"`, `"(1)"`, `" - копия"`, `" - copy"`,
/// `" копия"`, `" copy"`, `"_v2"`, `" v2"`, `"-v2"`.
fn strip_one_marker(s: &str) -> Option<&str> {
    if s.ends_with(')')
        && let Some(open) = s.rfind('(')
    {
        let inside = &s[open + 1..s.len() - 1];
        if !inside.is_empty() && inside.chars().all(|c| c.is_ascii_digit()) {
            let trimmed = s[..open].trim_end();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    for marker in [" - копия", " - copy", " копия", " copy"] {
        if let Some(rest) = strip_suffix_ci(s, marker)
            && !rest.is_empty()
        {
            return Some(rest);
        }
    }
    // _v2 / v2 / -v2
    let end = s.len();
    let digits_start = s
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_digit())
        .last()
        .map(|(i, _)| i)
        .unwrap_or(end);
    if digits_start < end && end - digits_start <= 2 {
        let version_prefix = &s[..digits_start];
        for marker in ["_v", " v", "-v"] {
            if let Some(rest) = strip_suffix_ci(version_prefix, marker)
                && !rest.is_empty()
            {
                return Some(rest);
            }
        }
    }
    None
}

/// Отрезает суффикс без учёта регистра (в том числе для кириллицы).
fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() || !s.is_char_boundary(s.len() - suffix.len()) {
        return None;
    }
    let tail = &s[s.len() - suffix.len()..];
    if tail.to_lowercase() == suffix.to_lowercase() {
        Some(s[..s.len() - suffix.len()].trim_end())
    } else {
        None
    }
}

/// Doc-идентификаторы из posting-списка (отсортированы по возрастанию `doc`).
fn posting_docs_into(list: &[Posting]) -> Vec<u32> {
    list.iter().map(|p| p.doc).collect()
}

/// Совпадает ли расширение файла с `filetype:` (с учётом алиасов html/htm/xhtml).
fn filetype_matches(file_name: &str, ft: &str) -> bool {
    let ext = extension(file_name);
    if ext == ft {
        return true;
    }
    matches!(
        (ft, ext.as_str()),
        ("html", "htm") | ("html", "xhtml") | ("htm", "html") | ("htm", "xhtml")
    )
}

/// Совпадает ли веб-документ с `site:` (сайт в пути или заголовке).
fn site_matches(doc: &Document, site: &str) -> bool {
    if doc.category != Category::Web {
        return false;
    }
    let in_path = doc.path.to_lowercase().contains(site);
    let in_title = doc
        .title
        .as_deref()
        .map(|t| t.to_lowercase().contains(site))
        .unwrap_or(false);
    in_path || in_title
}

/// Совпадает ли категория документа с фильтром `category:`/`type:`.
///
/// Поддержаны синонимы и множественное число: `file`/`files`, `email`/`mail`,
/// `web`/`history`, `im`/`chat`, `contact`/`contacts`.
fn category_matches(category: &str, filter: &str) -> bool {
    let normalized = match filter {
        "files" => "file",
        "mail" | "emails" => "email",
        "history" | "webpage" | "pages" => "web",
        "chat" | "messages" => "im",
        "contacts" => "contact",
        other => other,
    };
    category.eq_ignore_ascii_case(normalized)
}

/// Находится ли путь внутри каталога `dir` (и его подкаталогов).
/// `dir` может быть абсолютным (`C:\work`) или относительным (`docs`).
fn path_under(path: &str, dir: &str) -> bool {
    let path = normalize_path(path);
    let dir = normalize_path(dir);
    let dir = dir.trim_end_matches('\\');
    if dir.is_empty() {
        return true;
    }
    path == dir
        || path.starts_with(&format!("{dir}\\"))
        || path.contains(&format!("\\{dir}\\"))
        || path.ends_with(&format!("\\{dir}"))
}

/// Совпадает ли родительский каталог пути с `dir` (без подкаталогов).
fn parent_matches(path: &str, dir: &str) -> bool {
    let parent = parent_dir(path);
    let dir = normalize_path(dir);
    let dir = dir.trim_end_matches('\\');
    parent == dir || parent.ends_with(&format!("\\{dir}"))
}

/// Родительский каталог пути (без завершающего слэша).
fn parent_dir(path: &str) -> String {
    let p = path.replace('/', "\\");
    match p.rfind('\\') {
        Some(idx) => p[..idx].to_lowercase(),
        None => String::new(),
    }
}

/// Строит сниппет: окно вокруг первого совпадения термина, с подсветкой `<b>`.
///
/// Сначала пробуем поверхностный термин запроса (точная подсветка), затем стем —
/// на случай словоформы (`reports` в запросе, `report` в тексте).
/// Сниппет результата: разметка для терминала/JSON и безопасные части для XML/GUI.
#[derive(Debug, Clone)]
struct Snippet {
    /// Текст с маркерами `<b>…</b>` (CLI/JSON).
    marked: String,
    /// Тот же текст без маркеров.
    plain: String,
    /// Байтовый диапазон подсветки внутри `plain` (границы символов).
    highlight: Option<(usize, usize)>,
}

fn make_snippet(doc: &Document, pq: &ParsedQuery) -> Snippet {
    let source = if doc.content.trim().is_empty() {
        doc.display_title()
    } else {
        &doc.content
    };
    let found = pq
        .surface
        .iter()
        .chain(pq.terms.iter())
        .find_map(|term| find_ci(source, term));
    let Some((mstart, mend)) = found else {
        let plain = truncate(source, 160);
        return Snippet {
            marked: plain.clone(),
            plain,
            highlight: None,
        };
    };
    let start = floor_char_boundary(source, mstart.saturating_sub(60));
    let end = ceil_char_boundary(source, (mend + 60).min(source.len()));
    let prefix = &source[start..mstart];
    let mid = &source[mstart..mend];
    let suffix = &source[mend..end];
    let leading = if start > 0 { "…" } else { "" };
    let trailing = if end < source.len() { "…" } else { "" };

    let plain = format!("{leading}{prefix}{mid}{suffix}{trailing}");
    let highlight = Some((
        leading.len() + prefix.len(),
        leading.len() + prefix.len() + mid.len(),
    ));
    let marked = format!("{leading}{prefix}<b>{mid}</b>{suffix}{trailing}");

    // Замена управляющих символов на пробел не меняет длину (1 байт → 1 байт),
    // поэтому смещения подсветки остаются валидными.
    Snippet {
        marked: marked.replace(['\r', '\n', '\t'], " "),
        plain: plain.replace(['\r', '\n', '\t'], " "),
        highlight,
    }
}

/// Регистронезависимый поиск `term` в `source`.
///
/// Возвращает **байтовый** диапазон в исходной строке, поэтому границы всегда валидны
/// для нарезки UTF-8. Не собирает список символов всего документа: ASCII-термин ищется
/// по байтовым окнам, юникод — посимвольно с ранним выходом (аллокация только под
/// `term.to_lowercase()`).
fn find_ci(source: &str, term: &str) -> Option<(usize, usize)> {
    if term.is_empty() || term.len() > source.len() {
        return None;
    }

    // Быстрый ASCII-путь: байтовые окна, без allocations на документ.
    if term.is_ascii() {
        let needle = term.as_bytes();
        let hay = source.as_bytes();
        for (start, window) in hay.windows(needle.len()).enumerate() {
            if window.eq_ignore_ascii_case(needle) {
                return Some((start, start + needle.len()));
            }
        }
        return None;
    }

    // Общий юникод-путь: сравниваем lower-case формы посимвольно.
    let term_lower = term.to_lowercase();
    let needle = term_lower.as_bytes();
    'outer: for (start, _) in source.char_indices() {
        let mut ti = 0usize;
        let mut pos = start;
        while ti < needle.len() {
            let Some(c) = source[pos..].chars().next() else {
                continue 'outer;
            };
            for lc in c.to_lowercase() {
                let mut buf = [0u8; 4];
                for &b in lc.encode_utf8(&mut buf).as_bytes() {
                    if ti >= needle.len() || b != needle[ti] {
                        continue 'outer;
                    }
                    ti += 1;
                }
            }
            pos += c.len_utf8();
        }
        return Some((start, pos));
    }
    None
}

fn truncate(s: &str, max_chars: usize) -> String {
    s.chars()
        .take(max_chars)
        .collect::<String>()
        .replace(['\r', '\n', '\t'], " ")
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx.min(s.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Category;
    use crate::indexer::{ScanConfig, scan};
    use std::path::PathBuf;

    fn corpus_index() -> Index {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("corpus");
        let report = scan(&ScanConfig::with_defaults(vec![root]));
        Index::build(report.documents)
    }

    fn names(hits: &[SearchHit]) -> Vec<String> {
        hits.iter().map(|h| h.file_name.clone()).collect()
    }

    #[test]
    fn name_match_outranks_content_match() {
        let idx = corpus_index();
        let hits = idx.search(
            "gadmarc",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        let ns = names(&hits);
        let pos = |n: &str| ns.iter().position(|x| x == n).unwrap();
        assert!(pos("gadmarc_name.txt") < pos("plain_content.txt"));
        assert!(pos("gadmarc_both.txt") < pos("gadmarc_name.txt"));
    }

    #[test]
    fn and_semantics() {
        let idx = corpus_index();
        let hits = idx.search(
            "quarterly report",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(names(&hits), ["report.txt"]);
    }

    #[test]
    fn phrase_match() {
        let idx = corpus_index();
        let hits = idx.search(
            "\"gadmarc quarterly report\"",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(names(&hits), ["report.txt"]);
    }

    #[test]
    fn minus_excludes() {
        let idx = corpus_index();
        let hits = idx.search(
            "gadmarc -three",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        let ns = names(&hits);
        assert!(!ns.iter().any(|n| n == "gadmarc_three.txt"));
        assert!(ns.iter().any(|n| n == "gadmarc_name.txt"));
    }

    #[test]
    fn html_title_is_searchable() {
        let idx = corpus_index();
        let hits = idx.search(
            "webpage",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(names(&hits), ["web_page.html"]);
    }

    #[test]
    fn filetype_filter() {
        let idx = corpus_index();
        let hits = idx.search(
            "gadmarc filetype:html",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(names(&hits), ["web_page.html"]);
    }

    #[test]
    fn under_filter() {
        let idx = corpus_index();
        let hits = idx.search(
            "gadmarc under:docs",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(names(&hits), ["report.txt"]);
    }

    #[test]
    fn empty_query_returns_nothing() {
        let idx = corpus_index();
        assert!(idx.search("   ", &SearchOptions::default()).is_empty());
    }

    #[test]
    fn snippet_highlights_term() {
        let idx = corpus_index();
        let hits = idx.search(
            "buried",
            &SearchOptions {
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(hits[0].file_name, "deep_inside.txt");
        assert!(hits[0].snippet.contains("<b>buried</b>"));
    }

    #[test]
    fn recency_ranking_orders_by_time() {
        let idx = corpus_index();
        let hits = idx.search(
            "gadmarc",
            &SearchOptions {
                ranking: Ranking::Recency,
                limit: 20,
                ..Default::default()
            },
        );
        let times: Vec<i64> = hits.iter().map(|h| h.mtime_ms).collect();
        let mut sorted = times.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(times, sorted);
    }

    #[test]
    fn category_of_hit_is_web_for_html() {
        let idx = corpus_index();
        let hits = idx.search(
            "webpage",
            &SearchOptions {
                limit: 5,
                ..Default::default()
            },
        );
        assert_eq!(hits[0].category, Category::Web);
    }

    #[test]
    fn snippet_highlights_cyrillic_term() {
        let idx = corpus_index();
        let hits = idx.search(
            "отчёт",
            &SearchOptions {
                limit: 5,
                ..Default::default()
            },
        );
        assert!(!hits.is_empty(), "кириллический запрос должен находиться");
        assert!(
            hits.iter().any(|h| h.snippet.contains("<b>")),
            "сниппет должен содержать подсветку без паники"
        );
    }

    #[test]
    fn directory_name_is_searchable_like_gds() {
        // GDS индексирует и ищет по пути: запрос по имени каталога находит файлы
        // (подтверждено COM Query API, см. docs/calibration.md). Ранее ошибочно
        // считалось, что путь не участвует в поиске (oracle §6.7).
        let idx = corpus_index();
        let hits = idx.search(
            "corpus",
            &SearchOptions {
                limit: 50,
                ..Default::default()
            },
        );
        assert!(
            !hits.is_empty(),
            "по имени каталога 'corpus' должны находиться файлы: {:?}",
            names(&hits)
        );
        // Совпадение — по пути, а не по имени файла.
        assert!(
            hits.iter()
                .all(|h| !h.file_name.to_lowercase().contains("corpus")),
            "не ожидалось 'corpus' в именах файлов"
        );
    }

    #[test]
    fn filetype_alias_html_matches_htm() {
        assert!(filetype_matches("page.htm", "html"));
        assert!(filetype_matches("page.HTML", "html"));
        assert!(filetype_matches("page.xhtml", "html"));
        assert!(!filetype_matches("page.txt", "html"));
    }

    #[test]
    fn find_ci_is_case_insensitive_ascii_and_unicode() {
        let s = "Hello WORLD and more";
        let (a, b) = find_ci(s, "world").expect("ASCII без учёта регистра");
        assert_eq!(&s[a..b], "WORLD");

        let s2 = "ЖУРНАЛ Отчёты за год";
        let (a, b) = find_ci(s2, "отчёты").expect("кириллица без учёта регистра");
        assert_eq!(&s2[a..b], "Отчёты");
    }

    #[test]
    fn find_ci_handles_large_text() {
        // Раньше здесь собирался Vec<(usize, char)> на весь документ.
        let mut s = "а".repeat(200_000);
        s.push_str("НУЖНОЕ");
        let (a, b) = find_ci(&s, "нужное").expect("термин в конце большого текста");
        assert_eq!(&s[a..b], "НУЖНОЕ");
    }

    #[test]
    fn find_ci_returns_valid_byte_range() {
        let s = "Квартальный Отчёт за 2026";
        let (a, b) = find_ci(s, "отчёт").expect("найдено без учёта регистра");
        assert_eq!(&s[a..b], "Отчёт");
        assert!(find_ci(s, "нет").is_none());
    }

    fn make_doc(id: u64, name: &str, content: &str) -> crate::core::Document {
        crate::core::Document {
            id,
            path: format!("C:\\t\\{name}"),
            file_name: name.to_string(),
            category: Category::File,
            size: content.len() as u64,
            mtime_ms: 0,
            title: None,
            content: content.to_string(),
            email: None,
        }
    }

    #[test]
    fn category_filter_limits_results() {
        let file = make_doc(0, "notes.txt", "needle in file");
        let mut web = make_doc(1, "page", "needle on page");
        web.category = Category::Web;
        let mut mail = make_doc(2, "mail", "needle in mail");
        mail.category = Category::Email;
        let idx = Index::build(vec![file.clone(), web, mail]);
        let hits = idx.search(
            "needle",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 3);
        let web_only = idx.search(
            "needle category:web",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(web_only.len(), 1);
        assert_eq!(web_only[0].category, Category::Web);
        let mail_only = idx.search(
            "needle type:mail",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(mail_only.len(), 1);
        assert_eq!(mail_only[0].category, Category::Email);
    }

    #[test]
    fn category_aliases() {
        assert!(category_matches("file", "files"));
        assert!(category_matches("email", "mail"));
        assert!(category_matches("web", "history"));
        assert!(!category_matches("web", "file"));
    }

    #[test]
    fn snippet_highlight_is_safe_for_markup() {
        let doc = make_doc(0, "x.txt", "before <b>fake</b> needle after");
        let idx = Index::build(vec![doc]);
        let hits = idx.search(
            "needle",
            &SearchOptions {
                limit: 1,
                ..Default::default()
            },
        );
        let hit = &hits[0];
        assert!(hit.snippet.contains("<b>needle</b>"));
        // Литеральный тег из документа остаётся текстом в безопасном сниппете.
        assert!(hit.snippet_plain.contains("<b>fake</b>"));
        let (a, b) = hit.snippet_highlight.expect("подсветка");
        assert_eq!(&hit.snippet_plain[a..b], "needle");
    }

    /// Калибровка по GDS: порядок содержимого следует сырому числу вхождений термина,
    /// без нормализации на длину документа (см. docs/calibration.md).
    #[test]
    fn content_ranking_follows_raw_term_frequency() {
        let many = make_doc(0, "many.txt", &"zebra ".repeat(30));
        let few_long = make_doc(
            1,
            "few.txt",
            &format!("{} zebra {}", "filler ".repeat(2000), "tail ".repeat(2000)),
        );
        let idx = Index::build(vec![few_long, many]);
        let hits = idx.search(
            "zebra",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].file_name, "many.txt",
            "документ с большим числом вхождений должен быть выше, даже если он длиннее: {hits:?}"
        );
    }

    #[test]
    fn postings_snapshot_keeps_doc_lengths() {
        let docs = vec![
            make_doc(0, "a.txt", "zebra one"),
            make_doc(1, "b.txt", "zebra two three four five"),
        ];
        let idx = Index::build(docs.clone());
        let mut buf = Vec::new();
        idx.write_postings(&mut buf).unwrap();
        let restored =
            Index::read_postings(docs, &buf[..], 64 * 1024 * 1024).expect("снимок читается");
        assert_eq!(restored.doc_len, idx.doc_len);
        let hits = restored.search("zebra", &SearchOptions::default());
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn email_subject_is_not_counted_as_filename() {
        // P1-4: тема письма (file_name == title) не дублируется в поле имени.
        let mut d = make_doc(0, "zebra subject", "body without the word");
        d.title = Some("zebra subject".into());
        d.category = Category::Email;
        let idx = Index::build(vec![d]);
        let list = idx.postings.get("zebra").expect("posting");
        assert!(
            list.iter().all(|p| p.name == 0),
            "тема не должна быть в name"
        );
        assert!(
            list.iter().any(|p| p.title == 1),
            "тема должна быть в title"
        );
    }

    #[test]
    fn hit_id_is_position_not_document_id() {
        // P2-8: у импортированных документов id могут иметь «дыры»; doc_id = позиция.
        let mut a = make_doc(0, "a.txt", "needle one");
        a.id = 100;
        let mut b = make_doc(1, "b.txt", "needle two");
        b.id = 7;
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "needle",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        let ids: Vec<u64> = hits.iter().map(|h| h.id).collect();
        assert!(ids.contains(&0) && ids.contains(&1), "ids: {ids:?}");
    }

    #[test]
    fn web_url_is_counted_once_via_path_not_name() {
        // P1-4: у web file_name = URL; он же в path — считаем только в path.
        let mut d = make_doc(0, "zebra", "content");
        d.path = "https://example.com/zebra".into();
        d.file_name = "https://example.com/zebra".into();
        d.title = Some("Page".into());
        d.category = Category::Web;
        let idx = Index::build(vec![d]);
        // Хост из URL попадает в поле пути и не дублируется в имени.
        let list = idx.postings.get("exampl").expect("posting хоста");
        assert!(
            list.iter().all(|p| p.name == 0),
            "URL не должен быть в name"
        );
        assert!(
            list.iter().any(|p| p.path >= 1),
            "хост URL должен быть в path"
        );
    }

    #[test]
    fn postings_snapshot_rejects_corrupt_bounds_and_order() {
        // Зеркало раскладки `PostingsOwned`/`Posting` для ручной сборки «плохого» снимка.
        #[derive(serde::Serialize)]
        struct BadPosting {
            doc: u32,
            name: u32,
            title: u32,
            path: u32,
            content: u32,
            name_pos: Option<Box<[u32]>>,
            content_pos: Option<Box<[u32]>>,
        }
        #[derive(serde::Serialize)]
        struct BadSnapshot {
            postings: HashMap<String, Vec<BadPosting>>,
            hashes: Vec<u64>,
            doc_len: Vec<u32>,
        }
        fn encode(postings: HashMap<String, Vec<BadPosting>>) -> Vec<u8> {
            let snap = BadSnapshot {
                postings,
                hashes: vec![0],
                doc_len: vec![1],
            };
            let mut buf = Vec::new();
            bincode::DefaultOptions::new()
                .with_fixint_encoding()
                .serialize_into(&mut buf, &snap)
                .unwrap();
            buf
        }
        fn p(doc: u32) -> BadPosting {
            BadPosting {
                doc,
                name: 0,
                title: 0,
                path: 0,
                content: 1,
                name_pos: None,
                content_pos: Some(vec![0].into_boxed_slice()),
            }
        }
        let docs = || vec![make_doc(0, "a.txt", "zebra one")];

        // doc за пределами списка документов — паника в `Index::doc` без проверки.
        let out_of_range = encode(HashMap::from([("zebra".to_string(), vec![p(5)])]));
        assert!(
            Index::read_postings(docs(), &out_of_range[..], 1 << 20).is_none(),
            "снимок с doc вне диапазона должен отклоняться"
        );

        // Постинги не отсортированы по doc — ломают бинарный поиск.
        let unsorted = encode(HashMap::from([("zebra".to_string(), vec![p(0), p(0)])]));
        assert!(
            Index::read_postings(docs(), &unsorted[..], 1 << 20).is_none(),
            "несортированные постинги должны отклоняться"
        );

        // Корректный снимок по-прежнему читается.
        let ok = encode(HashMap::from([("zebra".to_string(), vec![p(0)])]));
        assert!(Index::read_postings(docs(), &ok[..], 1 << 20).is_some());
    }

    #[test]
    fn partial_name_finds_file() {
        // Ввод части имени находит файл: «Доброква» → «…Доброквашин…».
        let doc = make_doc(0, "Свод_БДР_Доходы_Доброквашин.xlsx", "");
        let other = make_doc(1, "другой.txt", "текст без совпадений");
        let idx = Index::build(vec![doc, other]);
        let hits = idx.search(
            "Доброква",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1, "должен найтись по части имени: {hits:?}");
        assert!(hits[0].file_name.contains("Доброквашин"));
        let (a, b) = hits[0].snippet_highlight.expect("подсветка");
        assert_eq!(&hits[0].snippet_plain[a..b], "Доброква");
    }

    #[test]
    fn partial_word_in_content_finds_file() {
        // Префикс слова в тексте тоже находит документ: «Доброква» → «Доброквашин».
        let idx = Index::build(vec![make_doc(0, "x.txt", "Иванов Доброквашин подписал")]);
        let hits = idx.search("Доброква", &SearchOptions::default());
        assert_eq!(hits.len(), 1, "должен найтись по части слова: {hits:?}");
        let (a, b) = hits[0].snippet_highlight.expect("подсветка");
        assert_eq!(&hits[0].snippet_plain[a..b], "Доброква");
    }

    #[test]
    fn negative_filters_exclude_documents() {
        let mut pdf = make_doc(1, "b.pdf", "needle in pdf");
        pdf.category = Category::File;
        let mut web = make_doc(2, "page", "needle on page");
        web.category = Category::Web;
        let other = make_doc(3, "other.txt", "без искомого слова");
        let idx = Index::build(vec![
            make_doc(0, "a.txt", "needle in text"),
            pdf,
            web,
            other,
        ]);

        let hits = idx.search(
            "needle -filetype:pdf",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert!(
            hits.iter().all(|h| h.file_name != "b.pdf"),
            "PDF не исключён"
        );

        let hits = idx.search(
            "needle -category:web",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert!(hits.iter().all(|h| h.category != Category::Web));

        // Запрос только из исключений: все документы, кроме содержащих слово.
        let hits = idx.search(
            "-needle",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1, "остаться должен только other.txt: {hits:?}");
        assert_eq!(hits[0].file_name, "other.txt");
    }

    #[test]
    fn cjk_phrase_is_found() {
        let doc = make_doc(0, "zh.txt", "中文搜索 тест");
        let idx = Index::build(vec![doc]);
        for query in ["\"搜索\"", "\"中文搜索\"", "搜索"] {
            let hits = idx.search(
                query,
                &SearchOptions {
                    limit: 5,
                    ..Default::default()
                },
            );
            assert_eq!(
                hits.len(),
                1,
                "запрос {query} должен найти документ: {hits:?}"
            );
        }
    }

    #[test]
    fn proximity_bonus_prefers_close_terms() {
        let close = make_doc(0, "close.txt", "alpha beta gamma delta");
        let far = make_doc(
            1,
            "far.txt",
            "alpha one two three four five six seven eight nine beta",
        );
        let idx = Index::build(vec![close, far]);
        let hits = idx.search(
            "alpha beta",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].file_name, "close.txt",
            "близкие термины должны ранжироваться выше"
        );
    }

    #[test]
    fn version_markers_are_stripped() {
        for (name, base) in [
            ("Отчёт (1).docx", "Отчёт.docx"),
            ("Отчёт(2).docx", "Отчёт.docx"),
            ("report - copy.txt", "report.txt"),
            ("report - копия.txt", "report.txt"),
            ("report копия.txt", "report.txt"),
            ("report_v2.txt", "report.txt"),
            ("report v3.txt", "report.txt"),
            ("report-v4.txt", "report.txt"),
            ("plain.txt", "plain.txt"),
            ("archive.tar.gz", "archive.tar.gz"),
        ] {
            assert_eq!(version_base_name(name), base, "имя: {name}");
        }
    }

    #[test]
    fn same_folder_versions_are_collapsed() {
        let a = make_doc(0, "report.txt", "first revision of the report");
        let b = make_doc(1, "report (1).txt", "second revision with more words");
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "revision",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(
            hits.len(),
            1,
            "версии в одной папке должны схлопнуться: {hits:?}"
        );
        assert_eq!(hits[0].versions, 2);
        assert_eq!(hits[0].copies, 1);
        assert_eq!(hits[0].version_paths.len(), 1);
    }

    #[test]
    fn versions_in_different_folders_are_kept() {
        let mut a = make_doc(0, "report.txt", "revision one");
        let mut b = make_doc(1, "report (1).txt", "revision two");
        a.path = "C:\\one\\report.txt".into();
        b.path = "C:\\two\\report (1).txt".into();
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "revision",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.versions == 1));
    }

    #[test]
    fn versions_grouped_even_when_copies_not_deduped() {
        // `--all-copies` (dedupe_copies=false) больше не отключает группировку версий.
        let a = make_doc(0, "report.txt", "first revision of the report");
        let b = make_doc(1, "report (1).txt", "second revision with more words");
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "revision",
            &SearchOptions {
                limit: 10,
                dedupe_copies: false,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1, "версии должны схлопнуться: {hits:?}");
        assert_eq!(hits[0].versions, 2);
        assert_eq!(hits[0].copies, 1);
    }

    #[test]
    fn version_count_includes_versions_beyond_limit() {
        // Представитель в выборке, версия — за `limit`: счётчик всё равно полный.
        let a = make_doc(0, "report.txt", "revision revision revision one");
        let b = make_doc(1, "report (1).txt", "revision two");
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "revision",
            &SearchOptions {
                limit: 1,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].versions, 2, "{hits:?}");
        assert_eq!(hits[0].version_paths.len(), 1);
    }

    #[test]
    fn threads_can_be_disabled_separately() {
        let idx = Index::build(vec![mail_doc(0, "Re: Бюджет"), mail_doc(1, "Fwd: Бюджет")]);
        let grouped = idx.search(
            "бюджет",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(grouped.len(), 1, "{grouped:?}");
        assert_eq!(grouped[0].thread, 2);
        let separate = idx.search(
            "бюджет",
            &SearchOptions {
                limit: 10,
                group_threads: false,
                ..Default::default()
            },
        );
        assert_eq!(separate.len(), 2, "{separate:?}");
        assert!(separate.iter().all(|h| h.thread == 1));
    }

    #[test]
    fn version_group_key_is_case_insensitive_for_dir() {
        let k1 = version_group_key("C:\\Docs\\Report.txt", "Report.txt").unwrap();
        let k2 = version_group_key("c:\\docs\\report (1).txt", "report (1).txt").unwrap();
        assert_eq!(k1, k2);
        assert!(version_group_key("https://example.com/page", "page").is_none());
    }

    #[test]
    fn thread_prefixes_are_stripped() {
        assert_eq!(strip_thread_prefixes("Re: Бюджет"), "Бюджет");
        assert_eq!(strip_thread_prefixes("Fwd: Re: Бюджет"), "Бюджет");
        assert_eq!(strip_thread_prefixes("RE:  Отчёт"), "Отчёт");
        assert_eq!(strip_thread_prefixes("Ответ: План"), "План");
        assert_eq!(strip_thread_prefixes("Бюджет"), "Бюджет");
    }

    fn mail_doc(id: u64, subject: &str) -> crate::core::Document {
        crate::core::Document {
            id,
            path: format!("tb://profile#{id}"),
            file_name: subject.to_string(),
            category: Category::Email,
            size: 10,
            mtime_ms: 0,
            title: Some(subject.to_string()),
            content: format!("subject: {subject}\nтело письма про бюджет"),
            email: None,
        }
    }

    #[test]
    fn email_threads_are_grouped() {
        let mut other = mail_doc(3, "Другая тема");
        other.content = "другое письмо".into();
        let idx = Index::build(vec![
            mail_doc(0, "Re: Бюджет"),
            mail_doc(1, "Fwd: Бюджет"),
            mail_doc(2, "Бюджет"),
            other,
            make_doc(4, "budget.txt", "бюджет в файле"),
        ]);
        let hits = idx.search(
            "бюджет",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2, "ожидался тред + файл: {hits:?}");
        let thread = hits
            .iter()
            .find(|h| h.category == Category::Email)
            .expect("письмо должно быть");
        assert_eq!(thread.thread, 3);
        assert_eq!(thread.thread_paths.len(), 2);
        let file = hits
            .iter()
            .find(|h| h.category != Category::Email)
            .expect("файл должен быть");
        assert_eq!(file.thread, 1);
    }

    #[test]
    fn identical_copies_are_collapsed() {
        let a = make_doc(0, "a.txt", "duplicate payload here");
        let b = make_doc(1, "b.txt", "duplicate payload here");
        let c = make_doc(2, "c.txt", "other text");
        let idx = Index::build(vec![a, b, c]);
        let hits = idx.search(
            "duplicate",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1, "копии должны схлопнуться: {hits:?}");
        assert_eq!(hits[0].copies, 2);
        assert_eq!(hits[0].duplicate_paths.len(), 1);
        assert!(hits[0].duplicate_paths[0].ends_with("b.txt"));
    }

    #[test]
    fn copies_are_kept_when_dedupe_disabled() {
        let a = make_doc(0, "a.txt", "duplicate payload here");
        let b = make_doc(1, "b.txt", "duplicate payload here");
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "duplicate",
            &SearchOptions {
                limit: 10,
                dedupe_copies: false,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.copies == 1));
    }

    #[test]
    fn empty_documents_are_not_collapsed() {
        let a = make_doc(0, "empty1.txt", "");
        let b = make_doc(1, "empty2.txt", "");
        let idx = Index::build(vec![a, b]);
        let hits = idx.search(
            "filetype:txt",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn collapse_respects_limit() {
        // Три уникальных документа + копия первого: при limit=2 остаётся два результата.
        let a = make_doc(0, "a.txt", "needle one");
        let b = make_doc(1, "b.txt", "needle two");
        let c = make_doc(2, "c.txt", "needle three");
        let a2 = make_doc(3, "a-copy.txt", "needle one");
        let idx = Index::build(vec![a, b, c, a2]);
        let hits = idx.search(
            "needle",
            &SearchOptions {
                limit: 2,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        let dup = hits
            .iter()
            .find(|h| h.copies == 2)
            .expect("копия должна быть схлопнута в один результат");
        assert!(dup.file_name.ends_with(".txt"));
        assert_eq!(dup.duplicate_paths.len(), 1);
    }
}
