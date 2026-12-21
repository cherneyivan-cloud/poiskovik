//! Дисковый поисковый движок на Tantivy (P2-5).
//!
//! Индекс и тексты документов лежат на диске (mmap), поэтому RAM не растёт
//! пропорционально корпусу. Включается переменной `GDESKTOP_ENGINE=tantivy`;
//! `GDESKTOP_ENGINE=legacy` оставляет прежний движок.
//!
//! Индекс хранится в `<index>/tantivy`, манифест путей — `<index>/tantivy_manifest.json`.
//! Для поиска используются те же разобранные запросы/стемминг, что и в старом движке:
//! термины индексируются стеммером Snowball, части слова ищутся префиксом.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, EmptyQuery, FuzzyTermQuery, Occur, PhraseQuery, Query,
    RegexQuery, TermQuery,
};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TantivyDocument, TextFieldIndexing, TextOptions, Value as _,
};
use tantivy::tokenizer::{TokenStream, Tokenizer};
use tantivy::{Index, IndexReader, TantivyError, Term};

use crate::core::{Category, Document};
use crate::search::advanced::{self, Expr as AdvExpr, Field as AdvField};
use crate::search::folder_filter_terms;
use crate::search::query::parse as parse_query;
use crate::search::{SearchHit, SearchOptions};

const TOKENIZER: &str = "poiskovik";
/// Имя токенизатора в индексах, созданных версиями 0.2.18–0.2.19.
/// Регистрируем его как алиас, чтобы существующий индекс открывался для записи.
const LEGACY_TOKENIZER: &str = "gdesktop";
const SCHEMA_VERSION: u32 = 3;
const V2_CHECKPOINT_FILE: &str = "poiskovik-v2.checkpoint";

/// Настройки docstore для кандидатов V4 (A/B LZ4 vs zstd).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocstoreCompression {
    Lz4,
    Zstd { level: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocstoreConfig {
    pub compression: DocstoreCompression,
    pub block_size: usize,
    pub dedicated_thread: bool,
}

impl Default for DocstoreConfig {
    fn default() -> Self {
        Self {
            compression: DocstoreCompression::Lz4,
            block_size: 16_384,
            dedicated_thread: true,
        }
    }
}

impl DocstoreConfig {
    pub fn zstd(level: i32, block_size: usize) -> Self {
        Self {
            compression: DocstoreCompression::Zstd { level },
            block_size,
            dedicated_thread: true,
        }
    }

    /// Включённый V4 по умолчанию: zstd level 1, блок 32 КБ.
    pub fn v4_default() -> Self {
        Self::zstd(1, 32_768)
    }

    pub fn label(&self) -> String {
        match self.compression {
            DocstoreCompression::Lz4 => "lz4".to_string(),
            DocstoreCompression::Zstd { level } => format!("zstd(level={level})"),
        }
    }

    pub fn to_settings(self) -> tantivy::IndexSettings {
        let compression = match self.compression {
            DocstoreCompression::Lz4 => tantivy::store::Compressor::Lz4,
            DocstoreCompression::Zstd { level } => {
                tantivy::store::Compressor::Zstd(tantivy::store::ZstdCompressor {
                    compression_level: Some(level),
                })
            }
        };
        tantivy::IndexSettings {
            docstore_compression: compression,
            docstore_blocksize: self.block_size,
            docstore_compress_dedicated_thread: self.dedicated_thread,
            ..Default::default()
        }
    }
}
const MANIFEST_FILE: &str = "tantivy_manifest.bin";
const MANIFEST_JSON: &str = "tantivy_manifest.json";
const HASHES_FILE: &str = "tantivy_hashes.bin";
const DIR_NAME: &str = "tantivy";

/// Включён ли Tantivy: по умолчанию да; `GDESKTOP_ENGINE=legacy` — прежний движок.
/// В unit-тестах библиотеки дисковый движок не включаем (быстрее и без временных
/// Tantivy-каталогов); интеграционные тесты и приложение работают с ним.
fn engine_enabled(env_value: Option<&str>, built_with_test_cfg: bool) -> bool {
    match env_value {
        Some("legacy") | Some("old") | Some("off") => false,
        Some("tantivy") | Some("new") | Some("on") => true,
        _ => !built_with_test_cfg,
    }
}

pub fn enabled() -> bool {
    let raw = std::env::var("GDESKTOP_ENGINE").ok();
    engine_enabled(raw.as_deref(), cfg!(test))
}

/// `<index>/tantivy`.
fn index_path(dir: &Path) -> PathBuf {
    dir.join(DIR_NAME)
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

/// FNV-1a 64: ключ документа (стабилен между запусками).
fn doc_key(path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn ext_of(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Regex по сырому `path_lc`: подстрока термина в пути каталога, а не в имени
/// файла (после совпадения обязан остаться разделитель каталога).
fn dir_filter_regex(term: &str) -> String {
    let mut out = String::from(".*");
    for ch in term.chars() {
        match ch {
            '\\' | '/' => out.push_str("[\\\\/]"),
            '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out.push_str(".*[\\\\/].*");
    out
}

fn category_from_xml(value: &str) -> Category {
    match value {
        "email" => Category::Email,
        "web" => Category::Web,
        "chat" => Category::Chat,
        "contact" => Category::Contact,
        "calendar" => Category::Calendar,
        "task" => Category::Task,
        "note" => Category::Note,
        "journal" => Category::Journal,
        _ => Category::File,
    }
}

/// Почтовые заголовки из текстового представления документа (для старой схемы
/// индекса без отдельных полей почты). Текст начинается с строк `from: …`,
/// `to: …`, `cc: …`, `bcc: …`, `subject: …` (см. `mail_content`/PST-документы).
#[derive(Debug, Default)]
struct EmailHeaders {
    from: String,
    to: String,
    cc: String,
    bcc: String,
    subject: String,
}

impl EmailHeaders {
    fn parse(content: &str) -> Self {
        let mut out = Self::default();
        for line in content.lines() {
            let Some((key, value)) = line.split_once(':') else {
                break;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "from" => append_header_value(&mut out.from, value),
                "to" => append_header_value(&mut out.to, value),
                "cc" => append_header_value(&mut out.cc, value),
                "bcc" => append_header_value(&mut out.bcc, value),
                "subject" => append_header_value(&mut out.subject, value),
                // Служебные строки документов Outlook — не почтовые заголовки,
                // но и не конец блока заголовков.
                "folder" | "message-class" | "attachments" | "date" => {}
                _ => break,
            }
        }
        out
    }

    fn get(&self, field: &str) -> &str {
        match field {
            "from" => &self.from,
            "to" => &self.to,
            "cc" => &self.cc,
            "bcc" => &self.bcc,
            "subject" => &self.subject,
            _ => "",
        }
    }

    /// Совпадение как в прежнем движке: подстрока без учёта регистра.
    fn contains(&self, field: &str, value: &str) -> bool {
        let needle = value.trim().to_lowercase();
        needle.is_empty() || self.get(field).to_lowercase().contains(&needle)
    }
}

fn append_header_value(slot: &mut String, value: &str) {
    if value.is_empty() {
        return;
    }
    if !slot.is_empty() {
        slot.push(' ');
    }
    slot.push_str(value);
}

/// Пост-фильтр для индексов старой схемы (без полей `email_*`): проверяет
/// почтовые условия по заголовкам в тексте документа.
#[derive(Clone)]
enum EmailFilter {
    Fields(Vec<(String, String)>),
    Advanced(AdvExpr),
}

impl EmailFilter {
    fn matches(&self, headers: &EmailHeaders) -> bool {
        match self {
            EmailFilter::Fields(fields) => fields
                .iter()
                .all(|(field, value)| headers.contains(field, value)),
            EmailFilter::Advanced(expr) => eval_email_predicate(expr, headers).unwrap_or(true),
        }
    }
}

fn is_email_adv_field(field: AdvField) -> bool {
    matches!(
        field,
        AdvField::From | AdvField::To | AdvField::Cc | AdvField::Bcc | AdvField::Subject
    )
}

fn advanced_has_email_fields(expr: &AdvExpr) -> bool {
    match expr {
        AdvExpr::Field(field, _) => is_email_adv_field(*field),
        AdvExpr::And(items) | AdvExpr::Or(items) => items.iter().any(advanced_has_email_fields),
        AdvExpr::Not(inner) => advanced_has_email_fields(inner),
        _ => false,
    }
}

/// Вычисляет почтовую часть дерева расширенного запроса. `None` — условие не
/// накладывает ограничений на почтовые заголовки (его уже проверил Tantivy).
fn eval_email_predicate(expr: &AdvExpr, headers: &EmailHeaders) -> Option<bool> {
    match expr {
        AdvExpr::Field(field, value) => {
            let name = match field {
                AdvField::From => "from",
                AdvField::To => "to",
                AdvField::Cc => "cc",
                AdvField::Bcc => "bcc",
                AdvField::Subject => "subject",
                _ => return None,
            };
            Some(headers.contains(name, value))
        }
        AdvExpr::And(items) => {
            let mut constrained = false;
            for item in items {
                match eval_email_predicate(item, headers) {
                    Some(false) => return Some(false),
                    Some(true) => constrained = true,
                    None => {}
                }
            }
            constrained.then_some(true)
        }
        AdvExpr::Or(items) => {
            let mut any_unconstrained = false;
            let mut any_true = false;
            for item in items {
                match eval_email_predicate(item, headers) {
                    Some(true) => any_true = true,
                    Some(false) => {}
                    None => any_unconstrained = true,
                }
            }
            if any_true {
                Some(true)
            } else if any_unconstrained {
                None
            } else {
                Some(false)
            }
        }
        AdvExpr::Not(inner) => eval_email_predicate(inner, headers).map(|matched| !matched),
        _ => None,
    }
}

/// Поля почтовых заголовков (появляются в новых индексах; в старом живом
/// индексе их нет — тогда работает пост-фильтрация по заголовкам в тексте).
#[derive(Clone, Copy)]
struct EmailFields {
    from: Field,
    to: Field,
    cc: Field,
    bcc: Field,
    subject: Field,
}

impl EmailFields {
    fn by_name(self, name: &str) -> Option<Field> {
        match name {
            "from" => Some(self.from),
            "to" => Some(self.to),
            "cc" => Some(self.cc),
            "bcc" => Some(self.bcc),
            "subject" => Some(self.subject),
            _ => None,
        }
    }
}

/// Поля индекса.
#[derive(Clone, Copy)]
struct Fields {
    key: Field,
    path: Field,
    path_lc: Field,
    name: Field,
    title: Field,
    content: Field,
    content_stored: bool,
    ext: Field,
    category: Field,
    email: Option<EmailFields>,
    hash: Option<Field>,
    size: Field,
    mtime: Field,
}

fn build_schema() -> (Schema, Fields) {
    build_schema_with_tokenizer(TOKENIZER)
}

fn build_schema_with_tokenizer(tokenizer: &str) -> (Schema, Fields) {
    build_schema_variant(tokenizer, true)
}

/// Схема V5: `content` индексируется (позиции для фраз/AROUND), но не
/// хранится в docstore — тексты лежат во внешнем content store по hash.
fn build_schema_external(tokenizer: &str) -> (Schema, Fields) {
    build_schema_variant(tokenizer, false)
}

fn build_schema_variant(tokenizer: &str, store_content: bool) -> (Schema, Fields) {
    // Схема v2 (V2): позиции нужны только content (фразы/AROUND). Для
    // path/name/title оставляем частоты и fieldnorms (без позиций): .pos и
    // термо-словари не растут, а BM25-ранжирование совпадает с прежним —
    // без fieldnorms длинные пути/имена получали тот же буст, что и короткие,
    // и выдача на реальном кеше сильно переставлялась (проверено замером).
    // Ключ не храним в docstore, category храним компактной строкой (нужна
    // SearchHit.category).
    let short = TextOptions::default()
        .set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(IndexRecordOption::WithFreqs),
        )
        .set_stored();
    let content_opts = if store_content {
        TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(tokenizer)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored()
    } else {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        )
    };
    let raw_nostore = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer("raw")
            .set_index_option(IndexRecordOption::Basic)
            .set_fieldnorms(false),
    );
    let raw_store = TextOptions::default()
        .set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer("raw")
                .set_index_option(IndexRecordOption::Basic)
                .set_fieldnorms(false),
        )
        .set_stored();
    let mut b = Schema::builder();
    let key = b.add_text_field("key", raw_nostore.clone());
    let path = b.add_text_field("path", short.clone());
    let path_lc = b.add_text_field("path_lc", raw_nostore.clone());
    let name = b.add_text_field("name", short.clone());
    let title = b.add_text_field("title", short.clone());
    let email_from = b.add_text_field("email_from", short.clone());
    let email_to = b.add_text_field("email_to", short.clone());
    let email_cc = b.add_text_field("email_cc", short.clone());
    let email_bcc = b.add_text_field("email_bcc", short.clone());
    let email_subject = b.add_text_field("email_subject", short);
    let content = b.add_text_field("content", content_opts);
    let ext = b.add_text_field("ext", raw_nostore);
    let category = b.add_text_field("category", raw_store);
    let hash = b.add_u64_field("hash", tantivy::schema::FAST | tantivy::schema::STORED);
    let size = b.add_u64_field("size", tantivy::schema::FAST | tantivy::schema::STORED);
    let mtime = b.add_i64_field("mtime", tantivy::schema::FAST | tantivy::schema::STORED);
    let schema = b.build();
    (
        schema,
        Fields {
            key,
            path,
            path_lc,
            name,
            title,
            content,
            content_stored: store_content,
            ext,
            category,
            email: Some(EmailFields {
                from: email_from,
                to: email_to,
                cc: email_cc,
                bcc: email_bcc,
                subject: email_subject,
            }),
            hash: Some(hash),
            size,
            mtime,
        },
    )
}

/// Собирает Tantivy-документ по полям конкретной схемы (v1/v2). Общий путь для
/// update/streaming/v2-миграции; `key`/`path_lc`/`ext` вычисляются здесь.
#[allow(clippy::too_many_arguments)]
fn build_tantivy_document(
    fields: &Fields,
    path: &str,
    file_name: &str,
    title: &str,
    content: String,
    category: &str,
    hash: u64,
    size: u64,
    mtime: i64,
    email: Option<&crate::core::EmailMeta>,
) -> TantivyDocument {
    let key = doc_key(path);
    let mut td = TantivyDocument::default();
    td.add_text(fields.key, &key);
    td.add_text(fields.path, path);
    td.add_text(fields.path_lc, path.to_lowercase());
    td.add_text(fields.name, file_name);
    // Не дублируем title, совпадающий с именем файла: при выдаче пустой title
    // заменяется на name, поиск по этим словам уже идёт через поле name.
    if !title.is_empty() && title != file_name {
        td.add_text(fields.title, title);
    }
    td.add_field_value(fields.content, tantivy::schema::OwnedValue::Str(content));
    td.add_text(fields.ext, ext_of(file_name));
    td.add_text(fields.category, category);
    if let Some(ef) = fields.email
        && let Some(email) = email
    {
        for (field, value) in [
            (ef.from, &email.from),
            (ef.to, &email.to),
            (ef.cc, &email.cc),
            (ef.bcc, &email.bcc),
            (ef.subject, &email.subject),
        ] {
            if !value.trim().is_empty() {
                td.add_text(field, value);
            }
        }
    }
    if let Some(hash_field) = fields.hash {
        td.add_u64(hash_field, hash);
    }
    td.add_u64(fields.size, size);
    td.add_i64(fields.mtime, mtime);
    td
}

/// Состояние дедупликации V3: hash контента -> канонический путь (полный
/// документ с content; остальные пути группы — metadata-only копии).
#[derive(Default, Debug, Clone)]
pub struct DedupState {
    canonical: HashMap<u64, String>,
}

impl DedupState {
    /// Канонический путь — лексикографически минимальный путь группы.
    pub fn from_meta(meta: &crate::storage::DocInfoMap) -> Self {
        let mut canonical: HashMap<u64, String> = HashMap::new();
        for (path, info) in meta {
            if info.hash == 0 {
                continue;
            }
            canonical
                .entry(info.hash)
                .and_modify(|cur| {
                    if path < cur {
                        *cur = path.clone();
                    }
                })
                .or_insert_with(|| path.clone());
        }
        Self { canonical }
    }

    pub fn canonical(&self, hash: u64) -> Option<&str> {
        self.canonical.get(&hash).map(String::as_str)
    }

    pub fn consider(&mut self, hash: u64, path: &str) {
        if hash == 0 {
            return;
        }
        self.canonical
            .entry(hash)
            .and_modify(|cur| {
                if path < cur.as_str() {
                    *cur = path.to_string();
                }
            })
            .or_insert_with(|| path.to_string());
    }

    pub fn set_canonical(&mut self, hash: u64, path: String) {
        self.canonical.insert(hash, path);
    }

    pub fn remove_canonical(&mut self, hash: u64, path: &str) -> bool {
        if self.canonical.get(&hash).is_some_and(|p| p == path) {
            self.canonical.remove(&hash);
            true
        } else {
            false
        }
    }
}

/// Документ-копия без содержимого (metadata-only) по данным docs_meta.
pub fn metadata_only_document(path: &str, info: &crate::storage::DocInfo) -> Document {
    Document {
        id: 0,
        path: path.to_string(),
        file_name: info.file_name.clone(),
        category: category_from_xml(&info.category),
        size: info.size,
        mtime_ms: info.mtime_ms,
        title: if info.title.is_empty() {
            None
        } else {
            Some(info.title.clone())
        },
        content: String::new(),
        email: None,
    }
}

/// Достаёт сохранённый content документа по пути из дискового индекса
/// (нужен для переназначения канонического документа при удалении/изменении,
/// без перечитывания неизменённых исходных файлов на диске).
pub fn fetch_stored_content(dir: &Path, path: &str) -> Option<String> {
    let src = index_path(dir);
    let index = Index::open_in_dir(&src).ok()?;
    register_tokenizer(&index);
    let fields = Fields::from_schema(&index.schema())?;
    let reader = index.reader().ok()?;
    let searcher = reader.searcher();
    let term = Term::from_field_text(fields.path_lc, &path.to_lowercase());
    let query = TermQuery::new(term, IndexRecordOption::Basic);
    let top = searcher.search(&query, &TopDocs::with_limit(1)).ok()?;
    let (_, addr) = top.first()?;
    let doc: TantivyDocument = searcher.doc(*addr).ok()?;
    if fields.content_stored {
        return Some(
            doc.get_first(fields.content)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
    }
    let hash = fields
        .hash
        .and_then(|f| doc.get_first(f))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    crate::storage::ContentStore::read_hash(dir, hash)
}

fn fetch_stored_content_from_searcher(
    searcher: &tantivy::Searcher,
    fields: &Fields,
    path: &str,
) -> Option<String> {
    let term = Term::from_field_text(fields.path_lc, &path.to_lowercase());
    let query = TermQuery::new(term, IndexRecordOption::Basic);
    let top = searcher.search(&query, &TopDocs::with_limit(1)).ok()?;
    let (_, addr) = top.first()?;
    let doc: TantivyDocument = searcher.doc(*addr).ok()?;
    Some(
        doc.get_first(fields.content)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    )
}

/// Решает, какие документы записать в Tantivy с учётом дедупликации V3.
///
/// `meta` содержит прежнее состояние (до вставки нового `doc.path`); вызывающий
/// после вызова вставляет новую запись `DocInfo` в `meta`. Возвращаются:
/// сам документ (полный для канонического, metadata-only для копии), при
/// смене канонического из-за нового меньшего пути — metadata-only старого
/// канона, при изменении канона — promoted-документ с прежним content из
/// старого индекса для нового канонического пути.
pub fn dedup_prepare_document(
    doc: Document,
    hash: u64,
    meta: &crate::storage::DocInfoMap,
    dedup: &mut DedupState,
    index_dir: &Path,
) -> Vec<(Document, u64)> {
    let path = doc.path.clone();
    let old_hash = meta.get(&path).map(|i| i.hash).unwrap_or(0);
    let mut out: Vec<(Document, u64)> = Vec::new();

    if old_hash != 0 && old_hash != hash && dedup.remove_canonical(old_hash, &path) {
        let replacement = meta
            .iter()
            .filter(|(p, i)| p.as_str() != path.as_str() && i.hash == old_hash)
            .map(|(p, _)| p.clone())
            .min();
        if let Some(repl) = replacement
            && let Some(old_content) = fetch_stored_content(index_dir, &path)
            && let Some(info) = meta.get(&repl)
        {
            let mut restored = metadata_only_document(&repl, info);
            restored.content = old_content;
            dedup.set_canonical(old_hash, repl);
            out.push((restored, old_hash));
        }
    }

    if hash == 0 {
        out.push((doc, 0));
        return out;
    }
    match dedup.canonical(hash).map(str::to_owned) {
        None => {
            dedup.set_canonical(hash, path);
            out.push((doc, hash));
        }
        Some(can) if can == path => {
            out.push((doc, hash));
        }
        Some(can) if path < can => {
            // Новый путь лексикографически меньше — он становится каноническим,
            // старый канон переиндексируем как metadata-only копию.
            dedup.set_canonical(hash, path);
            out.push((doc, hash));
            if let Some(info) = meta.get(&can) {
                out.push((metadata_only_document(&can, info), hash));
            }
        }
        Some(_) => {
            // Копия: контент хранится только в каноническом документе.
            let info = crate::storage::DocInfo {
                file_name: doc.file_name.clone(),
                title: doc.title.clone().unwrap_or_default(),
                category: doc.category.as_xml_str().to_string(),
                size: doc.size,
                mtime_ms: doc.mtime_ms,
                hash,
            };
            out.push((metadata_only_document(&path, &info), hash));
        }
    }
    out
}

/// Обрабатывает удаляемые пути в состоянии дедупликации: если удалён
/// канонический документ, назначает новый канон из оставшихся путей группы
/// и возвращает promoted-документ с прежним content из индекса.
pub fn dedup_promote_removed(
    removed_keys: &[String],
    meta: &crate::storage::DocInfoMap,
    dedup: &mut DedupState,
    index_dir: &Path,
) -> Vec<(Document, u64)> {
    use std::collections::HashSet;
    let removed: HashSet<&str> = removed_keys.iter().map(String::as_str).collect();
    let mut extra = Vec::new();
    for key in removed_keys {
        let Some(info) = meta.get(key) else {
            continue;
        };
        let hash = info.hash;
        if hash == 0 || !dedup.remove_canonical(hash, key) {
            continue;
        }
        let replacement = meta
            .iter()
            .filter(|(p, i)| {
                i.hash == hash && p.as_str() != key.as_str() && !removed.contains(p.as_str())
            })
            .map(|(p, _)| p.clone())
            .min();
        if let Some(repl) = replacement
            && let Some(content) = fetch_stored_content(index_dir, key)
            && let Some(repl_info) = meta.get(&repl)
        {
            let mut restored = metadata_only_document(&repl, repl_info);
            restored.content = content;
            dedup.set_canonical(hash, repl);
            extra.push((restored, hash));
        }
    }
    extra
}

impl Fields {
    /// Достаёт поля из схемы открытого индекса (а не из «свежей» схемы).
    fn from_schema(schema: &Schema) -> Option<Self> {
        let f = |name: &str| schema.get_field(name).ok();
        let content = f("content")?;
        let content_stored = matches!(
            schema.get_field_entry(content).field_type(),
            tantivy::schema::FieldType::Str(opts) if opts.is_stored()
        );
        let email = match (
            f("email_from"),
            f("email_to"),
            f("email_cc"),
            f("email_bcc"),
            f("email_subject"),
        ) {
            (Some(from), Some(to), Some(cc), Some(bcc), Some(subject)) => Some(EmailFields {
                from,
                to,
                cc,
                bcc,
                subject,
            }),
            _ => None,
        };
        Some(Self {
            key: f("key")?,
            path: f("path")?,
            path_lc: f("path_lc")?,
            name: f("name")?,
            title: f("title")?,
            content,
            content_stored,
            ext: f("ext")?,
            category: f("category")?,
            email,
            hash: schema.get_field("hash").ok(),
            size: f("size")?,
            mtime: f("mtime")?,
        })
    }
}

/// Токенизатор: наш `tokenize` + Snowball, с байтовыми смещениями для сниппетов.
#[derive(Clone, Default)]
struct GdTokenizer;

struct GdTokenStream<'a> {
    text: &'a str,
    chars: std::str::CharIndices<'a>,
    start: Option<usize>,
    position: usize,
    current: tantivy::tokenizer::Token,
}

impl GdTokenStream<'_> {
    /// Готовит очередной токен в `current`; пустые/не дающие стема слова пропускает.
    fn publish(&mut self, from: usize, to: usize) -> bool {
        let raw = &self.text[from..to];
        if raw.is_empty() {
            return false;
        }
        let lowered = crate::tokenizer::lowercase(raw);
        let term = crate::tokenizer::stem(&lowered);
        if term.is_empty() {
            return false;
        }
        self.current = tantivy::tokenizer::Token {
            offset_from: from,
            offset_to: to,
            position: self.position,
            text: term,
            position_length: 1,
        };
        self.position += 1;
        true
    }
}

impl Tokenizer for GdTokenizer {
    type TokenStream<'a> = GdTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        // Токены выдаются потоково: раньше здесь собирался Vec<Token> на весь
        // документ, и на огромном файле (сотни мегабайт текста) Vec вырастал
        // в гигабайты и ронял процесс OOM-abort'ом без записи в panic.log.
        GdTokenStream {
            text,
            chars: text.char_indices(),
            start: None,
            position: 0,
            current: tantivy::tokenizer::Token {
                offset_from: 0,
                offset_to: 0,
                position: 0,
                text: String::new(),
                position_length: 1,
            },
        }
    }
}

impl TokenStream for GdTokenStream<'_> {
    fn advance(&mut self) -> bool {
        loop {
            match self.chars.next() {
                Some((idx, ch)) => {
                    if crate::tokenizer::is_word_char(ch) {
                        self.start.get_or_insert(idx);
                    } else if let Some(from) = self.start.take()
                        && self.publish(from, idx)
                    {
                        return true;
                    }
                }
                None => {
                    if let Some(from) = self.start.take()
                        && self.publish(from, self.text.len())
                    {
                        return true;
                    }
                    return false;
                }
            }
        }
    }

    fn token(&self) -> &tantivy::tokenizer::Token {
        &self.current
    }

    fn token_mut(&mut self) -> &mut tantivy::tokenizer::Token {
        &mut self.current
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meta {
    key: String,
    path: String,
    file_name: String,
    title: String,
    category: String,
    size: u64,
    mtime: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Manifest {
    schema: u32,
    docs: Vec<Meta>,
}

/// Открытый Tantivy-индекс.
pub struct TantivyEngine {
    reader: IndexReader,
    fields: Fields,
    dir: PathBuf,
    dups: std::sync::OnceLock<Box<crate::storage::DupsMap>>,
    content_store: std::sync::OnceLock<Box<crate::storage::ContentStore>>,
}

impl TantivyEngine {
    /// Открывает индекс; `None`, если индекса ещё нет или схема не подходит.
    /// Манифест при старте не читается — на 5 млн документов это гигабайты JSON.
    /// Удаляет осиротевшие файлы сегментов, не входящие в текущий `meta.json`.
    /// Безопасно только при отсутствии активного писателя (вызывающий держит
    /// `storage::IndexLock`).
    pub fn garbage_collect(dir: &Path) -> Result<(), String> {
        let path = index_path(dir);
        if !path.join("meta.json").exists() {
            return Err("Tantivy index не найден".to_string());
        }
        let index = Index::open_in_dir(&path).map_err(|e| e.to_string())?;
        register_tokenizer(&index);
        let writer: tantivy::IndexWriter = index
            .writer_with_num_threads(1, 32 * 1024 * 1024)
            .map_err(|e| e.to_string())?;
        writer
            .garbage_collect_files()
            .wait()
            .map_err(|e| e.to_string())?;
        writer.wait_merging_threads().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn open(dir: &Path) -> Option<Self> {
        let path = index_path(dir);
        if !path.join("meta.json").exists() {
            return None;
        }
        let index = Index::open_in_dir(&path).ok()?;
        register_tokenizer(&index);
        let fields = Fields::from_schema(&index.schema())?;
        let reader = index.reader().ok()?;
        Some(Self {
            reader,
            fields,
            dir: dir.to_path_buf(),
            dups: std::sync::OnceLock::new(),
            content_store: std::sync::OnceLock::new(),
        })
    }

    /// Сайдкар групп дубликатов V3 (лениво, один раз на открытый индекс).
    fn dups(&self) -> &crate::storage::DupsMap {
        self.dups
            .get_or_init(|| Box::new(crate::storage::load_dups(&self.dir)))
    }

    /// Внешний content store V5 (лениво, только для индексов без stored content).
    fn content_store(&self) -> &crate::storage::ContentStore {
        self.content_store
            .get_or_init(|| Box::new(crate::storage::ContentStore::load(&self.dir)))
    }

    pub fn len(&self) -> usize {
        self.reader.searcher().num_docs() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Пути документов (только когда реально нужны, например для статуса папок).
    pub fn all_paths(&self) -> Vec<String> {
        load_manifest(&self.dir)
            .map(|m| m.docs.into_iter().map(|d| d.path).collect())
            .unwrap_or_default()
    }

    pub fn search(&self, query: &str, opts: &SearchOptions) -> Vec<SearchHit> {
        self.search_with_total(query, opts).0
    }

    pub fn search_with_total(&self, query: &str, opts: &SearchOptions) -> (Vec<SearchHit>, usize) {
        let (hits, total) = self.try_search(query, opts).unwrap_or_else(|e| {
            eprintln!("tantivy: ошибка поиска: {e}");
            (Vec::new(), 0)
        });
        (hits, total)
    }

    fn try_search(
        &self,
        query: &str,
        opts: &SearchOptions,
    ) -> Result<(Vec<SearchHit>, usize), TantivyError> {
        let searcher = self.reader.searcher();
        let pq = parse_query(query);
        // Расширенный синтаксис (И/ИЛИ/НЕ, кавычки, операторы) — по настройке.
        let advanced = opts.advanced.then(|| crate::search::advanced::parse(query));
        // Старая схема индекса (без полей email_*): почтовые фильтры проверяем
        // пост-фильтрацией по заголовкам в тексте, а запрос дополняем грубым
        // условием по content, чтобы нужные документы попали в TopDocs.
        let email_filter = if self.fields.email.is_none() {
            if let Some(expr) = &advanced {
                advanced_has_email_fields(expr).then(|| EmailFilter::Advanced(expr.clone()))
            } else if !pq.email_fields.is_empty() {
                Some(EmailFilter::Fields(pq.email_fields.clone()))
            } else {
                None
            }
        } else {
            None
        };
        let limit = opts.limit.max(1);
        // Небольшой запас: после схлопывания копий/версий должно остаться limit строк,
        // но 4x заставляло декодировать сотни лишних больших документов с их текстом.
        // Для fallback-пост-фильтра почты берём запас побольше (ложные совпадения
        // по слову в теле отсеиваются уже после декодирования).
        let over_fetch = if email_filter.is_some() {
            limit.saturating_mul(50).clamp(1000, 20_000)
        } else {
            limit + limit / 4 + 10
        };
        let collector = (TopDocs::with_limit(over_fetch), Count);
        let exact = match &advanced {
            Some(expr) => self.build_advanced(expr, false),
            None => self.build_query(&pq, false),
        };
        let exact = self.with_dir_filter(exact, opts.dir_filter.as_deref())?;
        let exact = self.with_outlook_filter(exact, opts.outlook_only)?;
        let mut result = searcher.search(&*exact, &collector)?;
        // Часть слова («Доброква» → «Доброквашин»): если точных терминов нет,
        // повторяем запрос с префиксным раскрытием (дороже, поэтому только fallback).
        let has_positive = match &advanced {
            Some(expr) => !expr.is_empty(),
            None => pq.has_positive() || !pq.email_fields.is_empty(),
        };
        if result.1 == 0 && has_positive {
            let prefixed = match &advanced {
                Some(expr) => self.build_advanced(expr, true),
                None => self.build_query(&pq, true),
            };
            let prefixed = self.with_dir_filter(prefixed, opts.dir_filter.as_deref())?;
            let prefixed = self.with_outlook_filter(prefixed, opts.outlook_only)?;
            result = searcher.search(&*prefixed, &collector)?;
        }
        // Подсветка: для расширенного запроса — слова из дерева условий.
        let highlight = match &advanced {
            Some(expr) => advanced_highlight(expr),
            None => pq.clone(),
        };
        let (top, total) = result;
        // Достаём документы и сниппеты параллельно: чтение и декомпрессия
        // сохранённого содержимого — самая дорогая часть выдачи на больших текстах.
        let fields = self.fields;
        let dups = self.dups();
        let content_store = (!fields.content_stored).then(|| self.content_store());
        let email_filter_ref = email_filter.as_ref();
        let raw: Vec<Option<(SearchHit, u64)>> = top
            .into_par_iter()
            .map(
                |(score, addr)| -> Result<Option<(SearchHit, u64)>, TantivyError> {
                    let doc: TantivyDocument = searcher.doc(addr)?;
                    let get = |f: Field| {
                        doc.get_first(f)
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string()
                    };
                    let path = get(fields.path);
                    let name = get(fields.name);
                    let title = get(fields.title);
                    let category = category_from_xml(&get(fields.category));
                    let mut content = get(fields.content);
                    let hash = fields
                        .hash
                        .and_then(|f| doc.get_first(f))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    // V5: content не stored в Tantivy — берём из внешнего стора по hash.
                    if let Some(store) = content_store {
                        content = store.get(hash).unwrap_or_default();
                    } else if content.is_empty()
                        && hash != 0
                        && let Some(group) = dups.get(&hash)
                        && group.len() >= 2
                        && let Some(canonical) = group.first()
                        && let Some(canon_content) =
                            fetch_stored_content_from_searcher(&searcher, &fields, canonical)
                    {
                        // Metadata-only копия V3 в stored-индексе: content лежит
                        // в каноническом документе группы.
                        content = canon_content;
                    }
                    if let Some(filter) = email_filter_ref
                        && !filter.matches(&EmailHeaders::parse(&content))
                    {
                        return Ok(None);
                    }
                    let size = doc
                        .get_first(fields.size)
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let mtime = doc
                        .get_first(fields.mtime)
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    let (snippet_plain, snippet_highlight) = make_snippet(&content, &highlight);
                    Ok(Some((
                        SearchHit {
                            id: u64::from(addr.doc_id),
                            path,
                            file_name: name.clone(),
                            title: if title.is_empty() { name } else { title },
                            category,
                            mtime_ms: mtime,
                            size,
                            score: f64::from(score),
                            snippet: snippet_plain.clone(),
                            copies: 1,
                            duplicate_paths: Vec::new(),
                            versions: 1,
                            version_paths: Vec::new(),
                            thread: 1,
                            thread_paths: Vec::new(),
                            snippet_plain,
                            snippet_highlight,
                        },
                        hash,
                    )))
                },
            )
            .collect::<Result<Vec<_>, _>>()?;
        let mut raw: Vec<(SearchHit, u64)> = raw.into_iter().flatten().collect();
        let total = if email_filter.is_some() {
            raw.len()
        } else {
            total
        };
        // Одинаковые по баллу результаты (в частности, копии одного файла)
        // упорядочиваем по пути: представителем группы всегда становится
        // лексикографически минимальный путь (канонический документ V3), а
        // выдача не зависит от порядка сегментов/сжатия docstore.
        raw.sort_by(|a, b| {
            b.0.score
                .partial_cmp(&a.0.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.path.cmp(&b.0.path))
        });
        let mut hits = self.group_hits(raw, opts, limit);
        if opts.ranking == crate::search::Ranking::Recency {
            hits.sort_by_key(|h| std::cmp::Reverse(h.mtime_ms));
        }
        // Порядок по score задан TopDocs; для Recency — по дате изменения.
        Ok((hits, total))
    }

    /// Схлопывает копии по хэшу содержимого, версии по имени и цепочки писем —
    /// как прежний движок, но по уже найденной выборке.
    /// Фильтр по имени/части пути папки поверх основного запроса.
    ///
    /// `path_lc` хранит полный путь одним сырым термом, поэтому подстрока
    /// каталога выражается RegexQuery с обязательным разделителем после
    /// совпадения — так имя файла в фильтр не попадает.
    fn with_dir_filter(
        &self,
        query: Box<dyn Query>,
        filter: Option<&str>,
    ) -> Result<Box<dyn Query>, TantivyError> {
        let Some(filter) = filter else {
            return Ok(query);
        };
        let terms = folder_filter_terms(filter);
        if terms.is_empty() {
            return Ok(query);
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(Occur::Must, query)];
        for term in &terms {
            let pattern = dir_filter_regex(term);
            let re = RegexQuery::from_pattern(&pattern, self.fields.path_lc)?;
            clauses.push((Occur::Must, Box::new(re)));
        }
        Ok(Box::new(BooleanQuery::new(clauses)))
    }

    /// Ограничивает выдачу документами Outlook (`pst://…`) на уровне Tantivy,
    /// чтобы фильтр «Outlook» не терял результаты после общего top-N.
    fn with_outlook_filter(
        &self,
        query: Box<dyn Query>,
        outlook_only: bool,
    ) -> Result<Box<dyn Query>, TantivyError> {
        if !outlook_only {
            return Ok(query);
        }
        let prefix = FuzzyTermQuery::new_prefix(
            Term::from_field_text(self.fields.path_lc, "pst://"),
            0,
            true,
        );
        Ok(Box::new(BooleanQuery::new(vec![
            (Occur::Must, query),
            (Occur::Must, Box::new(prefix)),
        ])))
    }

    fn group_hits(
        &self,
        raw: Vec<(SearchHit, u64)>,
        opts: &SearchOptions,
        limit: usize,
    ) -> Vec<SearchHit> {
        const MAX_LINKS: usize = 10;
        let mut hits: Vec<SearchHit> = Vec::with_capacity(limit);
        let mut hit_hashes: Vec<u64> = Vec::with_capacity(limit);
        let mut by_hash: HashMap<u64, usize> = HashMap::new();
        let mut by_version: HashMap<String, usize> = HashMap::new();
        let mut by_thread: HashMap<String, usize> = HashMap::new();
        let mut seen_paths: HashSet<String> = HashSet::new();
        for (hit, hash) in raw {
            if !seen_paths.insert(hit.path.clone()) {
                continue;
            }
            let full = hits.len() >= limit;
            if opts.dedupe_copies
                && hash != 0
                && let Some(&idx) = by_hash.get(&hash)
            {
                let h = &mut hits[idx];
                h.copies += 1;
                if h.duplicate_paths.len() < MAX_LINKS {
                    h.duplicate_paths.push(hit.path);
                }
                continue;
            }
            let version_key = if opts.group_versions {
                crate::search::index::version_group_key(&hit.path, &hit.file_name)
            } else {
                None
            };
            if let Some(key) = &version_key
                && let Some(&idx) = by_version.get(key)
            {
                let h = &mut hits[idx];
                h.versions += 1;
                if h.version_paths.len() < MAX_LINKS {
                    h.version_paths.push(hit.path);
                }
                continue;
            }
            let meta = Document {
                id: 0,
                path: hit.path.clone(),
                file_name: hit.file_name.clone(),
                category: hit.category,
                size: hit.size,
                mtime_ms: hit.mtime_ms,
                title: Some(hit.title.clone()),
                content: String::new(),
                email: None,
            };
            let thread_key = if opts.group_threads {
                crate::search::index::thread_group_key(&meta)
            } else {
                None
            };
            if let Some(key) = &thread_key
                && let Some(&idx) = by_thread.get(key)
            {
                let h = &mut hits[idx];
                h.thread += 1;
                if h.thread_paths.len() < MAX_LINKS {
                    h.thread_paths.push(hit.path);
                }
                continue;
            }
            if full {
                continue;
            }
            let idx = hits.len();
            if let Some(key) = version_key {
                by_version.insert(key, idx);
            }
            if let Some(key) = thread_key {
                by_thread.insert(key, idx);
            }
            if hash != 0 && opts.dedupe_copies {
                by_hash.insert(hash, idx);
            }
            hits.push(hit);
            hit_hashes.push(hash);
        }
        // V3: сайдкар групп дубликатов заполняет copies/duplicate_paths и для
        // metadata-only копий (в Tantivy контент хранится только в каноне).
        let dups = self.dups();
        if opts.dedupe_copies && !dups.is_empty() {
            for (hit, hash) in hits.iter_mut().zip(hit_hashes.iter()) {
                if *hash == 0 {
                    continue;
                }
                if let Some(paths) = dups.get(hash) {
                    hit.copies = hit.copies.max(paths.len());
                    let mut dup_paths = Vec::new();
                    for p in paths {
                        if p != &hit.path && !dup_paths.contains(p) && dup_paths.len() < MAX_LINKS {
                            dup_paths.push(p.clone());
                        }
                    }
                    if !dup_paths.is_empty() {
                        hit.duplicate_paths = dup_paths;
                    }
                }
            }
        }
        hits
    }

    fn build_query(&self, pq: &crate::search::query::ParsedQuery, prefix: bool) -> Box<dyn Query> {
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        let text_fields = [
            (self.fields.path, 5.0),
            (self.fields.name, 4.0),
            (self.fields.title, 3.0),
            (self.fields.content, 1.0),
        ];
        let term_query = |field: Field, term: &str| -> Box<dyn Query> {
            let t = Term::from_field_text(field, term);
            // Однобуквенные фрагменты («Каширское ш.» / «шоссе») — префиксом.
            if prefix || term.chars().count() <= 1 {
                Box::new(FuzzyTermQuery::new_prefix(t, 0, true))
            } else {
                Box::new(TermQuery::new(t, IndexRecordOption::Basic))
            }
        };
        for term in &pq.terms {
            let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for (field, boost) in text_fields {
                let q = term_query(field, term);
                should.push((Occur::Should, Box::new(BoostQuery::new(q, boost))));
            }
            clauses.push((Occur::Must, Box::new(BooleanQuery::new(should))));
        }
        for phrase in &pq.phrases {
            if phrase.len() == 1 {
                let t = Term::from_field_text(self.fields.content, &phrase[0]);
                clauses.push((
                    Occur::Must,
                    Box::new(TermQuery::new(t, IndexRecordOption::Basic)),
                ));
            } else {
                let terms: Vec<Term> = phrase
                    .iter()
                    .map(|t| Term::from_field_text(self.fields.content, t))
                    .collect();
                clauses.push((Occur::Must, Box::new(PhraseQuery::new(terms))));
            }
        }
        for ex in &pq.excludes {
            let t = Term::from_field_text(self.fields.content, ex);
            clauses.push((
                Occur::MustNot,
                Box::new(TermQuery::new(t, IndexRecordOption::Basic)),
            ));
        }
        for filter in &pq.negative_filters {
            use crate::search::query::NegativeFilter;
            let clause: Box<dyn Query> = match filter {
                NegativeFilter::Filetype(ft) => Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.ext, ft.trim_start_matches('.')),
                    IndexRecordOption::Basic,
                )),
                NegativeFilter::Category(category) => Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.category, category),
                    IndexRecordOption::Basic,
                )),
                NegativeFilter::Under(dir) | NegativeFilter::InDir(dir) => {
                    Box::new(FuzzyTermQuery::new_prefix(
                        Term::from_field_text(self.fields.path_lc, &dir.to_lowercase()),
                        0,
                        true,
                    ))
                }
                NegativeFilter::Site(_) => continue,
            };
            clauses.push((Occur::MustNot, clause));
        }
        for (field, value) in &pq.email_fields {
            if value.trim().is_empty() {
                continue;
            }
            let query = match self.fields.email.and_then(|ef| ef.by_name(field)) {
                Some(target) => self.email_field_query(target, value, prefix),
                None => self.email_content_query(value, prefix),
            };
            clauses.push((Occur::Must, query));
        }
        if let Some(ft) = &pq.filetype {
            let t = Term::from_field_text(self.fields.ext, ft);
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(t, IndexRecordOption::Basic)),
            ));
        }
        if let Some(category) = &pq.category {
            let t = Term::from_field_text(self.fields.category, category);
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(t, IndexRecordOption::Basic)),
            ));
        }
        if let Some(under) = &pq.under {
            let t = Term::from_field_text(self.fields.path_lc, &under.to_lowercase());
            clauses.push((
                Occur::Must,
                Box::new(FuzzyTermQuery::new_prefix(t, 0, true)),
            ));
        }
        if let Some(dir) = &pq.in_dir {
            let t = Term::from_field_text(self.fields.path_lc, &dir.to_lowercase());
            clauses.push((
                Occur::Must,
                Box::new(FuzzyTermQuery::new_prefix(t, 0, true)),
            ));
        }
        if clauses.is_empty() {
            return Box::new(AllQuery);
        }
        Box::new(BooleanQuery::new(clauses))
    }

    /// Компилирует расширенное дерево условий (`И/ИЛИ/НЕ`, поля, фразы).
    fn build_advanced(&self, expr: &AdvExpr, prefix: bool) -> Box<dyn Query> {
        match expr {
            AdvExpr::Term(word) => self.multi_term(word, prefix),
            AdvExpr::Phrase { words, strict } => {
                let terms = stem_words(words);
                if *strict {
                    self.content_phrase(&terms, 0)
                } else {
                    // Нестрогая фраза: все слова обязательны, порядок любой.
                    let clauses: Vec<(Occur, Box<dyn Query>)> = words
                        .iter()
                        .map(|w| (Occur::Must, self.multi_term(w, prefix)))
                        .collect();
                    if clauses.is_empty() {
                        Box::new(AllQuery)
                    } else {
                        Box::new(BooleanQuery::new(clauses))
                    }
                }
            }
            AdvExpr::Near { words, slop } => {
                let terms = stem_words(words);
                self.content_phrase(&terms, *slop)
            }
            AdvExpr::Field(field, value) => self.advanced_field(*field, value, prefix),
            AdvExpr::Under(dir) => {
                let t = Term::from_field_text(self.fields.path_lc, &dir.to_lowercase());
                Box::new(FuzzyTermQuery::new_prefix(t, 0, true))
            }
            AdvExpr::And(items) => {
                let clauses: Vec<(Occur, Box<dyn Query>)> = items
                    .iter()
                    .filter(|e| !matches!(e, AdvExpr::Nothing))
                    .map(|e| (Occur::Must, self.build_advanced(e, prefix)))
                    .collect();
                if clauses.is_empty() {
                    Box::new(AllQuery)
                } else if clauses.len() == 1 {
                    clauses
                        .into_iter()
                        .next()
                        .map(|(_, q)| q)
                        .unwrap_or_else(|| Box::new(AllQuery))
                } else {
                    Box::new(BooleanQuery::new(clauses))
                }
            }
            AdvExpr::Or(items) => {
                let clauses: Vec<(Occur, Box<dyn Query>)> = items
                    .iter()
                    .filter(|e| !matches!(e, AdvExpr::Nothing))
                    .map(|e| (Occur::Should, self.build_advanced(e, prefix)))
                    .collect();
                if clauses.is_empty() {
                    Box::new(EmptyQuery)
                } else if clauses.len() == 1 {
                    clauses
                        .into_iter()
                        .next()
                        .map(|(_, q)| q)
                        .unwrap_or_else(|| Box::new(EmptyQuery))
                } else {
                    Box::new(BooleanQuery::new(clauses))
                }
            }
            AdvExpr::Not(inner) => {
                let inner = self.build_advanced(inner, prefix);
                Box::new(BooleanQuery::new(vec![
                    (Occur::Must, Box::new(AllQuery) as Box<dyn Query>),
                    (Occur::MustNot, inner),
                ]))
            }
            AdvExpr::Nothing => Box::new(EmptyQuery),
        }
    }

    /// Слово по всем текстовым полям (путь/имя/заголовок/содержимое).
    fn multi_term(&self, word: &str, prefix: bool) -> Box<dyn Query> {
        let terms = stem_words(&[word.to_string()]);
        if terms.is_empty() {
            return Box::new(EmptyQuery);
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for term in &terms {
            let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for (field, boost) in [
                (self.fields.path, 5.0),
                (self.fields.name, 4.0),
                (self.fields.title, 3.0),
                (self.fields.content, 1.0),
            ] {
                let q = self.term_query(field, term, prefix);
                should.push((Occur::Should, Box::new(BoostQuery::new(q, boost))));
            }
            clauses.push((Occur::Must, Box::new(BooleanQuery::new(should))));
        }
        if clauses.len() == 1 {
            clauses
                .into_iter()
                .next()
                .map(|(_, q)| q)
                .unwrap_or_else(|| Box::new(EmptyQuery))
        } else {
            Box::new(BooleanQuery::new(clauses))
        }
    }

    fn term_query(&self, field: Field, term: &str, prefix: bool) -> Box<dyn Query> {
        let t = Term::from_field_text(field, term);
        // Однобуквенные фрагменты («Каширское ш.» / «шоссе») ищем как префикс,
        // иначе «ш» находится только как отдельное слово и теряет «шоссе».
        let prefix = prefix || term.chars().count() <= 1;
        if prefix {
            Box::new(FuzzyTermQuery::new_prefix(t, 0, true))
        } else {
            Box::new(TermQuery::new(t, IndexRecordOption::Basic))
        }
    }

    /// Все слова значения обязательны в конкретном поле почтового заголовка.
    fn email_field_query(&self, field: Field, value: &str, prefix: bool) -> Box<dyn Query> {
        let terms = stem_words(&[value.to_string()]);
        if terms.is_empty() {
            return Box::new(EmptyQuery);
        }
        let clauses: Vec<(Occur, Box<dyn Query>)> = terms
            .iter()
            .map(|term| (Occur::Must, self.term_query(field, term, prefix)))
            .collect();
        if clauses.len() == 1 {
            clauses
                .into_iter()
                .next()
                .map(|(_, q)| q)
                .unwrap_or_else(|| Box::new(EmptyQuery))
        } else {
            Box::new(BooleanQuery::new(clauses))
        }
    }

    /// Грубый предфильтр по `content` для индекса старой схемы (без email_*):
    /// все слова значения должны встретиться в тексте документа.
    fn email_content_query(&self, value: &str, prefix: bool) -> Box<dyn Query> {
        self.email_field_query(self.fields.content, value, prefix)
    }

    /// Фраза по содержимому; `slop > 0` — для `AROUND(N)`.
    fn content_phrase(&self, terms: &[String], slop: u32) -> Box<dyn Query> {
        match terms.len() {
            0 => Box::new(EmptyQuery),
            1 => Box::new(TermQuery::new(
                Term::from_field_text(self.fields.content, &terms[0]),
                IndexRecordOption::Basic,
            )),
            _ => {
                let terms: Vec<Term> = terms
                    .iter()
                    .map(|t| Term::from_field_text(self.fields.content, t))
                    .collect();
                let mut phrase = PhraseQuery::new(terms);
                if slop > 0 {
                    phrase.set_slop(slop);
                }
                Box::new(phrase)
            }
        }
    }

    /// Операторы-поля: `filetype:`, `intitle:`, `inurl:`, `allintext:` и т.п.
    fn advanced_field(&self, field: AdvField, value: &str, prefix: bool) -> Box<dyn Query> {
        let value = value.trim();
        if value.is_empty() {
            return Box::new(EmptyQuery);
        }
        let target = match field {
            AdvField::Ext => {
                let t = Term::from_field_text(
                    self.fields.ext,
                    value.trim_start_matches('.').to_lowercase().as_str(),
                );
                return Box::new(TermQuery::new(t, IndexRecordOption::Basic));
            }
            AdvField::Category => {
                let t = Term::from_field_text(self.fields.category, &value.to_lowercase());
                return Box::new(TermQuery::new(t, IndexRecordOption::Basic));
            }
            // `site:` — для локальных файлов не применим.
            AdvField::Site => return Box::new(EmptyQuery),
            AdvField::From | AdvField::To | AdvField::Cc | AdvField::Bcc | AdvField::Subject => {
                let name = match field {
                    AdvField::From => "from",
                    AdvField::To => "to",
                    AdvField::Cc => "cc",
                    AdvField::Bcc => "bcc",
                    AdvField::Subject => "subject",
                    _ => return Box::new(EmptyQuery),
                };
                return match self.fields.email.and_then(|ef| ef.by_name(name)) {
                    Some(target) => self.email_field_query(target, value, prefix),
                    None => self.email_content_query(value, prefix),
                };
            }
            AdvField::Name => self.fields.name,
            AdvField::Path => self.fields.path,
            AdvField::Content => self.fields.content,
        };
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for term in stem_words(&[value.to_string()]) {
            clauses.push((Occur::Must, self.term_query(target, &term, prefix)));
        }
        if clauses.is_empty() {
            Box::new(EmptyQuery)
        } else if clauses.len() == 1 {
            clauses
                .into_iter()
                .next()
                .map(|(_, q)| q)
                .unwrap_or_else(|| Box::new(EmptyQuery))
        } else {
            Box::new(BooleanQuery::new(clauses))
        }
    }
}

/// Стеммированные термины слова (пунктуация режется токенизатором).
fn stem_words(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for word in words {
        for token in crate::tokenizer::tokenize_stemmed(word) {
            // CJK-биграммы позиционно привязаны к первому символу: для фразы
            // последовательность задают униграммы (как в `query::parse`).
            if token.term.is_empty() || crate::tokenizer::is_cjk_bigram(&token.term) {
                continue;
            }
            out.push(token.term);
        }
    }
    out
}

/// Синтетический `ParsedQuery` для подсветки слов расширенного запроса.
fn advanced_highlight(expr: &AdvExpr) -> crate::search::query::ParsedQuery {
    let words = advanced::highlight_words(expr);
    crate::search::query::ParsedQuery {
        surface: words.clone(),
        terms: stem_words(&words),
        ..Default::default()
    }
}

fn register_tokenizer(index: &Index) {
    index.tokenizers().register(TOKENIZER, GdTokenizer);
    index.tokenizers().register(LEGACY_TOKENIZER, GdTokenizer);
}

fn load_manifest(dir: &Path) -> Option<Manifest> {
    // Потоково, без чтения всего манифеста в промежуточный Vec<u8>.
    if let Ok(file) = std::fs::File::open(manifest_path(dir))
        && let Ok(manifest) =
            bincode::deserialize_from::<_, Manifest>(std::io::BufReader::new(file))
    {
        return Some(manifest);
    }
    // Совместимость с первым прототипом (JSON-манифест): разбираем потоково.
    let file = std::fs::File::open(dir.join(MANIFEST_JSON)).ok()?;
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

fn save_manifest(dir: &Path, manifest: &Manifest) -> Result<(), String> {
    let target = manifest_path(dir);
    let tmp = target.with_extension("bin.tmp");
    {
        let file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        bincode::serialize_into(&mut writer, manifest).map_err(|e| e.to_string())?;
        std::io::Write::flush(&mut writer).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(dir.join(MANIFEST_JSON));
    Ok(())
}

fn load_hashes(dir: &Path) -> Option<HashMap<String, u64>> {
    let file = std::fs::File::open(dir.join(HASHES_FILE)).ok()?;
    bincode::deserialize_from::<_, HashMap<String, u64>>(std::io::BufReader::new(file)).ok()
}

fn save_hashes(dir: &Path, hashes: &HashMap<String, u64>) -> Result<(), String> {
    let target = dir.join(HASHES_FILE);
    let tmp = target.with_extension("bin.tmp");
    {
        let file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        bincode::serialize_into(&mut writer, hashes).map_err(|e| e.to_string())?;
        std::io::Write::flush(&mut writer).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())
}

fn content_hash(doc: &Document) -> u64 {
    if doc.content.trim().is_empty() {
        0
    } else {
        crate::search::index::content_hash(&doc.content)
    }
}

/// Создаёт или обновляет индекс. `reset` — полная переиндексация (удалить всё).
pub fn update(dir: &Path, docs: &[Document], reset: bool) -> Result<(), String> {
    let path = index_path(dir);
    let mut old = load_manifest(dir).unwrap_or_default();
    let existing = Index::open_in_dir(&path).ok();
    let compatible = existing
        .as_ref()
        .and_then(|index| Fields::from_schema(&index.schema()))
        .is_some();
    let reset = reset || existing.is_none() || !compatible;
    if reset {
        let _ = std::fs::remove_dir_all(&path);
        old = Manifest::default();
    }
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    let index = if reset {
        let (schema, _) = build_schema();
        Index::builder()
            .schema(schema)
            .settings(DocstoreConfig::v4_default().to_settings())
            .create_in_dir(&path)
            .map_err(|e| e.to_string())?
    } else {
        existing.ok_or("индекс не открылся")?
    };
    let fields = Fields::from_schema(&index.schema()).ok_or("несовместимая схема индекса")?;
    register_tokenizer(&index);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2);
    let mut writer = index
        .writer_with_num_threads(threads, 256 * 1024 * 1024)
        .map_err(|e| e.to_string())?;
    if reset {
        writer.delete_all_documents().map_err(|e| e.to_string())?;
    }
    let old_by_key: HashMap<&str, &Meta> = old.docs.iter().map(|m| (m.key.as_str(), m)).collect();
    let old_hashes = load_hashes(dir);
    let force_cad = old_hashes.is_none();
    let mut new_hashes: HashMap<String, u64> = HashMap::with_capacity(docs.len());
    let active: HashSet<String> = docs.iter().map(|d| doc_key(&d.path)).collect();
    if !reset {
        for m in &old.docs {
            if !active.contains(&m.key) {
                writer.delete_term(Term::from_field_text(fields.key, &m.key));
            }
        }
    }
    let mut manifest = Manifest {
        schema: SCHEMA_VERSION,
        docs: Vec::with_capacity(docs.len()),
    };
    for doc in docs {
        let key = doc_key(&doc.path);
        // Хэш содержимого — дорогой (весь текст документа). Если файл не менялся
        // (mtime+size те же), берём прежний хэш: иначе каждое сохранение индекса
        // заново хэшировало бы миллионы документов.
        let hash = match (
            old_by_key.get(key.as_str()),
            old_hashes.as_ref().and_then(|h| h.get(&key)).copied(),
        ) {
            (Some(meta), Some(hash)) if meta.mtime == doc.mtime_ms && meta.size == doc.size => hash,
            _ => content_hash(doc),
        };
        new_hashes.insert(key.clone(), hash);
        let hash_ok = old_hashes
            .as_ref()
            .is_none_or(|h| h.get(&key) == Some(&hash));
        let unchanged = !reset
            && !(force_cad && is_cad(&doc.file_name))
            && hash_ok
            && old_by_key
                .get(key.as_str())
                .is_some_and(|m| m.mtime == doc.mtime_ms && m.size == doc.size);
        manifest.docs.push(Meta {
            key: key.clone(),
            path: doc.path.clone(),
            file_name: doc.file_name.clone(),
            title: doc.title.clone().unwrap_or_default(),
            category: doc.category.as_xml_str().to_string(),
            size: doc.size,
            mtime: doc.mtime_ms,
        });
        if unchanged {
            continue;
        }
        if !reset {
            writer.delete_term(Term::from_field_text(fields.key, &key));
        }
        let td = build_tantivy_document(
            &fields,
            &doc.path,
            &doc.file_name,
            doc.title.as_deref().unwrap_or(""),
            doc.content.clone(),
            doc.category.as_xml_str(),
            hash,
            doc.size,
            doc.mtime_ms,
            doc.email.as_deref(),
        );
        writer.add_document(td).map_err(|e| e.to_string())?;
    }
    writer.commit().map_err(|e| e.to_string())?;
    drop(writer);
    save_manifest(dir, &manifest)?;
    save_hashes(dir, &new_hashes)?;
    Ok(())
}

fn is_cad(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "dwg" | "dxf")
}

/// Хэш содержимого документа (0 — пустое содержимое).
pub fn document_hash(doc: &Document) -> u64 {
    content_hash(doc)
}

/// Потоковый писатель Tantivy: документы добавляются порциями и коммитятся,
/// без загрузки всех документов в память (важно для миллионов файлов).
pub struct StreamWriter {
    writer: tantivy::IndexWriter,
    fields: Fields,
    dir: PathBuf,
    content_writer: Option<crate::storage::ContentStoreWriter>,
}

impl StreamWriter {
    /// Открывает существующий совместимый индекс или создаёт новый.
    pub fn open_or_create(dir: &Path) -> Result<Self, String> {
        let path = index_path(dir);
        std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        let index = match Index::open_in_dir(&path) {
            Ok(index) if Fields::from_schema(&index.schema()).is_some() => index,
            _ => {
                let _ = std::fs::remove_dir_all(&path);
                std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
                crate::storage::remove_content_store(dir);
                let (schema, _) = build_schema_external(TOKENIZER);
                Index::builder()
                    .schema(schema)
                    .settings(DocstoreConfig::v4_default().to_settings())
                    .create_in_dir(&path)
                    .map_err(|e| e.to_string())?
            }
        };
        let fields = Fields::from_schema(&index.schema()).ok_or("несовместимая схема индекса")?;
        register_tokenizer(&index);
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        let writer = index
            .writer_with_num_threads(threads, 256 * 1024 * 1024)
            .map_err(|e| e.to_string())?;
        let content_writer = if fields.content_stored {
            None
        } else {
            Some(
                crate::storage::ContentStoreWriter::open_default(dir)
                    .map_err(|e| format!("content store: {e}"))?,
            )
        };
        Ok(Self {
            writer,
            fields,
            dir: dir.to_path_buf(),
            content_writer,
        })
    }

    /// Добавляет или заменяет документы (по ключу пути) с их хэшами.
    /// Для потоковой индексации используйте [`StreamWriter::upsert_owned`]:
    /// он переносит `content` в Tantivy без лишней копии строки.
    pub fn upsert(&mut self, docs: &[(Document, u64)]) -> Result<(), String> {
        for (doc, hash) in docs {
            let content = doc.content.clone();
            self.push_document(doc, *hash, content)?;
        }
        Ok(())
    }

    /// Как [`StreamWriter::upsert`], но забирает `Document` из среза и переносит
    /// его `content` (без клонирования) в Tantivy-документ. На больших файлах
    /// это вдвое снижает пиковую память при постановке в очередь индексатора.
    pub fn upsert_owned(&mut self, docs: &mut [(Document, u64)]) -> Result<(), String> {
        for (doc, hash) in docs.iter_mut() {
            let content = std::mem::take(&mut doc.content);
            self.push_document(doc, *hash, content)?;
        }
        Ok(())
    }

    fn push_document(&mut self, doc: &Document, hash: u64, content: String) -> Result<(), String> {
        if let Some(cw) = self.content_writer.as_mut()
            && hash != 0
            && !content.is_empty()
        {
            cw.put(hash, &content)
                .map_err(|e| format!("content store: {e}"))?;
        }
        let key = doc_key(&doc.path);
        self.writer
            .delete_term(Term::from_field_text(self.fields.key, &key));
        let td = build_tantivy_document(
            &self.fields,
            &doc.path,
            &doc.file_name,
            doc.title.as_deref().unwrap_or(""),
            content,
            doc.category.as_xml_str(),
            hash,
            doc.size,
            doc.mtime_ms,
            doc.email.as_deref(),
        );
        self.writer.add_document(td).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Удаляет документы по сырым путям документов (как в `docs_meta`, например
    /// файлы, пропавшие с диска). Внутри путь хэшируется в ключ `doc_key` — тот же,
    /// что пишет [`StreamWriter::upsert`]; передавать сюда уже хэшированные ключи нельзя.
    pub fn delete_keys(&mut self, paths: &[String]) -> Result<(), String> {
        for path in paths {
            let key = doc_key(path);
            self.writer
                .delete_term(Term::from_field_text(self.fields.key, &key));
        }
        Ok(())
    }

    /// Фиксирует порцию на диске — изменения сразу видны поиску.
    pub fn commit(&mut self) -> Result<(), String> {
        self.writer.commit().map_err(|e| e.to_string())?;
        if let Some(cw) = self.content_writer.as_mut() {
            cw.flush_index()
                .map_err(|e| format!("content store index: {e}"))?;
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Метаданные из старого манифеста + хэшей (миграция на `docs_meta.bin`).
pub fn export_legacy_meta(dir: &Path) -> Vec<crate::storage::DocMeta> {
    let manifest = load_manifest(dir).unwrap_or_default();
    let hashes = load_hashes(dir).unwrap_or_default();
    manifest
        .docs
        .into_iter()
        .map(|m| crate::storage::DocMeta {
            hash: hashes.get(&m.key).copied().unwrap_or(0),
            path: m.path,
            file_name: m.file_name,
            title: m.title,
            category: m.category,
            size: m.size,
            mtime_ms: m.mtime,
        })
        .collect()
}

/// Перезаписывает `tantivy_manifest.bin` и `tantivy_hashes.bin` по полной карте
/// метаданных (потоково, без сборки всех `Meta` в памяти).
pub fn write_meta_files(dir: &Path, meta: &crate::storage::DocInfoMap) -> Result<(), String> {
    // Манифест: bincode(Manifest { schema, docs: Vec<Meta> }) = schema + u64 len + Meta...
    let target = manifest_path(dir);
    let tmp = target.with_extension("bin.tmp");
    {
        let file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        use std::io::Write as _;
        // Пишем schema и длину так же, как bincode сериализует Vec.
        bincode::serialize_into(&mut writer, &SCHEMA_VERSION).map_err(|e| e.to_string())?;
        writer
            .write_all(&(meta.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        for (path, m) in meta {
            let entry = Meta {
                key: doc_key(path),
                path: path.clone(),
                file_name: m.file_name.clone(),
                title: m.title.clone(),
                category: m.category.clone(),
                size: m.size,
                mtime: m.mtime_ms,
            };
            bincode::serialize_into(&mut writer, &entry).map_err(|e| e.to_string())?;
        }
        writer.flush().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(dir.join(MANIFEST_JSON));

    // Хэши: bincode(HashMap<String, u64>) = u64 len + (String, u64)...
    let target = dir.join(HASHES_FILE);
    let tmp = target.with_extension("bin.tmp");
    {
        let file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        use std::io::Write as _;
        writer
            .write_all(&(meta.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        for (path, m) in meta {
            let key = doc_key(path);
            bincode::serialize_into(&mut writer, &(key, m.hash)).map_err(|e| e.to_string())?;
        }
        writer.flush().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    Ok(())
}

/// Сниппет вокруг первого вхождения термина запроса (surface-форма).
/// Параметры/результат пересборки Tantivy-индекса в схему v2 (V2).
#[derive(Debug, Clone)]
pub struct V2RebuildReport {
    pub documents: usize,
    pub source_documents: u64,
    pub resumed_from: u64,
    pub segments_before: usize,
    pub segments_after: usize,
    pub batches: u64,
}

#[derive(Serialize, Deserialize)]
struct V2Checkpoint {
    version: u32,
    source_generation: i64,
    source_docs: u64,
    processed: u64,
}

fn v2_checkpoint_path(next: &Path) -> PathBuf {
    next.join(V2_CHECKPOINT_FILE)
}

fn read_v2_checkpoint(next: &Path) -> Option<V2Checkpoint> {
    let bytes = std::fs::read(v2_checkpoint_path(next)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_v2_checkpoint(next: &Path, cp: &V2Checkpoint) -> Result<(), String> {
    std::fs::create_dir_all(next).map_err(|e| e.to_string())?;
    let target = v2_checkpoint_path(next);
    let tmp = target.with_extension("checkpoint.tmp");
    let payload = serde_json::to_vec(cp).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, payload).map_err(|e| e.to_string())?;
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())
}

/// Пересобирает Tantivy-индекс в схему v2 из старого docstore + `docs_meta`
/// (без чтения исходных файлов): новые опции полей, merge сегментов, GC,
/// чекпоинты по батчам для возобновления. Старый каталог только читается.
pub fn rebuild_v2_index(
    current: &Path,
    next: &Path,
    meta: &mut crate::storage::DocInfoMap,
) -> Result<V2RebuildReport, String> {
    rebuild_index(current, next, meta, false, DocstoreConfig::default(), false)
}

/// Этап V3: кандидат с дедупликацией контента — полный `content` хранится
/// только у канонического документа группы hash, остальные пути группы
/// индексируются как metadata-only копии; `docs_dups.bin` строится из meta.
pub fn rebuild_v3_index(
    current: &Path,
    next: &Path,
    meta: &mut crate::storage::DocInfoMap,
) -> Result<V2RebuildReport, String> {
    rebuild_index(current, next, meta, true, DocstoreConfig::default(), false)
}

/// Этап V4: кандидат V3 (дедуп) с настраиваемым сжатием docstore (zstd/LZ4).
pub fn rebuild_v4_index(
    current: &Path,
    next: &Path,
    meta: &mut crate::storage::DocInfoMap,
    docstore: DocstoreConfig,
) -> Result<V2RebuildReport, String> {
    rebuild_index(current, next, meta, true, docstore, false)
}

/// Этап V5: кандидат с дедупликацией и внешним content-addressed store:
/// `content` индексируется, но не хранится в docstore Tantivy; тексты лежат в
/// `docs_content.dat/.idx` (zstd, один раз на hash).
pub fn rebuild_v5_index(
    current: &Path,
    next: &Path,
    meta: &mut crate::storage::DocInfoMap,
    docstore: DocstoreConfig,
) -> Result<V2RebuildReport, String> {
    rebuild_index(current, next, meta, true, docstore, true)
}

fn rebuild_index(
    current: &Path,
    next: &Path,
    meta: &mut crate::storage::DocInfoMap,
    dedup: bool,
    docstore: DocstoreConfig,
    external_content: bool,
) -> Result<V2RebuildReport, String> {
    use std::time::{Duration, Instant};
    const COMMIT_DOCS: usize = 20_000;
    const COMMIT_SECS: u64 = 15;

    let src_path = current.join(DIR_NAME);
    if !src_path.join("meta.json").exists() {
        return Err("исходный Tantivy-индекс не найден".to_string());
    }
    let src_index =
        Index::open_in_dir(&src_path).map_err(|e| format!("открытие старого индекса: {e}"))?;
    register_tokenizer(&src_index);
    let src_fields = Fields::from_schema(&src_index.schema())
        .ok_or_else(|| "несовместимая схема старого индекса".to_string())?;
    let src_reader = src_index
        .reader()
        .map_err(|e| format!("reader старого индекса: {e}"))?;
    let src_searcher = src_reader.searcher();
    let source_docs = src_searcher.num_docs();
    let segments_before = src_searcher.segment_readers().len();
    let source_generation = crate::storage::generation(current).unwrap_or(0);

    let dst_path = index_path(next);
    let expected_settings = docstore.to_settings();
    let custom_compression = docstore.compression != DocstoreCompression::Lz4;
    let cp_version = if external_content {
        5u32
    } else if custom_compression {
        4u32
    } else if dedup {
        2u32
    } else {
        1u32
    };
    let mut resumed_from = 0u64;
    let mut resume_ok = false;
    if let Some(cp) = read_v2_checkpoint(next)
        && cp.version == cp_version
        && cp.source_generation == source_generation
        && cp.source_docs == source_docs
        && cp.processed <= source_docs
        && dst_path.join("meta.json").exists()
    {
        resumed_from = cp.processed;
        resume_ok = true;
    }

    let index = if resume_ok
        && let Ok(index) = Index::open_in_dir(&dst_path)
        && *index.settings() == expected_settings
    {
        index
    } else {
        let _ = std::fs::remove_dir_all(&dst_path);
        let _ = std::fs::remove_file(v2_checkpoint_path(next));
        crate::storage::remove_content_store(next);
        if let Err(e) = std::fs::create_dir_all(&dst_path) {
            return Err(format!("создание каталога кандидата: {e}"));
        }
        let (schema, _) = if external_content {
            build_schema_external(TOKENIZER)
        } else {
            build_schema()
        };
        Index::builder()
            .schema(schema)
            .settings(expected_settings)
            .create_in_dir(&dst_path)
            .map_err(|e| format!("создание Tantivy-кандидата: {e}"))?
    };
    register_tokenizer(&index);
    let (new_schema, new_fields) = if external_content {
        build_schema_external(TOKENIZER)
    } else {
        build_schema()
    };
    if index.schema() != new_schema {
        return Err("кандидат создан со старой схемой; пересборка отменена".to_string());
    }
    let mut content_writer = if external_content {
        Some(
            crate::storage::ContentStoreWriter::open_default(next)
                .map_err(|e| format!("content store кандидата: {e}"))?,
        )
    } else {
        None
    };
    let src_content_store =
        (!src_fields.content_stored).then(|| crate::storage::ContentStore::load(current));
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2);
    let mut writer: tantivy::IndexWriter = index
        .writer_with_num_threads(threads, 256 * 1024 * 1024)
        .map_err(|e| format!("writer кандидата: {e}"))?;
    let cp0 = V2Checkpoint {
        version: cp_version,
        source_generation,
        source_docs,
        processed: resumed_from,
    };
    write_v2_checkpoint(next, &cp0)?;

    let mut processed = 0u64;
    let mut since_commit = 0usize;
    let mut batches = 0u64;
    let mut last_commit = Instant::now();
    let mut seen: HashSet<String> = HashSet::with_capacity(source_docs.min(2_000_000) as usize);

    let get_str = |doc: &TantivyDocument, field: Field| -> String {
        doc.get_first(field)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    // Канонический путь для V3: минимум по всем документам docstore.
    let mut dedup_state = if !dedup {
        DedupState::default()
    } else if meta.len() as u64 == source_docs {
        DedupState::from_meta(meta)
    } else {
        let mut prepass = DedupState::default();
        for (seg_idx, seg) in src_searcher.segment_readers().iter().enumerate() {
            let store = seg
                .get_store_reader(4)
                .map_err(|e| format!("prepass docstore сегмента {seg_idx}: {e}"))?;
            for doc_res in store.iter::<TantivyDocument>(seg.alive_bitset()) {
                let doc = doc_res.map_err(|e| format!("prepass docstore: {e}"))?;
                let path = get_str(&doc, src_fields.path);
                let hash = doc
                    .get_first(src_fields.hash.unwrap_or(src_fields.size))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                prepass.consider(hash, &path);
            }
        }
        prepass
    };
    for (seg_idx, seg) in src_searcher.segment_readers().iter().enumerate() {
        let store = seg
            .get_store_reader(4)
            .map_err(|e| format!("docstore сегмента {seg_idx}: {e}"))?;
        for doc_res in store.iter::<TantivyDocument>(seg.alive_bitset()) {
            let doc = doc_res.map_err(|e| format!("чтение документа старого docstore: {e}"))?;
            let path = get_str(&doc, src_fields.path);
            let file_name = get_str(&doc, src_fields.name);
            let mut title = get_str(&doc, src_fields.title);
            let hash = doc
                .get_first(src_fields.hash.unwrap_or(src_fields.size))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let source_is_copy = dedup
                && hash != 0
                && dedup_state
                    .canonical(hash)
                    .is_some_and(|canon| canon != path.as_str());
            let size = doc
                .get_first(src_fields.size)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let mtime = doc
                .get_first(src_fields.mtime)
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let info = meta.get(&path);
            let category = info
                .map(|i| i.category.clone())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "file".to_string());
            if title.is_empty()
                && let Some(i) = info
            {
                title = i.title.clone();
            }
            seen.insert(path.clone());
            meta.insert(
                path.clone(),
                crate::storage::DocInfo {
                    file_name: file_name.clone(),
                    title: title.clone(),
                    category: category.clone(),
                    size,
                    mtime_ms: mtime,
                    hash,
                },
            );
            processed += 1;
            if processed <= resumed_from {
                continue;
            }
            let content = if src_fields.content_stored {
                get_str(&doc, src_fields.content)
            } else if source_is_copy {
                String::new()
            } else {
                src_content_store
                    .as_ref()
                    .and_then(|s| s.get(hash))
                    .unwrap_or_default()
            };
            writer.delete_term(Term::from_field_text(new_fields.key, &doc_key(&path)));
            let content = if dedup && hash != 0 {
                match dedup_state.canonical(hash).map(str::to_owned) {
                    None => {
                        dedup_state.set_canonical(hash, path.clone());
                        content
                    }
                    Some(canon) if canon == path => content,
                    Some(_) => String::new(),
                }
            } else {
                content
            };
            if external_content
                && hash != 0
                && !content.is_empty()
                && let Some(cw) = content_writer.as_mut()
            {
                cw.put(hash, &content)
                    .map_err(|e| format!("content store кандидата: {e}"))?;
            }
            let td = build_tantivy_document(
                &new_fields,
                &path,
                &file_name,
                &title,
                content,
                &category,
                hash,
                size,
                mtime,
                None,
            );
            writer
                .add_document(td)
                .map_err(|e| format!("добавление документа {path}: {e}"))?;
            since_commit += 1;
            if since_commit >= COMMIT_DOCS
                || (since_commit > 0 && last_commit.elapsed() >= Duration::from_secs(COMMIT_SECS))
            {
                writer
                    .commit()
                    .map_err(|e| format!("commit кандидата: {e}"))?;
                if let Some(cw) = content_writer.as_mut() {
                    cw.flush_index()
                        .map_err(|e| format!("content store кандидата: {e}"))?;
                }
                batches += 1;
                since_commit = 0;
                last_commit = Instant::now();
                let cp = V2Checkpoint {
                    version: cp_version,
                    source_generation,
                    source_docs,
                    processed,
                };
                write_v2_checkpoint(next, &cp)?;
                if external_content {
                    eprintln!("v5: пересборка {processed}/{source_docs} документов");
                } else if dedup {
                    eprintln!(
                        "v3/v4 ({}): пересборка {processed}/{source_docs} документов",
                        docstore.label()
                    );
                } else {
                    eprintln!("v2: пересобрано {processed}/{source_docs} документов");
                }
            }
        }
    }

    if since_commit > 0 {
        writer
            .commit()
            .map_err(|e| format!("финальный commit кандидата: {e}"))?;
        batches += 1;
    }
    if let Some(cw) = content_writer.take() {
        cw.finish()
            .map_err(|e| format!("content store кандидата: {e}"))?;
    }
    let cp_end = V2Checkpoint {
        version: cp_version,
        source_generation,
        source_docs,
        processed: source_docs.max(processed),
    };
    write_v2_checkpoint(next, &cp_end)?;

    meta.retain(|path, _| seen.contains(path));
    let meta_for_dups = meta;
    if dedup {
        crate::storage::save_dups(next, meta_for_dups)
            .map_err(|e| format!("сайдкар дубликатов кандидата: {e}"))?;
    }

    // Сначала дожидаемся фоновых авто-merge после чекпоинт-коммитов и
    // закрываем первый писатель. Иначе явный merge гоняется с фоновыми (на
    // большом индексе это давало ошибку SegmentManager: часть сегментов уже
    // слита автоматически). Затем новым писателем с NoMergePolicy сливаем
    // оставшиеся сегменты одним проходом без конкурентов.
    writer
        .wait_merging_threads()
        .map_err(|e| format!("завершение фоновых merge кандидата: {e}"))?;
    let mut merger: tantivy::IndexWriter = index
        .writer_with_num_threads(threads, 64 * 1024 * 1024)
        .map_err(|e| format!("writer merge кандидата: {e}"))?;
    merger.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
    let mut ids = index
        .searchable_segment_ids()
        .map_err(|e| format!("список сегментов кандидата: {e}"))?;
    if ids.len() > 1 {
        ids.sort();
        merger
            .merge(&ids)
            .wait()
            .map_err(|e| format!("merge сегментов кандидата: {e}"))?;
    }
    merger
        .garbage_collect_files()
        .wait()
        .map_err(|e| format!("GC кандидата: {e}"))?;
    merger
        .wait_merging_threads()
        .map_err(|e| format!("завершение merge кандидата: {e}"))?;

    let check_index =
        Index::open_in_dir(&dst_path).map_err(|e| format!("проверка кандидата: {e}"))?;
    let check_reader = check_index
        .reader()
        .map_err(|e| format!("reader кандидата: {e}"))?;
    let check_searcher = check_reader.searcher();
    let documents = check_searcher.num_docs() as usize;
    let segments_after = check_searcher.segment_readers().len();
    if documents as u64 != source_docs {
        return Err(format!(
            "проверка кандидата: документов {documents}, ожидалось {source_docs}"
        ));
    }
    Ok(V2RebuildReport {
        documents,
        source_documents: source_docs,
        resumed_from,
        segments_before,
        segments_after,
        batches,
    })
}

fn make_snippet(
    content: &str,
    pq: &crate::search::query::ParsedQuery,
) -> (String, Option<(usize, usize)>) {
    if content.trim().is_empty() {
        return (String::new(), None);
    }
    let mut terms: Vec<&str> = pq.surface.iter().map(String::as_str).collect();
    if terms.is_empty() {
        terms = pq.terms.iter().map(String::as_str).collect();
    }
    // Центрируемся на самом длинном термине: «11236» важнее, чем «03».
    terms.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));
    let found = find_term_in_content(content, &terms);
    let (a, b) = match found {
        Some(v) => v,
        None => {
            return (content.chars().take(280).collect(), None);
        }
    };
    // Позиции посчитаны по строке в нижнем регистре; в исходной строке они обязаны
    // попадать на границы символов (иначе срез паникует).
    let a = floor_char_boundary(content, a);
    let b = floor_char_boundary(content, b).max(a);
    let start = content[..a]
        .char_indices()
        .rev()
        .nth(110)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let end = content[b..]
        .char_indices()
        .nth(180)
        .map(|(i, _)| b + i)
        .unwrap_or(content.len());
    let end = floor_char_boundary(content, end).max(start);
    let snippet = content[start..end].trim().to_string();
    let shift = content[start..end].len() - content[start..end].trim_start().len();
    let rel_a = a.saturating_sub(start).saturating_sub(shift);
    let rel_b = (b - start).saturating_sub(shift);
    (snippet, Some((rel_a.min(rel_b), rel_b)))
}

/// Ищет первое вхождение любого термина в тексте, понижая регистр **окнами**
/// по 64 КБ (а не всей строки целиком): для больших PDF/DWG это экономит
/// мегабайтные копии на каждый результат. Термины проверяются в переданном
/// порядке (самый длинный первым) в пределах первого окна с совпадением.
fn find_term_in_content(content: &str, terms: &[&str]) -> Option<(usize, usize)> {
    let needles: Vec<String> = terms
        .iter()
        .filter(|t| t.chars().count() >= 2)
        .map(|t| t.to_lowercase())
        .collect();
    if needles.is_empty() {
        return None;
    }
    const WINDOW: usize = 64 * 1024;
    const OVERLAP: usize = 8 * 1024;
    let mut start = 0usize;
    loop {
        let end = floor_char_boundary(content, start + WINDOW);
        let window = &content[start..end];
        let lower = window.to_lowercase();
        // У некоторых букв (İ, ẞ) длина при смене регистра меняется — такое окно
        // пропускаем (как и раньше весь текст с такой буквой шёл без подсветки).
        if lower.len() == window.len() {
            for needle in &needles {
                if let Some(pos) = lower.find(needle.as_str()) {
                    return Some((start + pos, start + pos + needle.len()));
                }
            }
        }
        if end >= content.len() {
            return None;
        }
        start = floor_char_boundary(content, (end - OVERLAP).max(start + 1));
    }
}

/// Ближайшая граница символа `<= index` (в байтах).
fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_selection_can_be_injected_explicitly_in_tests() {
        assert!(
            !engine_enabled(None, true),
            "по умолчанию в unit-тестах legacy"
        );
        assert!(
            engine_enabled(None, false),
            "в обычной сборке Tantivy включён"
        );
        assert!(
            engine_enabled(Some("tantivy"), true),
            "явное включение в тестах"
        );
        assert!(engine_enabled(Some("on"), true));
        assert!(!engine_enabled(Some("legacy"), false));
        assert!(!engine_enabled(Some("off"), true));
    }

    #[test]
    fn snippet_finds_term_beyond_first_window() {
        // Текст длиннее окна поиска (64 КБ): термин находится в следующих окнах.
        let mut content = "x ".repeat(50_000);
        content.push_str("иголка в стоге");
        let pq = parse_query("иголка");
        let (snippet, highlight) = make_snippet(&content, &pq);
        assert!(snippet.contains("иголка"), "сниппет: {snippet}");
        assert!(highlight.is_some(), "подсветка найдена");
    }

    #[test]
    fn snippet_centers_on_numeric_value() {
        let content = format!("{} -11236.03 {}", "x ".repeat(300), "y ".repeat(300));
        let pq = parse_query("-11236,03");
        let (snippet, highlight) = make_snippet(&content, &pq);
        assert!(snippet.contains("11236"), "сниппет: {snippet}");
        let (a, b) = highlight.expect("подсветка");
        assert!(snippet.is_char_boundary(a) && snippet.is_char_boundary(b));
        assert!(
            snippet[a..b].contains("11236"),
            "подсветка {}..{} = {:?}",
            a,
            b,
            &snippet[a..b]
        );
    }

    #[test]
    fn snippet_does_not_panic_on_case_mapping_length_change() {
        // «ẞ» занимает 3 байта, «ß» — 2; «İ» наоборот растёт. Итоговая длина
        // строки в нижнем регистре совпадает, но границы символов смещаются.
        let pq = parse_query("ẞx");
        let (snippet, highlight) = make_snippet("ẞİx и ещё текст", &pq);
        assert!(!snippet.is_empty());
        if let Some((a, b)) = highlight {
            assert!(snippet.is_char_boundary(a) && snippet.is_char_boundary(b));
        }
    }

    #[test]
    fn tokenizer_stems_and_keeps_offsets() {
        let mut t = GdTokenizer;
        let mut stream = t.token_stream("Проектирование отчёта");
        let mut terms = Vec::new();
        while stream.advance() {
            terms.push(stream.token().text.clone());
        }
        assert!(!terms.is_empty());
        assert!(terms.iter().all(|t| !t.is_empty()));
    }

    #[test]
    fn tokenizer_stream_advances_lazily_with_positions() {
        let mut t = GdTokenizer;
        let mut stream = t.token_stream("hello, world world");
        let mut seen = Vec::new();
        while stream.advance() {
            let tok = stream.token();
            seen.push((
                tok.offset_from,
                tok.offset_to,
                tok.position,
                tok.position_length,
                tok.text.clone(),
            ));
        }
        assert_eq!(seen.len(), 3, "три слова: {seen:?}");
        assert_eq!((seen[0].0, seen[0].1, seen[0].2), (0, 5, 0));
        assert_eq!((seen[1].0, seen[1].1, seen[1].2), (7, 12, 1));
        assert_eq!((seen[2].0, seen[2].1, seen[2].2), (13, 18, 2));
        assert!(seen.iter().all(|t| t.3 == 1 && !t.4.is_empty()));
        assert!(!stream.advance());
    }

    #[test]
    fn tokenizer_handles_large_text_without_collecting_tokens() {
        // Без Vec<Token> потоковый токенизатор переваривает большой текст
        // с постоянным потреблением памяти (раньше здесь рос Vec на все слова).
        let mut text = String::with_capacity(2 * 1024 * 1024);
        for i in 0..60_000 {
            text.push_str("проектная документация ");
            if i % 100 == 0 {
                text.push('\n');
            }
        }
        let mut t = GdTokenizer;
        let mut stream = t.token_stream(&text);
        let mut count = 0usize;
        while stream.advance() {
            count += 1;
        }
        assert_eq!(count, 120_000);
    }

    #[test]
    fn tantivy_dir_filter_matches_folder_name_before_limit() {
        let dir = std::env::temp_dir().join(format!(
            "poiskovik_tantivy_dir_filter_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make = |path: &str, name: &str, content: &str| Document {
            id: 0,
            path: path.into(),
            file_name: name.into(),
            category: Category::File,
            size: content.len() as u64,
            mtime_ms: 1,
            title: None,
            content: content.into(),
            email: None,
        };
        let mut docs = vec![
            make(
                "N:\\other\\1695.20-ТКР1.1.3+СВОР\\target.pdf",
                "target.pdf",
                "projectmarker",
            ),
            make(
                "N:\\other\\1695.20-ТКР1.1.3+СВОР.pdf",
                "1695.20-ТКР1.1.3+СВОР.pdf",
                "projectmarker",
            ),
        ];
        for i in 0..20 {
            docs.push(make(
                &format!("N:\\other\\ranked{i}\\file.txt"),
                "file.txt",
                "projectmarker projectmarker projectmarker",
            ));
        }
        let mut writer = StreamWriter::open_or_create(&dir).expect("writer");
        for doc in &docs {
            let hash = document_hash(doc);
            writer.upsert(&[(doc.clone(), hash)]).unwrap();
        }
        writer.commit().unwrap();
        let engine = TantivyEngine::open(&dir).expect("открытие индекса");
        let opts = SearchOptions {
            limit: 1,
            dir_filter: Some("1695.20-ТКР1.1.3+СВОР".into()),
            ..Default::default()
        };
        let (hits, total) = engine.search_with_total("projectmarker", &opts);
        assert_eq!(total, 1, "фильтр применяется до limit");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file_name, "target.pdf");

        let (hits, total) = engine.search_with_total(
            "projectmarker",
            &SearchOptions {
                limit: 5,
                dir_filter: Some("other ТКР1.1.3".into()),
                ..Default::default()
            },
        );
        assert_eq!(total, 1);
        assert_eq!(hits[0].file_name, "target.pdf");

        let (hits, total) = engine.search_with_total(
            "projectmarker",
            &SearchOptions {
                limit: 5,
                dir_filter: Some("target.pdf".into()),
                ..Default::default()
            },
        );
        assert_eq!(total, 0);
        assert!(hits.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_update_does_not_duplicate_documents() {
        let dir = std::env::temp_dir().join("poiskovik_tantivy_update");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let doc = Document {
            id: 0,
            path: "C:\\docs\\note.txt".into(),
            file_name: "note.txt".into(),
            category: Category::Text,
            size: 10,
            mtime_ms: 1,
            title: Some("note".into()),
            content: "уникальноезначение 42".into(),
            email: None,
        };
        update(&dir, std::slice::from_ref(&doc), true).unwrap();
        update(&dir, std::slice::from_ref(&doc), false).unwrap();
        let engine = TantivyEngine::open(&dir).expect("индекс открыт");
        assert_eq!(engine.len(), 1, "документ не должен дублироваться");
        let (hits, _) = engine.search_with_total("уникальноезначение", &SearchOptions::default());
        assert_eq!(hits.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_writer_upserts_deletes_and_writes_meta_files() {
        let dir = std::env::temp_dir().join("poiskovik_tantivy_stream");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let doc = Document {
            id: 0,
            path: "C:\\docs\\stream.txt".into(),
            file_name: "stream.txt".into(),
            category: Category::Text,
            size: 12,
            mtime_ms: 5,
            title: None,
            content: "потоковыйдокумент".into(),
            email: None,
        };
        let hash = document_hash(&doc);
        let mut writer = StreamWriter::open_or_create(&dir).expect("writer");
        writer.upsert(&[(doc.clone(), hash)]).unwrap();
        writer.commit().unwrap();
        let engine = TantivyEngine::open(&dir).expect("индекс открыт");
        assert_eq!(engine.len(), 1);
        assert_eq!(
            engine
                .search("потоковыйдокумент", &SearchOptions::default())
                .len(),
            1
        );

        let mut meta = crate::storage::DocInfoMap::new();
        meta.insert(
            doc.path.clone(),
            crate::storage::DocInfo::from_document(&doc, hash),
        );
        write_meta_files(&dir, &meta).unwrap();
        let manifest = load_manifest(&dir).expect("манифест");
        assert_eq!(manifest.docs.len(), 1);
        assert_eq!(manifest.docs[0].path, doc.path);
        let hashes = load_hashes(&dir).expect("хэши");
        assert_eq!(hashes.get(&doc_key(&doc.path)), Some(&hash));
        let exported = export_legacy_meta(&dir);
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].hash, hash);

        writer.delete_keys(std::slice::from_ref(&doc.path)).unwrap();
        writer.commit().unwrap();
        let engine = TantivyEngine::open(&dir).expect("индекс открыт");
        assert_eq!(engine.len(), 0, "удалённый документ исчез из индекса");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_writer_opens_index_with_legacy_gdesktop_tokenizer() {
        let dir = std::env::temp_dir().join("poiskovik_tantivy_legacy_tokenizer");
        let _ = std::fs::remove_dir_all(&dir);
        let path = index_path(&dir);
        std::fs::create_dir_all(&path).unwrap();
        // Индекс создан версией 0.2.18–0.2.19: в схеме токенизатор `gdesktop`.
        let (schema, _) = build_schema_with_tokenizer(LEGACY_TOKENIZER);
        Index::create_in_dir(&path, schema).unwrap();

        let doc = Document {
            id: 0,
            path: "C:\\docs\\legacy.txt".into(),
            file_name: "legacy.txt".into(),
            category: Category::Text,
            size: 7,
            mtime_ms: 5,
            title: None,
            content: "обновление индекса".into(),
            email: None,
        };
        let hash = document_hash(&doc);
        let mut writer = StreamWriter::open_or_create(&dir)
            .expect("существующий индекс со старым токенизатором должен открываться");
        writer.upsert(&[(doc.clone(), hash)]).unwrap();
        writer.commit().unwrap();

        let engine = TantivyEngine::open(&dir).expect("открытие движка");
        assert_eq!(engine.len(), 1);
        assert_eq!(
            engine.search("обновление", &SearchOptions::default()).len(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_json_migration_and_bincode_roundtrip() {
        let dir = std::env::temp_dir().join(format!("poiskovik_manifest_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = Manifest {
            schema: 1,
            docs: vec![Meta {
                key: "c:\\a.txt".into(),
                path: "C:\\a.txt".into(),
                file_name: "a.txt".into(),
                title: String::new(),
                category: "file".into(),
                size: 3,
                mtime: 10,
            }],
        };
        std::fs::write(dir.join(MANIFEST_JSON), serde_json::to_vec(&old).unwrap()).unwrap();
        let migrated = load_manifest(&dir).expect("JSON-манифест читается потоково");
        assert_eq!(migrated.docs.len(), 1);
        assert_eq!(migrated.docs[0].path, "C:\\a.txt");
        save_manifest(&dir, &migrated).unwrap();
        assert!(
            !dir.join(MANIFEST_JSON).exists(),
            "после сохранения JSON-манифест удалён"
        );
        let loaded = load_manifest(&dir).expect("bincode-манифест");
        assert_eq!(loaded.docs.len(), 1);
        assert_eq!(loaded.docs[0].key, "c:\\a.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn advanced_syntax_is_applied() {
        let dir = std::env::temp_dir().join("poiskovik_tantivy_advanced");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let doc = |path: &str, content: &str| Document {
            id: 0,
            path: path.into(),
            file_name: path.rsplit('\\').next().unwrap_or(path).into(),
            category: Category::Text,
            size: content.len() as u64,
            mtime_ms: 1,
            title: None,
            content: content.into(),
            email: None,
        };
        let docs = vec![
            doc(
                "C:\\docs\\Смета на ремонт.docx",
                "ремонт дороги кино москва смета",
            ),
            doc("C:\\docs\\План.dwg", "чертёж дороги план"),
            doc("C:\\docs\\Отчёт.pdf", "отчёт за год кино"),
        ];
        update(&dir, &docs, true).unwrap();
        let engine = TantivyEngine::open(&dir).expect("индекс открыт");
        let search = |query: &str| -> Vec<String> {
            let opts = SearchOptions {
                advanced: true,
                ..Default::default()
            };
            let mut names: Vec<String> = engine
                .search(query, &opts)
                .into_iter()
                .map(|h| h.file_name)
                .collect();
            names.sort();
            names
        };

        assert_eq!(search("ремонт И дороги"), vec!["Смета на ремонт.docx"], "И");
        assert_eq!(
            search("план ИЛИ отчёт"),
            vec!["Отчёт.pdf", "План.dwg"],
            "ИЛИ"
        );
        assert_eq!(search("кино НЕ москва"), vec!["Отчёт.pdf"], "НЕ");
        assert_eq!(
            search(r#""кино москва""#),
            vec!["Смета на ремонт.docx"],
            "точная фраза"
        );
        assert!(
            search(r#""москва кино""#).is_empty(),
            "точная фраза не должна находить обратный порядок"
        );
        assert_eq!(
            search("«москва кино»"),
            vec!["Смета на ремонт.docx"],
            "нестрогая фраза — любой порядок"
        );
        assert_eq!(search("filetype:dwg"), vec!["План.dwg"], "filetype:");
        assert_eq!(
            search("intitle:смета"),
            vec!["Смета на ремонт.docx"],
            "intitle:"
        );
        assert_eq!(search("inurl:docs").len(), 3, "inurl: — по пути");
        assert_eq!(
            search(r#""кино" AROUND(1) "москва""#),
            vec!["Смета на ремонт.docx"],
            "AROUND(N)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_v2_hygiene_options_keep_content_positions() {
        use tantivy::schema::FieldType;
        let (schema, fields) = build_schema();
        let text_opts = |field: Field| -> &TextOptions {
            match schema.get_field_entry(field).field_type() {
                FieldType::Str(opts) => opts,
                _ => panic!("ожидалось текстовое поле"),
            }
        };
        for field in [fields.path, fields.name, fields.title] {
            let opts = text_opts(field);
            let idx = opts.get_indexing_options().expect("indexed");
            assert_eq!(idx.index_option(), IndexRecordOption::WithFreqs);
            assert!(
                idx.fieldnorms(),
                "path/name/title: fieldnorms нужны для BM25-ранжирования"
            );
            assert!(opts.is_stored());
        }
        let content = text_opts(fields.content);
        let content_idx = content.get_indexing_options().expect("content indexed");
        assert_eq!(
            content_idx.index_option(),
            IndexRecordOption::WithFreqsAndPositions
        );
        assert!(content_idx.fieldnorms(), "content: нормы нужны для BM25");
        assert!(content.is_stored());
        assert!(
            !text_opts(fields.key).is_stored(),
            "key не хранится в docstore"
        );
        assert!(!text_opts(fields.path_lc).is_stored());
        assert!(!text_opts(fields.ext).is_stored());
        assert!(
            text_opts(fields.category).is_stored(),
            "category нужна SearchHit"
        );
    }

    #[test]
    fn v2_rebuild_from_v1_docstore_preserves_phrase_and_category() {
        let base = std::env::temp_dir().join(format!(
            "poiskovik_v2_rebuild_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let old_root = base.join("current");
        let new_root = base.join("next");
        let old_path = old_root.join("tantivy");
        std::fs::create_dir_all(&old_path).unwrap();

        // Схема v1 (как в индексе до V2): все текстовые поля с позициями,
        // path/name/title с fieldnorms, key в docstore.
        let text = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(TOKENIZER)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        let mut b = Schema::builder();
        let okey = b.add_text_field("key", tantivy::schema::STRING | tantivy::schema::STORED);
        let opath = b.add_text_field("path", text.clone());
        let opath_lc = b.add_text_field("path_lc", tantivy::schema::STRING);
        let oname = b.add_text_field("name", text.clone());
        let otitle = b.add_text_field("title", text.clone());
        let ocontent = b.add_text_field("content", text);
        let oext = b.add_text_field("ext", tantivy::schema::STRING);
        let ocategory = b.add_text_field("category", tantivy::schema::STRING);
        let ohash = b.add_u64_field("hash", tantivy::schema::FAST | tantivy::schema::STORED);
        let osize = b.add_u64_field("size", tantivy::schema::FAST | tantivy::schema::STORED);
        let omtime = b.add_i64_field("mtime", tantivy::schema::FAST | tantivy::schema::STORED);
        let old_index = Index::create_in_dir(&old_path, b.build()).unwrap();
        register_tokenizer(&old_index);

        let p1 = "C:\\docs\\old_phrase.txt".to_string();
        let p2 = "C:\\docs\\old_gap.txt".to_string();
        let add_old = |writer: &tantivy::IndexWriter, path: &String, content: &str, hash: u64| {
            let key = doc_key(path);
            let mut td = TantivyDocument::default();
            td.add_text(okey, &key);
            td.add_text(opath, path);
            td.add_text(opath_lc, path.to_lowercase());
            let name = path.rsplit('\\').next().unwrap();
            td.add_text(oname, name);
            td.add_text(otitle, "Old Title");
            td.add_text(ocontent, content);
            td.add_text(oext, ext_of(name));
            td.add_text(ocategory, "email");
            td.add_u64(ohash, hash);
            td.add_u64(osize, content.len() as u64);
            td.add_i64(omtime, 42);
            writer.add_document(td).unwrap();
        };
        {
            let mut writer: tantivy::IndexWriter = old_index
                .writer_with_num_threads(1, 32 * 1024 * 1024)
                .unwrap();
            add_old(&writer, &p1, "alphaone betatwo gamma", 111);
            add_old(&writer, &p2, "alphaone inserted betatwo", 222);
            writer.commit().unwrap();
        }
        drop(old_index);

        let mut meta = crate::storage::DocInfoMap::new();
        for (path, content_len, hash) in [(&p1, 22u64, 111u64), (&p2, 25u64, 222u64)] {
            meta.insert(
                path.clone(),
                crate::storage::DocInfo {
                    file_name: path.rsplit('\\').next().unwrap().to_string(),
                    title: "Old Title".to_string(),
                    category: "email".to_string(),
                    size: content_len,
                    mtime_ms: 42,
                    hash,
                },
            );
        }
        // Лишняя устаревшая запись в docs_meta должна быть удалена prune'ом.
        meta.insert(
            "C:\\docs\\stale.txt".to_string(),
            crate::storage::DocInfo {
                file_name: "stale.txt".to_string(),
                title: String::new(),
                category: "file".to_string(),
                size: 1,
                mtime_ms: 1,
                hash: 1,
            },
        );

        let rep = rebuild_v2_index(&old_root, &new_root, &mut meta).expect("пересборка v2");
        assert_eq!(rep.documents, 2);
        assert_eq!(rep.source_documents, 2);
        assert_eq!(rep.segments_before, 1);
        assert_eq!(rep.segments_after, 1);
        assert_eq!(meta.len(), 2, "устаревший путь удалён");
        assert!(!meta.contains_key("C:\\docs\\stale.txt"));

        let engine = TantivyEngine::open(&new_root).expect("кандидат открывается");
        let hits = engine.search(
            "\"alphaone betatwo\"",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1, "фраза найдена только в adjacent: {hits:?}");
        assert_eq!(hits[0].path, p1);
        assert_eq!(
            hits[0].category,
            Category::Email,
            "category взята из docs_meta"
        );
        let hits_gap = engine.search(
            "\"alphaone inserted betatwo\"",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits_gap.len(), 1);
        assert_eq!(hits_gap[0].path, p2);
        drop(engine);

        // Повторный запуск видит завершённый чекпоинт и не плодит дубли.
        let rep2 = rebuild_v2_index(&old_root, &new_root, &mut meta).expect("повтор v2");
        assert_eq!(rep2.resumed_from, 2, "чекпоинт завершённой сборки");
        assert_eq!(rep2.documents, 2);
        assert_eq!(
            TantivyEngine::open(&new_root).expect("кандидат").len(),
            2,
            "повторная сборка не должна дублировать документы"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn v3_rebuild_dedups_content_keeps_copies_and_sidecar() {
        let base = std::env::temp_dir().join(format!(
            "poiskovik_v3_rebuild_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let old_root = base.join("current");
        let new_root = base.join("next");
        let old_path = old_root.join("tantivy");
        std::fs::create_dir_all(&old_path).unwrap();

        let (schema, fields) = build_schema();
        let old_index = Index::create_in_dir(&old_path, schema).unwrap();
        register_tokenizer(&old_index);
        let p1 = "C:\\docs\\v3_a.txt".to_string();
        let p2 = "C:\\docs\\v3_b.txt".to_string();
        let dup_hash = 0x1234_5678u64;
        {
            let mut writer: tantivy::IndexWriter = old_index
                .writer_with_num_threads(1, 32 * 1024 * 1024)
                .unwrap();
            for (path, name) in [(&p1, "v3_a.txt"), (&p2, "v3_b.txt")] {
                let td = build_tantivy_document(
                    &fields,
                    path,
                    name,
                    "",
                    "v3dupmigratephrase общий текст".into(),
                    "file",
                    dup_hash,
                    64,
                    77,
                    None,
                );
                writer.add_document(td).unwrap();
            }
            writer.commit().unwrap();
        }
        drop(old_index);

        let mut meta = crate::storage::DocInfoMap::new();
        for (path, name) in [(&p1, "v3_a.txt"), (&p2, "v3_b.txt")] {
            meta.insert(
                path.clone(),
                crate::storage::DocInfo {
                    file_name: name.to_string(),
                    title: String::new(),
                    category: "file".into(),
                    size: 64,
                    mtime_ms: 77,
                    hash: dup_hash,
                },
            );
        }
        let rep = rebuild_v3_index(&old_root, &new_root, &mut meta).expect("пересборка v3");
        assert_eq!(rep.documents, 2);

        let dups = crate::storage::load_dups(&new_root);
        let paths = dups.get(&dup_hash).expect("группа дубликатов");
        assert_eq!(paths, &vec![p1.clone(), p2.clone()]);

        // В кандидате два документа, но полный content только у канона.
        let cand_index = Index::open_in_dir(index_path(&new_root)).unwrap();
        register_tokenizer(&cand_index);
        let cand_fields = Fields::from_schema(&cand_index.schema()).unwrap();
        let reader = cand_index.reader().unwrap();
        let searcher = reader.searcher();
        let mut docs_total = 0usize;
        let mut nonempty = 0usize;
        for seg in searcher.segment_readers() {
            let store = seg.get_store_reader(4).unwrap();
            for doc in store.iter::<TantivyDocument>(seg.alive_bitset()) {
                let doc = doc.unwrap();
                docs_total += 1;
                let content = doc
                    .get_first(cand_fields.content)
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !content.is_empty() {
                    nonempty += 1;
                }
            }
        }
        assert_eq!(docs_total, 2);
        assert_eq!(nonempty, 1, "контент дубликата хранится один раз");
        drop(reader);

        let engine = TantivyEngine::open(&new_root).expect("кандидат v3");
        let hits = engine.search(
            "v3dupmigratephrase",
            &SearchOptions {
                limit: 10,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 1, "две копии схлопнуты: {hits:?}");
        assert_eq!(hits[0].path, p1);
        assert_eq!(hits[0].copies, 2);
        assert!(hits[0].duplicate_paths.contains(&p2));
        assert!(hits[0].snippet.contains("v3dupmigratephrase"));
        // Поиск по имени metadata-only копии находит её и даёт сниппет из канона.
        let copy_hits = engine.search("v3_b", &SearchOptions::default());
        assert!(
            copy_hits.iter().any(|h| h.path == p2),
            "копия ищется по имени: {copy_hits:?}"
        );
        let copy = copy_hits.iter().find(|h| h.path == p2).unwrap();
        assert!(
            !copy.snippet.is_empty(),
            "сниппет копии берётся из канонического документа"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Старый живой индекс V5: в схеме нет полей `email_*`. Почтовые фильтры
    /// должны работать через пост-фильтрацию по заголовкам в тексте и не
    /// требовать пересоздания индекса.
    #[test]
    fn legacy_schema_without_email_fields_filters_mail_by_post_filter() {
        let dir = std::env::temp_dir().join(format!(
            "poiskovik_tantivy_legacy_mail_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = index_path(&dir);
        std::fs::create_dir_all(&path).unwrap();

        // Схема без email_* (как у индексов, созданных до 0.2.57).
        let short = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(TOKENIZER)
                    .set_index_option(IndexRecordOption::WithFreqs),
            )
            .set_stored();
        let raw_nostore = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer("raw")
                .set_index_option(IndexRecordOption::Basic)
                .set_fieldnorms(false),
        );
        let raw_store = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("raw")
                    .set_index_option(IndexRecordOption::Basic)
                    .set_fieldnorms(false),
            )
            .set_stored();
        let content_opts = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(TOKENIZER)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        let mut b = Schema::builder();
        let key = b.add_text_field("key", raw_nostore.clone());
        let path_field = b.add_text_field("path", short.clone());
        let path_lc = b.add_text_field("path_lc", raw_nostore.clone());
        let name = b.add_text_field("name", short.clone());
        let title = b.add_text_field("title", short);
        let content = b.add_text_field("content", content_opts);
        let ext = b.add_text_field("ext", raw_nostore);
        let category = b.add_text_field("category", raw_store);
        let hash = b.add_u64_field("hash", tantivy::schema::FAST | tantivy::schema::STORED);
        let size = b.add_u64_field("size", tantivy::schema::FAST | tantivy::schema::STORED);
        let mtime = b.add_i64_field("mtime", tantivy::schema::FAST | tantivy::schema::STORED);
        let schema = b.build();
        let index = Index::builder()
            .schema(schema)
            .settings(DocstoreConfig::v4_default().to_settings())
            .create_in_dir(&path)
            .unwrap();
        register_tokenizer(&index);
        let fields = Fields::from_schema(&index.schema()).unwrap();
        assert!(fields.email.is_none(), "схема старая, без email_*");
        let mail = Document {
            id: 0,
            path: "pst://C:\\mail.pst#1".into(),
            file_name: "Engine notes".into(),
            category: Category::Email,
            size: 10,
            mtime_ms: 1,
            title: Some("Engine notes".into()),
            content: "from: Ada Lovelace <ada@example.com>\nto: Grace <grace@example.com>\nsubject: Engine notes\nbody zebra legacy".into(),
            email: Some(Box::new(crate::core::EmailMeta {
                from: "Ada Lovelace <ada@example.com>".into(),
                to: "Grace <grace@example.com>".into(),
                cc: String::new(),
                bcc: String::new(),
                subject: "Engine notes".into(),
            })),
        };
        let not_mail = Document {
            id: 0,
            path: "C:\\notes.txt".into(),
            file_name: "notes.txt".into(),
            category: Category::Text,
            size: 10,
            mtime_ms: 1,
            title: None,
            content: "body says mention from: ada in prose".into(),
            email: None,
        };
        let mut writer: tantivy::IndexWriter =
            index.writer_with_num_threads(1, 32 * 1024 * 1024).unwrap();
        for doc in [&mail, &not_mail] {
            let h = document_hash(doc);
            let td = build_tantivy_document(
                &fields,
                &doc.path,
                &doc.file_name,
                doc.title.as_deref().unwrap_or(""),
                doc.content.clone(),
                doc.category.as_xml_str(),
                h,
                doc.size,
                doc.mtime_ms,
                doc.email.as_deref(),
            );
            writer.add_document(td).unwrap();
        }
        writer.commit().unwrap();
        drop(writer);
        // Пусть writer отпустит lock, затем откроем через движок.
        let _ = (
            key, path_field, path_lc, name, title, content, ext, category, hash, size, mtime,
        );

        let engine = TantivyEngine::open(&dir).expect("старый индекс открылся");
        for advanced in [false, true] {
            let hits = engine.search(
                "from:ada",
                &SearchOptions {
                    limit: 10,
                    advanced,
                    ..Default::default()
                },
            );
            assert_eq!(
                hits.len(),
                1,
                "from:ada в старом индексе (advanced={advanced}): {hits:?}"
            );
            assert_eq!(hits[0].path, mail.path);
            assert!(
                engine
                    .search(
                        "from:nobody",
                        &SearchOptions {
                            limit: 10,
                            advanced,
                            ..Default::default()
                        }
                    )
                    .is_empty()
            );
            let hits = engine.search(
                "subject:Engine",
                &SearchOptions {
                    limit: 10,
                    advanced,
                    ..Default::default()
                },
            );
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].path, mail.path);
            let hits = engine.search(
                "to:grace",
                &SearchOptions {
                    limit: 10,
                    advanced,
                    ..Default::default()
                },
            );
            assert_eq!(hits.len(), 1);
        }
        assert_eq!(
            engine
                .search(
                    "zebra legacy",
                    &SearchOptions {
                        limit: 10,
                        ..Default::default()
                    }
                )
                .len(),
            1,
            "основной поиск по тексту продолжает работать"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
