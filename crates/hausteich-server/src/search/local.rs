//! Temporary local search backend.
//!
//! This adapter owns the search tables, chunking, deterministic offline
//! embeddings and ranking. It is the only module that knows their schema and
//! is intended to be replaced by the RAGite adapter when the RAGite crates
//! land. It never opens a database or commits: every call uses the host-owned
//! connection or transaction.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use super::{
    CoreDocId, DocumentHit, IndexDocument, ModelDescriptor, Passage, PreparedChunk,
    PreparedDocument, SearchCore, SearchError, SearchRequest, SearchResults,
};

/// Single source of truth for the built-in model descriptor until
/// `ragite-models` provides it.
pub(crate) const MODEL_ID: &str =
    "potion-multilingual-128M@73908c3438cf03b6a01bcb9611d62b23d0726f08";
pub(crate) const MODEL_DIMENSION: usize = 256;
pub(crate) const MODEL_CUTOFF: f32 = 1.0;

const MAX_PASSAGES: usize = 3;
const TARGET_CHUNK_CHARS: usize = 600;

const SEARCH_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS search_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    model_id TEXT NOT NULL,
    dimension INTEGER NOT NULL,
    cosine_cutoff REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS search_documents (
    doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
    source TEXT NOT NULL,
    format TEXT NOT NULL,
    title TEXT,
    text TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS search_chunks (
    chunk_id INTEGER PRIMARY KEY AUTOINCREMENT,
    doc_id INTEGER NOT NULL REFERENCES search_documents(doc_id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    text TEXT NOT NULL,
    start_offset INTEGER NOT NULL,
    end_offset INTEGER NOT NULL,
    heading_path_json TEXT NOT NULL,
    meta_json TEXT NOT NULL,
    indexed_text TEXT NOT NULL,
    embedding BLOB NOT NULL
);

CREATE INDEX IF NOT EXISTS search_chunks_doc_id ON search_chunks(doc_id);
"#;

pub(crate) struct LocalSearchCore {
    descriptor: ModelDescriptor,
}

impl LocalSearchCore {
    pub(crate) fn new() -> Self {
        Self {
            descriptor: ModelDescriptor {
                id: MODEL_ID.to_string(),
                dimension: MODEL_DIMENSION,
                cosine_cutoff: MODEL_CUTOFF,
            },
        }
    }
}

impl SearchCore for LocalSearchCore {
    fn model_descriptor(&self) -> ModelDescriptor {
        self.descriptor.clone()
    }

    fn initialize(&self, conn: &Connection) -> Result<(), SearchError> {
        conn.execute_batch(SEARCH_SCHEMA)?;
        let existing: Option<(String, i64, f64)> = conn
            .query_row(
                "SELECT model_id, dimension, cosine_cutoff FROM search_meta WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .ok();
        match existing {
            None => {
                conn.execute(
                    "INSERT INTO search_meta (id, model_id, dimension, cosine_cutoff)
                     VALUES (1, ?1, ?2, ?3)",
                    params![
                        self.descriptor.id,
                        self.descriptor.dimension as i64,
                        self.descriptor.cosine_cutoff as f64
                    ],
                )?;
            }
            Some((id, dimension, cutoff))
                if id == self.descriptor.id
                    && dimension == self.descriptor.dimension as i64
                    && (cutoff - self.descriptor.cosine_cutoff as f64).abs() < f64::EPSILON => {}
            Some(_) => {
                return Err(SearchError::InvalidDocument(
                    "search table model descriptor does not match this build".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn prepare(&self, document: &IndexDocument) -> Result<PreparedDocument, SearchError> {
        let title_context = document
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty());
        let raw_chunks = match document.format.as_str() {
            "text/plain" => chunk_plain(&document.text),
            "text/markdown" => chunk_markdown(&document.text),
            "text/html" => chunk_html(&document.text),
            "application/vnd.docling.document+json" => chunk_docling(&document.text)?,
            other => return Err(SearchError::UnsupportedFormat(other.to_string())),
        };
        let mut chunks = Vec::with_capacity(raw_chunks.len());
        for raw in raw_chunks {
            let mut tokens = Vec::new();
            if let Some(title) = title_context {
                tokens.extend(tokenize(title));
            }
            tokens.extend(tokenize(&raw.text));
            let embedding = embed_tokens(&tokens, self.descriptor.dimension);
            chunks.push(PreparedChunk {
                text: raw.text,
                start: raw.start,
                end: raw.end,
                heading_path: raw.heading_path,
                meta_json: raw.meta_json,
                embedding,
            });
        }
        Ok(PreparedDocument {
            source: document.source.clone(),
            format: document.format.clone(),
            title: document.title.clone(),
            text: document.text.clone(),
            replace_doc_id: document.replace_doc_id,
            chunks,
        })
    }

    fn store(
        &self,
        conn: &Connection,
        document: &PreparedDocument,
    ) -> Result<CoreDocId, SearchError> {
        let title_context = document
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty());
        let doc_id = match document.replace_doc_id {
            Some(doc_id) => {
                let updated = conn.execute(
                    "UPDATE search_documents
                     SET source = ?2, format = ?3, title = ?4, text = ?5, updated_at = ?6
                     WHERE doc_id = ?1",
                    params![
                        doc_id.0,
                        document.source,
                        document.format,
                        document.title,
                        document.text,
                        unix_now()
                    ],
                )?;
                if updated == 0 {
                    return Err(SearchError::DocumentNotFound);
                }
                conn.execute(
                    "DELETE FROM search_chunks WHERE doc_id = ?1",
                    params![doc_id.0],
                )?;
                doc_id
            }
            None => {
                conn.execute(
                    "INSERT INTO search_documents (source, format, title, text, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        document.source,
                        document.format,
                        document.title,
                        document.text,
                        unix_now()
                    ],
                )?;
                CoreDocId(conn.last_insert_rowid())
            }
        };

        for (index, chunk) in document.chunks.iter().enumerate() {
            let mut heading_path = Vec::new();
            if let Some(title) = title_context {
                heading_path.push(title.to_string());
            }
            heading_path.extend(chunk.heading_path.iter().cloned());
            let heading_path_json = serde_json::to_string(&heading_path)
                .map_err(|err| SearchError::InvalidDocument(err.to_string()))?;
            let mut indexed_text = String::new();
            for entry in &heading_path {
                indexed_text.push_str(entry);
                indexed_text.push('\n');
            }
            indexed_text.push_str(&chunk.text);
            conn.execute(
                "INSERT INTO search_chunks (
                    doc_id, chunk_index, text, start_offset, end_offset,
                    heading_path_json, meta_json, indexed_text, embedding
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    doc_id.0,
                    index as i64,
                    chunk.text,
                    chunk.start as i64,
                    chunk.end as i64,
                    heading_path_json,
                    chunk.meta_json,
                    indexed_text,
                    encode_embedding(&chunk.embedding)
                ],
            )?;
        }
        Ok(doc_id)
    }

    fn delete(&self, conn: &Connection, doc_id: CoreDocId) -> Result<(), SearchError> {
        // One statement, with `search_chunks.doc_id ON DELETE CASCADE`, so a
        // failure cannot leave chunks gone while the document remains.
        conn.execute(
            "DELETE FROM search_documents WHERE doc_id = ?1",
            params![doc_id.0],
        )?;
        Ok(())
    }

    fn chunk_counts(&self, conn: &Connection) -> Result<HashMap<String, u64>, SearchError> {
        let mut stmt = conn.prepare(
            "SELECT d.source, COUNT(c.chunk_id)
             FROM search_documents d
             LEFT JOIN search_chunks c ON c.doc_id = d.doc_id
             GROUP BY d.source",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(rows)
    }

    fn delete_source(&self, conn: &Connection, source: &str) -> Result<(), SearchError> {
        conn.execute(
            "DELETE FROM search_chunks
             WHERE doc_id IN (SELECT doc_id FROM search_documents WHERE source = ?1)",
            params![source],
        )?;
        conn.execute(
            "DELETE FROM search_documents WHERE source = ?1",
            params![source],
        )?;
        Ok(())
    }

    fn search(
        &self,
        conn: &Connection,
        request: &SearchRequest,
    ) -> Result<SearchResults, SearchError> {
        let candidates = candidate_doc_ids(conn, &request.filters)?;

        if candidates.is_empty() || request.limit == 0 {
            return Ok(SearchResults { hits: Vec::new() });
        }

        let query_tokens = unique_tokens(&request.query);
        if query_tokens.is_empty() {
            return Ok(SearchResults { hits: Vec::new() });
        }
        let query_embedding = embed_tokens(&query_tokens, self.descriptor.dimension);

        let mut stmt = conn.prepare(
            "SELECT chunk_id, doc_id, text, start_offset, end_offset,
                    heading_path_json, meta_json, indexed_text, embedding
             FROM search_chunks ORDER BY doc_id, chunk_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Vec<u8>>(8)?,
            ))
        })?;

        let mut grouped: BTreeMap<CoreDocId, Vec<Passage>> = BTreeMap::new();
        for row in rows {
            let (
                chunk_id,
                raw_doc_id,
                text,
                start,
                end,
                heading_path_json,
                meta_json,
                indexed_text,
                embedding_bytes,
            ) = row?;
            let doc_id = CoreDocId(raw_doc_id);
            if !candidates.contains(&doc_id) {
                continue;
            }
            let tokens = tokenize(&indexed_text);
            if tokens.is_empty() {
                continue;
            }
            let mut frequencies: HashMap<&str, usize> = HashMap::new();
            for token in &tokens {
                *frequencies.entry(token.as_str()).or_insert(0) += 1;
            }
            let matched = query_tokens
                .iter()
                .filter(|token| frequencies.contains_key(token.as_str()))
                .count();
            if matched == 0 {
                continue;
            }
            let coverage = matched as f64 / query_tokens.len() as f64;
            let term_frequency: f64 = query_tokens
                .iter()
                .map(|token| frequencies.get(token.as_str()).copied().unwrap_or(0).min(5) as f64)
                .sum();
            let embedding = decode_embedding(&embedding_bytes);
            let similarity = f64::from(cosine_similarity(&embedding, &query_embedding).max(0.0));
            let score = coverage * 10.0 + term_frequency * 0.05 + similarity * 0.25;
            let heading_path: Vec<String> =
                serde_json::from_str(&heading_path_json).unwrap_or_default();
            grouped.entry(doc_id).or_default().push(Passage {
                chunk_id,
                text,
                score,
                start: start as usize,
                end: end as usize,
                heading_path,
                meta_json,
            });
        }

        let mut hits = Vec::with_capacity(grouped.len());
        for (doc_id, mut passages) in grouped {
            passages.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.chunk_id.cmp(&b.chunk_id))
            });
            passages.truncate(MAX_PASSAGES);
            let score = passages.first().map(|passage| passage.score).unwrap_or(0.0);
            hits.push(DocumentHit {
                doc_id,
                score,
                passages,
            });
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        hits.truncate(request.limit);
        Ok(SearchResults { hits })
    }
}

fn candidate_doc_ids(
    conn: &Connection,
    filters: &super::SearchFilters,
) -> Result<HashSet<CoreDocId>, SearchError> {
    let mut clauses = vec!["i.doc_id IS NOT NULL".to_string()];
    let mut values: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(sources) = &filters.sources {
        if sources.is_empty() {
            clauses.push("0".to_string());
        } else {
            let placeholders = vec!["?"; sources.len()].join(", ");
            clauses.push(format!(
                "(i.source_id IN ({placeholders}) OR s.name IN ({placeholders}))"
            ));
            for source in sources {
                values.push(rusqlite::types::Value::Text(source.clone()));
            }
            for source in sources {
                values.push(rusqlite::types::Value::Text(source.clone()));
            }
        }
    }
    if let Some(kinds) = &filters.kinds {
        if kinds.is_empty() {
            clauses.push("0".to_string());
        } else {
            clauses.push(format!("s.kind IN ({})", vec!["?"; kinds.len()].join(", ")));
            for kind in kinds {
                values.push(rusqlite::types::Value::Text(kind.clone()));
            }
        }
    }
    if let Some(authors) = &filters.author {
        if authors.is_empty() {
            clauses.push("0".to_string());
        } else {
            clauses.push(format!(
                "i.author IN ({})",
                vec!["?"; authors.len()].join(", ")
            ));
            for author in authors {
                values.push(rusqlite::types::Value::Text(author.clone()));
            }
        }
    }
    if let Some(containers) = &filters.container {
        if containers.is_empty() {
            clauses.push("0".to_string());
        } else {
            clauses.push(format!(
                "i.container IN ({})",
                vec!["?"; containers.len()].join(", ")
            ));
            for container in containers {
                values.push(rusqlite::types::Value::Text(container.clone()));
            }
        }
    }
    if let Some(after) = &filters.after {
        let key = crate::date::normalize_iso8601_utc(after).ok_or_else(|| {
            SearchError::InvalidFilter(format!("invalid ISO-8601 UTC after date {after:?}"))
        })?;
        clauses.push("i.date_key IS NOT NULL AND i.date_key >= ?".to_string());
        values.push(rusqlite::types::Value::Text(key));
    }
    if let Some(before) = &filters.before {
        let key = crate::date::normalize_iso8601_utc(before).ok_or_else(|| {
            SearchError::InvalidFilter(format!("invalid ISO-8601 UTC before date {before:?}"))
        })?;
        clauses.push("i.date_key IS NOT NULL AND i.date_key < ?".to_string());
        values.push(rusqlite::types::Value::Text(key));
    }

    let sql = format!(
        "SELECT i.doc_id FROM items i JOIN sources s ON s.id = i.source_id
         WHERE {} ORDER BY i.doc_id",
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
        Ok(CoreDocId(row.get(0)?))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?.into_iter().collect())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn char_offset(text: &str, byte_index: usize) -> usize {
    text[..byte_index].chars().count()
}

fn split_plain_ranges(text: &str) -> Vec<(usize, usize)> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let mut block_start = 0usize;
    let mut line_offset = 0usize;
    for line in text.split_inclusive('\n') {
        let line_end = line_offset + line.len();
        if line.trim().is_empty() {
            push_trimmed_range(text, block_start, line_offset, &mut blocks);
            block_start = line_end;
        }
        line_offset = line_end;
    }
    push_trimmed_range(text, block_start, text.len(), &mut blocks);

    let mut ranges = Vec::new();
    for (start, end) in blocks {
        if text[start..end].chars().count() <= TARGET_CHUNK_CHARS {
            ranges.push((start, end));
        } else {
            split_long_range(text, start, end, &mut ranges);
        }
    }
    ranges
}

fn push_trimmed_range(text: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    if start >= end {
        return;
    }
    let slice = &text[start..end];
    let trimmed_start = start + (slice.len() - slice.trim_start().len());
    let trimmed_end = start + slice.trim_end().len();
    if trimmed_start < trimmed_end {
        out.push((trimmed_start, trimmed_end));
    }
}

fn split_long_range(text: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    let mut words = Vec::new();
    let mut word_start: Option<usize> = None;
    for (offset, ch) in text[start..end].char_indices() {
        let absolute = start + offset;
        if ch.is_whitespace() {
            if let Some(begin) = word_start.take() {
                words.push((begin, absolute));
            }
        } else if word_start.is_none() {
            word_start = Some(absolute);
        }
    }
    if let Some(begin) = word_start {
        words.push((begin, end));
    }
    let mut chunk_start = None;
    let mut chunk_end = 0usize;
    let mut chunk_chars = 0usize;
    for (word_start, word_end) in words {
        let word_chars = text[word_start..word_end].chars().count();
        if chunk_start.is_some() && chunk_chars + 1 + word_chars > TARGET_CHUNK_CHARS {
            if let Some(begin) = chunk_start {
                push_trimmed_range(text, begin, chunk_end, out);
            }
            chunk_start = Some(word_start);
            chunk_chars = word_chars;
            chunk_end = word_end;
        } else {
            if chunk_start.is_none() {
                chunk_start = Some(word_start);
                chunk_chars = word_chars;
            } else {
                chunk_chars += 1 + word_chars;
            }
            chunk_end = word_end;
        }
    }
    if let Some(begin) = chunk_start {
        push_trimmed_range(text, begin, chunk_end, out);
    }
}

struct RawChunk {
    text: String,
    start: usize,
    end: usize,
    heading_path: Vec<String>,
    meta_json: String,
}

struct TextBlock {
    heading_path: Vec<String>,
    text: String,
    meta_json: String,
}

fn chunk_plain(text: &str) -> Vec<RawChunk> {
    let mut out = Vec::new();
    emit_text_region(text, 0, text.len(), &[], &mut out);
    out
}

fn emit_text_region(
    source: &str,
    start: usize,
    end: usize,
    heading_path: &[String],
    out: &mut Vec<RawChunk>,
) {
    if start >= end {
        return;
    }
    for (relative_start, relative_end) in split_plain_ranges(&source[start..end]) {
        let absolute_start = start + relative_start;
        let absolute_end = start + relative_end;
        out.push(RawChunk {
            text: source[absolute_start..absolute_end].to_string(),
            start: char_offset(source, absolute_start),
            end: char_offset(source, absolute_end),
            heading_path: heading_path.to_vec(),
            meta_json: "{}".to_string(),
        });
    }
}

fn parse_markdown_heading(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    Some((hashes, text.to_string()))
}

fn heading_path(stack: &[(usize, String)]) -> Vec<String> {
    stack.iter().map(|(_, text)| text.clone()).collect()
}

fn update_heading_stack(stack: &mut Vec<(usize, String)>, level: usize, text: String) {
    if text.is_empty() {
        return;
    }
    while stack
        .last()
        .is_some_and(|(last_level, _)| *last_level >= level)
    {
        stack.pop();
    }
    stack.push((level, text));
}

fn chunk_markdown(text: &str) -> Vec<RawChunk> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut content_start = 0usize;
    let mut line_offset = 0usize;
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        let line_no_newline = line.trim_end_matches(['\r', '\n']);
        let trimmed = line_no_newline.trim();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            in_fence = !in_fence;
            line_offset += line.len();
            continue;
        }
        if !in_fence {
            if let Some((level, heading)) = parse_markdown_heading(line_no_newline) {
                emit_text_region(
                    text,
                    content_start,
                    line_offset,
                    &heading_path(&stack),
                    &mut out,
                );
                update_heading_stack(&mut stack, level, heading);
                content_start = line_offset + line.len();
            }
        }
        line_offset += line.len();
    }
    emit_text_region(
        text,
        content_start,
        text.len(),
        &heading_path(&stack),
        &mut out,
    );
    out
}

fn heading_level_of(tag_name: &str) -> Option<usize> {
    match tag_name {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

fn is_html_block_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "p" | "div"
            | "li"
            | "ul"
            | "ol"
            | "tr"
            | "table"
            | "section"
            | "article"
            | "blockquote"
            | "pre"
            | "header"
            | "footer"
            | "main"
            | "aside"
            | "figure"
            | "figcaption"
            | "br"
            | "hr"
    )
}

fn decode_html_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_string()),
        "lt" => Some("<".to_string()),
        "gt" => Some(">".to_string()),
        "quot" => Some("\"".to_string()),
        "apos" => Some("'".to_string()),
        "nbsp" => Some(" ".to_string()),
        _ => {
            let numeric = entity.strip_prefix('#')?;
            let value = if let Some(hex) = numeric
                .strip_prefix('x')
                .or_else(|| numeric.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                numeric.parse::<u32>().ok()?
            };
            char::from_u32(value).map(|ch| ch.to_string())
        }
    }
}

fn chunk_html(input: &str) -> Vec<RawChunk> {
    let mut blocks: Vec<TextBlock> = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut buffer = String::new();
    let mut heading_level: Option<usize> = None;
    let mut heading_buffer = String::new();
    let mut index = 0usize;

    let push_char = |ch: char,
                     heading_level: Option<usize>,
                     buffer: &mut String,
                     heading_buffer: &mut String| {
        if heading_level.is_some() {
            heading_buffer.push(ch);
        } else {
            buffer.push(ch);
        }
    };

    while index < input.len() {
        if input[index..].starts_with("<!--") {
            if let Some(relative_end) = input[index + 4..].find("-->") {
                index += 4 + relative_end + 3;
            } else {
                break;
            }
            continue;
        }
        let ch = input[index..].chars().next().expect("valid char boundary");
        if ch == '<' {
            let Some(relative_end) = input[index..].find('>') else {
                push_char(ch, heading_level, &mut buffer, &mut heading_buffer);
                index += ch.len_utf8();
                continue;
            };
            let tag = &input[index + 1..index + relative_end];
            index += relative_end + 1;
            let trimmed = tag.trim();
            let closing = trimmed.starts_with('/');
            let body = trimmed.trim_start_matches('/').trim_end_matches('/').trim();
            let name = body
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if !closing && (name == "script" || name == "style") {
                let closing_pattern = format!("</{name}>");
                let lower = input[index..].to_ascii_lowercase();
                if let Some(relative) = lower.find(&closing_pattern) {
                    index += relative + closing_pattern.len();
                } else {
                    break;
                }
                continue;
            }
            if let Some(level) = heading_level_of(&name) {
                if closing {
                    if heading_level == Some(level) {
                        let heading = heading_buffer
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        update_heading_stack(&mut heading_stack, level, heading);
                        heading_buffer.clear();
                        heading_level = None;
                    }
                } else {
                    let current_path = heading_path(&heading_stack);
                    flush_html_block(&mut buffer, &current_path, &mut blocks);
                    heading_level = Some(level);
                    heading_buffer.clear();
                }
                continue;
            }
            if is_html_block_tag(&name) {
                let current_path = heading_path(&heading_stack);
                flush_html_block(&mut buffer, &current_path, &mut blocks);
                if name == "br" {
                    buffer.push(' ');
                }
            }
            continue;
        }
        if ch == '&' {
            if let Some(relative_semicolon) = input[index..].find(';') {
                if relative_semicolon <= 12 {
                    let entity = &input[index + 1..index + relative_semicolon];
                    if let Some(decoded) = decode_html_entity(entity) {
                        for decoded_char in decoded.chars() {
                            push_char(
                                decoded_char,
                                heading_level,
                                &mut buffer,
                                &mut heading_buffer,
                            );
                        }
                        index += relative_semicolon + 1;
                        continue;
                    }
                }
            }
        }
        push_char(ch, heading_level, &mut buffer, &mut heading_buffer);
        index += ch.len_utf8();
    }
    if let Some(level) = heading_level {
        let heading = heading_buffer
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        update_heading_stack(&mut heading_stack, level, heading);
    }
    let current_path = heading_path(&heading_stack);
    flush_html_block(&mut buffer, &current_path, &mut blocks);
    blocks_to_raw(blocks)
}

fn flush_html_block(buffer: &mut String, heading_path: &[String], blocks: &mut Vec<TextBlock>) {
    let text = buffer.split_whitespace().collect::<Vec<_>>().join(" ");
    buffer.clear();
    if !text.is_empty() {
        blocks.push(TextBlock {
            heading_path: heading_path.to_vec(),
            text,
            meta_json: "{}".to_string(),
        });
    }
}

fn blocks_to_raw(blocks: Vec<TextBlock>) -> Vec<RawChunk> {
    let mut synthetic = String::new();
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        if block.text.trim().is_empty() {
            continue;
        }
        if !synthetic.is_empty() {
            synthetic.push('\n');
        }
        let start = synthetic.chars().count();
        synthetic.push_str(&block.text);
        let end = synthetic.chars().count();
        out.push(RawChunk {
            text: block.text,
            start,
            end,
            heading_path: block.heading_path,
            meta_json: block.meta_json,
        });
    }
    out
}

fn chunk_docling(input: &str) -> Result<Vec<RawChunk>, SearchError> {
    let value: serde_json::Value = serde_json::from_str(input)
        .map_err(|err| SearchError::InvalidDocument(format!("invalid Docling JSON: {err}")))?;
    let object = value.as_object().ok_or_else(|| {
        SearchError::InvalidDocument("Docling document must be a JSON object".to_string())
    })?;
    let texts = object
        .get("texts")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            SearchError::InvalidDocument("Docling document has no texts array".to_string())
        })?;
    let schema_version = object
        .get("version")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut blocks: Vec<TextBlock> = Vec::new();
    for item in texts {
        let Some(item_object) = item.as_object() else {
            continue;
        };
        let label = item_object
            .get("label")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("paragraph");
        let Some(text) = item_object
            .get("text")
            .and_then(serde_json::Value::as_str)
            .or_else(|| item_object.get("orig").and_then(serde_json::Value::as_str))
        else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let level = item_object
            .get("level")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1) as usize;
        if label == "section_header" || label == "title" {
            let heading_level = if label == "title" { 0 } else { level.max(1) };
            update_heading_stack(&mut stack, heading_level, text.trim().to_string());
            continue;
        }
        let meta = serde_json::json!({
            "schema_version": schema_version,
            "label": label,
            "self_ref": item_object.get("self_ref").cloned().unwrap_or(serde_json::Value::Null),
        })
        .to_string();
        let path = heading_path(&stack);
        for (start, end) in split_plain_ranges(text) {
            blocks.push(TextBlock {
                heading_path: path.clone(),
                text: text[start..end].to_string(),
                meta_json: meta.clone(),
            });
        }
    }
    Ok(blocks_to_raw(blocks))
}

fn tokenize(text: &str) -> Vec<String> {
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        for lower in ch.to_lowercase() {
            match lower {
                'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => folded.push('a'),
                'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => folded.push('e'),
                'í' | 'ì' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => folded.push('i'),
                'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => folded.push('o'),
                'ú' | 'ù' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => {
                    folded.push('u')
                }
                'ý' | 'ÿ' => folded.push('y'),
                'ñ' | 'ń' | 'ņ' | 'ň' => folded.push('n'),
                'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => folded.push('c'),
                'ß' | 'ẞ' => folded.push_str("ss"),
                'ğ' => folded.push('g'),
                'ł' => folded.push('l'),
                'ś' | 'š' => folded.push('s'),
                'ż' | 'ź' | 'ž' => folded.push('z'),
                'ř' => folded.push('r'),
                'đ' => folded.push('d'),
                other => folded.push(other),
            }
        }
    }
    folded
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

fn unique_tokens(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for token in tokenize(text) {
        if seen.insert(token.clone()) {
            tokens.push(token);
        }
    }
    tokens
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn embed_tokens(tokens: &[String], dimension: usize) -> Vec<f32> {
    let mut embedding = vec![0.0f32; dimension];
    if dimension == 0 {
        return embedding;
    }
    for token in tokens {
        let hash = fnv1a(token.as_bytes());
        let index = (hash as usize) % dimension;
        let sign = if hash & (1u64 << 63) == 0 { 1.0 } else { -1.0 };
        embedding[index] += sign;
    }
    let norm = embedding
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    if norm > 0.0 {
        for value in &mut embedding {
            *value /= norm;
        }
    }
    embedding
}

fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(embedding.len() * 4);
    for value in embedding {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn decode_embedding(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{SearchFilters, SearchRequest};

    fn search_request(query: &str) -> SearchRequest {
        SearchRequest {
            query: query.to_string(),
            filters: SearchFilters::default(),
            limit: 10,
        }
    }

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory database");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE sources (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                kind TEXT NOT NULL
             );
             CREATE TABLE items (
                source_id TEXT NOT NULL,
                external_id TEXT NOT NULL,
                version TEXT NOT NULL,
                format TEXT NOT NULL,
                text TEXT NOT NULL,
                title TEXT,
                author TEXT,
                date TEXT,
                date_key TEXT,
                container TEXT,
                tags_json TEXT NOT NULL,
                privacy TEXT NOT NULL,
                role TEXT,
                parent TEXT,
                locator TEXT,
                fields_json TEXT NOT NULL,
                doc_id INTEGER UNIQUE,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (source_id, external_id)
             );
             INSERT INTO sources (id, name, kind) VALUES ('src', 'Test source', 'mail');",
        )
        .expect("host schema");
        conn
    }

    fn insert_host_item(conn: &Connection, doc_id: CoreDocId) {
        conn.execute(
            "INSERT INTO items (
                source_id, external_id, version, format, text, title, author, date,
                date_key, container, tags_json, privacy, role, parent, locator,
                fields_json, doc_id, updated_at
             ) VALUES (
                'src', ?1, 'v1', 'text/plain', '', '', NULL, NULL, NULL, NULL, '[]',
                'default', NULL, NULL, NULL, '{}', ?2, 0
             )",
            params![format!("item-{}", doc_id.0), doc_id.0],
        )
        .expect("insert host item");
    }

    // TC-60: the item title is the outermost heading-path entry of every
    // chunk, indexed with the chunk, but not part of stored chunk text or
    // offsets; a missing or empty title adds no entry.
    #[test]
    fn tc_60_title_context_heading_path_and_offsets() {
        let core = LocalSearchCore::new();
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");

        let text = "Body only here.";
        let with_title = IndexDocument {
            source: "src".to_string(),
            format: "text/plain".to_string(),
            title: Some("Project Phoenix".to_string()),
            text: text.to_string(),
            replace_doc_id: None,
        };
        let prepared = core.prepare(&with_title).expect("prepare document");
        assert_eq!(prepared.chunks.len(), 1);
        assert!(prepared.chunks[0].heading_path.is_empty());
        assert_eq!(prepared.chunks[0].text, text);
        assert_eq!(prepared.chunks[0].start, 0);
        assert_eq!(prepared.chunks[0].end, text.chars().count());
        let doc_id = core.store(&conn, &prepared).expect("store document");
        insert_host_item(&conn, doc_id);

        let stored_text: String = conn
            .query_row(
                "SELECT text FROM search_chunks WHERE doc_id = ?1",
                params![doc_id.0],
                |row| row.get(0),
            )
            .expect("stored chunk text");
        assert_eq!(stored_text, text);
        let heading_json: String = conn
            .query_row(
                "SELECT heading_path_json FROM search_chunks WHERE doc_id = ?1",
                params![doc_id.0],
                |row| row.get(0),
            )
            .expect("stored heading path");
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&heading_json).unwrap(),
            vec!["Project Phoenix".to_string()]
        );

        let result = core
            .search(&conn, &search_request("phoenix"))
            .expect("search by title word");
        assert_eq!(result.hits.len(), 1);
        let passage = &result.hits[0].passages[0];
        assert_eq!(passage.text, text);
        assert_eq!(passage.start, 0);
        assert_eq!(passage.end, text.chars().count());
        assert_eq!(passage.heading_path, vec!["Project Phoenix".to_string()]);

        // Missing and empty titles add no heading-path entry.
        for title in [None, Some(String::new()), Some("   ".to_string())] {
            let plain = IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title,
                text: "Other body".to_string(),
                replace_doc_id: None,
            };
            let prepared = core.prepare(&plain).expect("prepare document");
            let other_id = core.store(&conn, &prepared).expect("store document");
            insert_host_item(&conn, other_id);
            let heading_json: String = conn
                .query_row(
                    "SELECT heading_path_json FROM search_chunks WHERE doc_id = ?1 ORDER BY chunk_id LIMIT 1",
                    params![other_id.0],
                    |row| row.get(0),
                )
                .expect("stored heading path");
            assert_eq!(json_empty_heading_path(), heading_json);
        }
    }

    fn json_empty_heading_path() -> String {
        "[]".to_string()
    }

    // TC-12, TC-17, TC-63, TC-92: replacing a document through the core
    // boundary keeps its doc id, replaces all chunks atomically, and rollback
    // leaves the previous chunks searchable.
    #[test]
    fn tc_12_tc_17_tc_63_tc_92_search_core_replaces_chunks_with_stable_doc_id() {
        let core = LocalSearchCore::new();
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");

        let old_doc = core
            .prepare(&IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title: Some("Old title".to_string()),
                text: "oldcoreword in the first version".to_string(),
                replace_doc_id: None,
            })
            .expect("prepare old");
        let doc_id = core.store(&conn, &old_doc).expect("store old");
        insert_host_item(&conn, doc_id);
        assert_eq!(
            core.search(&conn, &search_request("oldcoreword"))
                .expect("search old")
                .hits
                .len(),
            1
        );

        let new_doc = core
            .prepare(&IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title: Some("New title".to_string()),
                text: "newcoreword in the second version".to_string(),
                replace_doc_id: Some(doc_id),
            })
            .expect("prepare new");
        {
            let tx = conn.unchecked_transaction().expect("begin tx");
            let replaced = core.store(&tx, &new_doc).expect("replace in tx");
            assert_eq!(replaced, doc_id);
            // Dropping the transaction rolls the replacement back.
        }
        assert_eq!(
            core.search(&conn, &search_request("oldcoreword"))
                .expect("search old after rollback")
                .hits
                .len(),
            1
        );
        assert!(core
            .search(&conn, &search_request("newcoreword"))
            .expect("search new after rollback")
            .hits
            .is_empty());

        {
            let tx = conn.unchecked_transaction().expect("begin tx");
            let replaced = core.store(&tx, &new_doc).expect("replace in tx");
            assert_eq!(replaced, doc_id);
            tx.commit().expect("commit replacement");
        }
        assert!(core
            .search(&conn, &search_request("oldcoreword"))
            .expect("search old after replace")
            .hits
            .is_empty());
        let hits = core
            .search(&conn, &search_request("newcoreword"))
            .expect("search new after replace")
            .hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, doc_id);
        let (documents, chunks, stale): (i64, i64, i64) = conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM search_documents),
                    (SELECT COUNT(*) FROM search_chunks WHERE doc_id = ?1),
                    (SELECT COUNT(*) FROM search_chunks
                     WHERE doc_id = ?1 AND text LIKE '%oldcoreword%')",
                params![doc_id.0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("chunk counts");
        assert_eq!(documents, 1);
        assert_eq!(chunks, 1);
        assert_eq!(stale, 0);
    }

    // TC-61: the descriptor is the built-in potion-multilingual-128M metadata.
    #[test]
    fn tc_61_model_descriptor_metadata() {
        let descriptor = LocalSearchCore::new().model_descriptor();
        assert!(descriptor.id.starts_with("potion-multilingual-128M@"));
        assert_eq!(descriptor.dimension, 256);
        assert!((descriptor.cosine_cutoff - 1.0).abs() < f32::EPSILON);
    }

    // TC-63: the search core uses the host connection and transaction and never
    // opens or commits; rollback leaves the previous state.
    #[test]
    fn tc_63_search_core_uses_host_transaction_and_never_commits() {
        let core = LocalSearchCore::new();
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");
        let document = IndexDocument {
            source: "src".to_string(),
            format: "text/plain".to_string(),
            title: None,
            text: "transactional body".to_string(),
            replace_doc_id: None,
        };
        let prepared = core.prepare(&document).expect("prepare");

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            let doc_id = core.store(&tx, &prepared).expect("store in rollback tx");
            insert_host_item(&tx, doc_id);
            // Dropping the transaction rolls it back.
        }
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM search_documents", [], |row| {
                row.get(0)
            })
            .expect("count documents");
        assert_eq!(count, 0, "store must not commit the host transaction");
        assert!(core
            .search(&conn, &search_request("transactional"))
            .expect("search")
            .hits
            .is_empty());

        let doc_id = {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            let doc_id = core.store(&tx, &prepared).expect("store in tx");
            insert_host_item(&tx, doc_id);
            tx.commit().expect("commit host tx");
            doc_id
        };
        assert_eq!(
            core.search(&conn, &search_request("transactional"))
                .expect("search")
                .hits
                .len(),
            1
        );

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            core.delete(&tx, doc_id).expect("delete in rollback tx");
        }
        assert_eq!(
            core.search(&conn, &search_request("transactional"))
                .expect("search")
                .hits
                .len(),
            1
        );

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            core.delete(&tx, doc_id).expect("delete in tx");
            tx.commit().expect("commit host tx");
        }
        assert!(core
            .search(&conn, &search_request("transactional"))
            .expect("search")
            .hits
            .is_empty());
    }
}
