use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const DEFAULT_EMBEDDING_DIM: usize = 256;
pub const LM2V_MAGIC: [u8; 4] = *b"LM2V";
pub const LM2V_VERSION: u32 = 1;

const MAX_LM2V_DIM: usize = 4096;
const MAX_LM2V_VOCAB: usize = 2_000_000;
const HEADER_BYTES: usize = 16;
const RRF_K: f64 = 60.0;
const SEARCH_CANDIDATE_LIMIT: usize = 64;
const SEARCH_RESULT_LIMIT: usize = 25;
const MIN_SEMANTIC_SIMILARITY: f32 = 0.05;
const WORD_HASH_SLOTS: usize = 8;
const TRIGRAM_HASH_SLOTS: usize = 4;
const WORD_FEATURE_WEIGHT: f32 = 1.5;
const TRIGRAM_FEATURE_WEIGHT: f32 = 0.6;
const SUBTITLE_SOURCE_TYPE: &str = "subtitle";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    Lexical,
    Semantic,
    #[default]
    Hybrid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResultDto {
    pub source_type: String,
    pub course_id: i64,
    pub course_title: String,
    pub lecture_id: i64,
    pub lecture_title: String,
    pub timestamp_ms: i64,
    pub snippet: String,
    pub score: f64,
    pub match_source: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    pub source_type: String,
    pub course_id: i64,
    pub lecture_id: i64,
    pub timestamp_ms: i64,
    pub snippet: String,
    pub raw_score: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FusedCandidate {
    pub source_type: String,
    pub course_id: i64,
    pub lecture_id: i64,
    pub timestamp_ms: i64,
    pub snippet: String,
    pub score: f64,
    pub match_source: String,
}

#[derive(Debug, Clone)]
pub struct StaticEmbeddingModel {
    dim: usize,
    vocab: HashMap<String, Vec<f32>>,
    model_path: Option<PathBuf>,
}

impl Default for StaticEmbeddingModel {
    fn default() -> Self {
        Self::fallback_hash(DEFAULT_EMBEDDING_DIM)
    }
}

impl StaticEmbeddingModel {
    #[must_use]
    pub fn fallback_hash(dim: usize) -> Self {
        Self {
            dim: dim.max(1),
            vocab: HashMap::new(),
            model_path: None,
        }
    }

    pub fn from_vocab(dim: usize, vocab: HashMap<String, Vec<f32>>) -> AppResult<Self> {
        if dim == 0 || dim > MAX_LM2V_DIM {
            return Err(AppError::InvalidInput(format!(
                "embedding dimension {dim} must be in 1..={MAX_LM2V_DIM}"
            )));
        }

        for (token, vec) in &vocab {
            if vec.len() != dim {
                return Err(AppError::InvalidInput(format!(
                    "embedding vector for token '{token}' has length {}, expected {dim}",
                    vec.len()
                )));
            }
        }

        Ok(Self {
            dim,
            vocab,
            model_path: None,
        })
    }

    #[must_use]
    pub fn dim(&self) -> usize {
        self.dim
    }

    #[must_use]
    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    #[must_use]
    pub fn is_weights_loaded(&self) -> bool {
        !self.vocab.is_empty()
    }

    #[must_use]
    pub fn model_path(&self) -> Option<&Path> {
        self.model_path.as_deref()
    }

    #[must_use]
    pub fn default_model_path(data_dir: &Path) -> PathBuf {
        data_dir
            .join("models")
            .join("model2vec")
            .join("potion-base-8m.lm2v")
    }

    #[must_use]
    pub fn load_default(data_dir: &Path) -> Self {
        let path = Self::default_model_path(data_dir);
        if path.is_file() {
            match Self::load_from_file(&path) {
                Ok(model) => {
                    tracing::info!(
                        path = %path.display(),
                        dim = model.dim,
                        vocab = model.vocab.len(),
                        "loaded Model2Vec static embedding weights"
                    );
                    return model;
                }
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to load Model2Vec weights; falling back to built-in hash embedder"
                    );
                }
            }
        }

        Self::fallback_hash(DEFAULT_EMBEDDING_DIM)
    }

    pub fn load_from_file(path: &Path) -> AppResult<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_lm2v_bytes(&bytes, Some(path.to_path_buf()))
    }

    pub fn write_to_file(&self, path: &Path) -> AppResult<()> {
        let bytes = self.to_lm2v_bytes()?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, bytes)?;
        Ok(())
    }

    pub fn to_lm2v_bytes(&self) -> AppResult<Vec<u8>> {
        let dim_u32 = u32::try_from(self.dim)
            .map_err(|_| AppError::InvalidInput("embedding dimension exceeds u32".to_string()))?;
        let vocab_count_u32 = u32::try_from(self.vocab.len())
            .map_err(|_| AppError::InvalidInput("vocabulary size exceeds u32".to_string()))?;

        let mut entries: Vec<(&String, &Vec<f32>)> = self.vocab.iter().collect();
        entries.sort_by_key(|(token, _)| *token);

        let vector_bytes = self
            .dim
            .checked_mul(std::mem::size_of::<f32>())
            .ok_or_else(|| AppError::InvalidInput("embedding byte size overflow".to_string()))?;

        let mut out = Vec::with_capacity(HEADER_BYTES + entries.len() * (16 + vector_bytes));
        out.extend_from_slice(&LM2V_MAGIC);
        out.extend_from_slice(&LM2V_VERSION.to_le_bytes());
        out.extend_from_slice(&dim_u32.to_le_bytes());
        out.extend_from_slice(&vocab_count_u32.to_le_bytes());

        for (token, vector) in entries {
            if vector.len() != self.dim {
                return Err(AppError::InvalidInput(format!(
                    "token '{token}' vector length {} does not match model dim {}",
                    vector.len(),
                    self.dim
                )));
            }
            let token_bytes = token.as_bytes();
            let token_len = u16::try_from(token_bytes.len()).map_err(|_| {
                AppError::InvalidInput(format!(
                    "token length {} exceeds u16::MAX",
                    token_bytes.len()
                ))
            })?;
            out.extend_from_slice(&token_len.to_le_bytes());
            out.extend_from_slice(token_bytes);
            for &value in vector {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }

        Ok(out)
    }

    pub fn from_lm2v_bytes(bytes: &[u8], model_path: Option<PathBuf>) -> AppResult<Self> {
        if bytes.len() < HEADER_BYTES {
            return Err(AppError::InvalidInput(
                "LM2V file is shorter than 16-byte header".to_string(),
            ));
        }

        if bytes[0..4] != LM2V_MAGIC {
            return Err(AppError::InvalidInput(
                "invalid LM2V magic header".to_string(),
            ));
        }

        let version = read_u32_le(bytes, 4)?;
        if version != LM2V_VERSION {
            return Err(AppError::InvalidInput(format!(
                "unsupported LM2V version {version}; expected {LM2V_VERSION}"
            )));
        }

        let dim = read_u32_le(bytes, 8)? as usize;
        if dim == 0 || dim > MAX_LM2V_DIM {
            return Err(AppError::InvalidInput(format!(
                "invalid LM2V embedding dimension {dim}"
            )));
        }

        let vocab_count = read_u32_le(bytes, 12)? as usize;
        if vocab_count > MAX_LM2V_VOCAB {
            return Err(AppError::InvalidInput(format!(
                "LM2V vocab_count {vocab_count} exceeds maximum {MAX_LM2V_VOCAB}"
            )));
        }

        let vec_byte_len = dim
            .checked_mul(std::mem::size_of::<f32>())
            .ok_or_else(|| AppError::InvalidInput("LM2V vector size overflow".to_string()))?;

        let mut cursor = HEADER_BYTES;
        let mut vocab = HashMap::with_capacity(vocab_count.min(65_536));

        for entry_idx in 0..vocab_count {
            let token_len = usize::from(read_u16_le(bytes, cursor)?);
            cursor += 2;

            let token_end = cursor.checked_add(token_len).ok_or_else(|| {
                AppError::InvalidInput(format!("LM2V token length overflow at entry {entry_idx}"))
            })?;
            let token_slice = bytes.get(cursor..token_end).ok_or_else(|| {
                AppError::InvalidInput(format!("LM2V truncated token at entry {entry_idx}"))
            })?;
            let token = std::str::from_utf8(token_slice)
                .map_err(|err| {
                    AppError::InvalidInput(format!(
                        "LM2V invalid UTF-8 token at entry {entry_idx}: {err}"
                    ))
                })?
                .to_lowercase();
            cursor = token_end;

            let vec_end = cursor.checked_add(vec_byte_len).ok_or_else(|| {
                AppError::InvalidInput(format!("LM2V vector length overflow at entry {entry_idx}"))
            })?;
            let vec_slice = bytes.get(cursor..vec_end).ok_or_else(|| {
                AppError::InvalidInput(format!("LM2V truncated vector at entry {entry_idx}"))
            })?;
            let vector = decode_embedding(vec_slice).ok_or_else(|| {
                AppError::InvalidInput(format!("LM2V malformed vector bytes at entry {entry_idx}"))
            })?;
            cursor = vec_end;

            vocab.insert(token, vector);
        }

        if cursor != bytes.len() {
            return Err(AppError::InvalidInput(format!(
                "LM2V file has {} trailing bytes",
                bytes.len() - cursor
            )));
        }

        Ok(Self {
            dim,
            vocab,
            model_path,
        })
    }

    #[must_use]
    pub fn embed_text(&self, text: &str) -> Vec<f32> {
        let tokens = tokenize(text);
        if tokens.is_empty() {
            return vec![0.0_f32; self.dim];
        }

        let mut pooled = vec![0.0_f32; self.dim];
        let mut token_buf = vec![0.0_f32; self.dim];

        for token in &tokens {
            if let Some(vec) = self.vocab.get(token) {
                for (dst, &src) in pooled.iter_mut().zip(vec.iter()) {
                    *dst += src;
                }
            } else if self.accumulate_vocab_trigrams(token, &mut token_buf) {
                for (dst, &src) in pooled.iter_mut().zip(token_buf.iter()) {
                    *dst += src;
                }
            } else {
                project_subword_token(token, &mut token_buf);
                for (dst, &src) in pooled.iter_mut().zip(token_buf.iter()) {
                    *dst += src;
                }
            }
        }

        let inv_count = 1.0_f32 / (tokens.len() as f32);
        for value in &mut pooled {
            *value *= inv_count;
        }
        pooled
    }

    fn accumulate_vocab_trigrams(&self, token: &str, out: &mut [f32]) -> bool {
        if self.vocab.is_empty() {
            return false;
        }

        out.fill(0.0);
        let chars: Vec<char> = token.chars().collect();
        if chars.len() < 3 {
            return false;
        }

        let mut matched = 0usize;
        let mut trigram = String::with_capacity(12);
        for window in chars.windows(3) {
            trigram.clear();
            trigram.push(window[0]);
            trigram.push(window[1]);
            trigram.push(window[2]);
            if let Some(vec) = self.vocab.get(&trigram) {
                for (dst, &src) in out.iter_mut().zip(vec.iter()) {
                    *dst += src;
                }
                matched += 1;
            }
        }

        if matched == 0 {
            return false;
        }

        let inv = 1.0_f32 / (matched as f32);
        for value in out.iter_mut() {
            *value *= inv;
        }
        true
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> AppResult<u16> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| AppError::InvalidInput("unexpected EOF reading u16".to_string()))?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| AppError::InvalidInput("invalid u16 slice".to_string()))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> AppResult<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| AppError::InvalidInput("unexpected EOF reading u32".to_string()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| AppError::InvalidInput("invalid u32 slice".to_string()))?;
    Ok(u32::from_le_bytes(arr))
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn add_signed_projection(feature_hash: u64, slots: usize, weight: f32, out: &mut [f32]) {
    let dim = out.len();
    if dim == 0 {
        return;
    }

    for slot in 0..slots {
        let seed = feature_hash ^ (slot as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mixed = splitmix64(seed);
        let bucket = (mixed as usize) % dim;
        let sign = if (mixed >> 63) == 0 {
            1.0_f32
        } else {
            -1.0_f32
        };
        out[bucket] += sign * weight;
    }
}

fn project_subword_token(token: &str, out: &mut [f32]) {
    out.fill(0.0);
    if token.is_empty() || out.is_empty() {
        return;
    }

    let word_hash = fnv1a_64(token.as_bytes()) ^ 0x574f_5244_5f48_4153;
    add_signed_projection(word_hash, WORD_HASH_SLOTS, WORD_FEATURE_WEIGHT, out);

    let mut padded = Vec::with_capacity(token.chars().count() + 2);
    padded.push('^');
    padded.extend(token.chars());
    padded.push('$');

    if padded.len() >= 3 {
        let mut trigram_buf = String::with_capacity(12);
        for window in padded.windows(3) {
            trigram_buf.clear();
            trigram_buf.push(window[0]);
            trigram_buf.push(window[1]);
            trigram_buf.push(window[2]);
            let tri_hash = fnv1a_64(trigram_buf.as_bytes()) ^ 0x5452_4947_5241_4d53;
            add_signed_projection(tri_hash, TRIGRAM_HASH_SLOTS, TRIGRAM_FEATURE_WEIGHT, out);
        }
    }

    // Scale each OOV token vector to unit L2 length so long words with many trigrams
    // do not drown out short technical terms during mean-pooling.
    let norm = out.iter().map(|&v| v * v).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        let inv_norm = 1.0_f32 / norm;
        for value in out.iter_mut() {
            *value *= inv_norm;
        }
    }
}

#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }

    let mut dot = 0.0_f32;
    let mut norm_a = 0.0_f32;
    let mut norm_b = 0.0_f32;

    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f32::EPSILON {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

#[must_use]
pub fn encode_embedding(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(std::mem::size_of_val(vec));
    for &value in vec {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[must_use]
pub fn decode_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }

    let mut values = Vec::with_capacity(chunks.len());
    for &chunk in chunks {
        values.push(f32::from_le_bytes(chunk));
    }
    Some(values)
}

pub fn index_lecture_cue_embeddings(
    db: &Database,
    model: &StaticEmbeddingModel,
    lecture_id: i64,
) -> AppResult<usize> {
    db.with_tx(|tx| {
        let cues: Vec<(i64, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, repaired_text, raw_text
                 FROM subtitle_cues
                 WHERE lecture_id = ?1
                 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![lecture_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut update_stmt =
            tx.prepare("UPDATE subtitle_cues SET embedding_blob = ?1 WHERE id = ?2")?;

        for (cue_id, repaired_text, raw_text) in &cues {
            let text = if repaired_text.trim().is_empty() {
                raw_text.as_str()
            } else {
                repaired_text.as_str()
            };
            let embedding = model.embed_text(text);
            let blob = encode_embedding(&embedding);
            update_stmt.execute(params![blob, cue_id])?;
        }

        Ok(cues.len())
    })
}

fn dedupe_key(source_type: &str, lecture_id: i64, timestamp_ms: i64) -> (String, i64, i64) {
    (
        source_type.to_string(),
        lecture_id,
        timestamp_ms.max(0) / 1_000,
    )
}

fn dedupe_ranked_candidates(hits: &[RankedCandidate]) -> Vec<&RankedCandidate> {
    let mut seen = HashSet::with_capacity(hits.len());
    let mut unique = Vec::with_capacity(hits.len());
    for hit in hits {
        let key = dedupe_key(&hit.source_type, hit.lecture_id, hit.timestamp_ms);
        if seen.insert(key) {
            unique.push(hit);
        }
    }
    unique
}

fn match_source_priority(match_source: &str) -> u8 {
    match match_source {
        "hybrid" => 0,
        "fts5" => 1,
        "semantic" => 2,
        _ => 3,
    }
}

#[must_use]
pub fn rrf_fuse(
    fts_hits: &[RankedCandidate],
    semantic_hits: &[RankedCandidate],
    limit: usize,
) -> Vec<FusedCandidate> {
    if limit == 0 {
        return Vec::new();
    }

    struct Accum {
        source_type: String,
        course_id: i64,
        lecture_id: i64,
        timestamp_ms: i64,
        snippet: String,
        fts_contrib: Option<f64>,
        semantic_contrib: Option<f64>,
    }

    let unique_fts = dedupe_ranked_candidates(fts_hits);
    let unique_semantic = dedupe_ranked_candidates(semantic_hits);
    let mut fused_map: HashMap<(String, i64, i64), Accum> =
        HashMap::with_capacity(unique_fts.len() + unique_semantic.len());

    for (idx, hit) in unique_fts.into_iter().enumerate() {
        let rank_fts = (idx + 1) as f64;
        let contrib = 1.0 / (RRF_K + rank_fts);
        let key = dedupe_key(&hit.source_type, hit.lecture_id, hit.timestamp_ms);
        fused_map.insert(
            key,
            Accum {
                source_type: hit.source_type.clone(),
                course_id: hit.course_id,
                lecture_id: hit.lecture_id,
                timestamp_ms: hit.timestamp_ms,
                snippet: hit.snippet.clone(),
                fts_contrib: Some(contrib),
                semantic_contrib: None,
            },
        );
    }

    for (idx, hit) in unique_semantic.into_iter().enumerate() {
        let rank_vec = (idx + 1) as f64;
        let contrib = 1.0 / (RRF_K + rank_vec);
        let key = dedupe_key(&hit.source_type, hit.lecture_id, hit.timestamp_ms);
        if let Some(existing) = fused_map.get_mut(&key) {
            existing.semantic_contrib = Some(contrib);
            if existing.snippet.trim().is_empty() {
                existing.snippet = hit.snippet.clone();
            }
        } else {
            fused_map.insert(
                key,
                Accum {
                    source_type: hit.source_type.clone(),
                    course_id: hit.course_id,
                    lecture_id: hit.lecture_id,
                    timestamp_ms: hit.timestamp_ms,
                    snippet: hit.snippet.clone(),
                    fts_contrib: None,
                    semantic_contrib: Some(contrib),
                },
            );
        }
    }

    let mut results: Vec<FusedCandidate> = fused_map
        .into_values()
        .map(|entry| {
            let match_source = match (entry.fts_contrib, entry.semantic_contrib) {
                (Some(_), Some(_)) => "hybrid",
                (Some(_), None) => "fts5",
                (None, Some(_)) => "semantic",
                (None, None) => "fts5",
            };
            let score = entry.fts_contrib.unwrap_or(0.0) + entry.semantic_contrib.unwrap_or(0.0);
            FusedCandidate {
                source_type: entry.source_type,
                course_id: entry.course_id,
                lecture_id: entry.lecture_id,
                timestamp_ms: entry.timestamp_ms,
                snippet: entry.snippet,
                score,
                match_source: match_source.to_string(),
            }
        })
        .collect();

    results.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                match_source_priority(&a.match_source).cmp(&match_source_priority(&b.match_source))
            })
            .then_with(|| a.lecture_id.cmp(&b.lecture_id))
            .then_with(|| a.timestamp_ms.cmp(&b.timestamp_ms))
    });
    results.truncate(limit);
    results
}

fn search_fts_candidates(
    db: &Database,
    query: &str,
    limit: usize,
) -> AppResult<Vec<RankedCandidate>> {
    let hits = db.search_fts(query, limit)?;
    let mut candidates = Vec::with_capacity(hits.len());
    for (idx, hit) in hits.into_iter().enumerate() {
        let rank = (idx + 1) as f64;
        candidates.push(RankedCandidate {
            source_type: hit.source_type,
            course_id: hit.course_id,
            lecture_id: hit.lecture_id,
            timestamp_ms: hit.timestamp_ms,
            snippet: hit.snippet,
            raw_score: 1.0 / (RRF_K + rank),
        });
    }
    Ok(candidates)
}

fn search_semantic_candidates(
    db: &Database,
    model: &StaticEmbeddingModel,
    query: &str,
    limit: usize,
) -> AppResult<Vec<RankedCandidate>> {
    let query_vec = model.embed_text(query);
    if query_vec.iter().all(|&v| v.abs() <= f32::EPSILON) {
        return Ok(Vec::new());
    }

    let mut scored: Vec<RankedCandidate> = db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT sc.lecture_id, l.course_id, sc.start_ms, sc.repaired_text, sc.raw_text, sc.embedding_blob
             FROM subtitle_cues sc
             JOIN lectures l ON l.id = sc.lecture_id
             WHERE sc.embedding_blob IS NOT NULL",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Vec<u8>>(5)?,
            ))
        })?;

        let mut matches = Vec::new();
        for row_res in rows {
            let (lecture_id, course_id, start_ms, repaired_text, raw_text, blob) = row_res?;
            let Some(cue_vec) = decode_embedding(&blob) else {
                continue;
            };
            if cue_vec.len() != query_vec.len() {
                continue;
            }
            let sim = cosine_similarity(&query_vec, &cue_vec);
            if sim < MIN_SEMANTIC_SIMILARITY {
                continue;
            }
            let snippet = if repaired_text.trim().is_empty() {
                raw_text
            } else {
                repaired_text
            };
            matches.push(RankedCandidate {
                source_type: SUBTITLE_SOURCE_TYPE.to_string(),
                course_id,
                lecture_id,
                timestamp_ms: start_ms,
                snippet,
                raw_score: f64::from(sim),
            });
        }

        Ok(matches)
    })?;

    scored.sort_by(|a, b| {
        b.raw_score
            .total_cmp(&a.raw_score)
            .then_with(|| a.lecture_id.cmp(&b.lecture_id))
            .then_with(|| a.timestamp_ms.cmp(&b.timestamp_ms))
    });

    let mut seen = HashSet::with_capacity(scored.len().min(limit));
    let mut deduped = Vec::with_capacity(scored.len().min(limit));
    for candidate in scored {
        let key = dedupe_key(
            &candidate.source_type,
            candidate.lecture_id,
            candidate.timestamp_ms,
        );
        if seen.insert(key) {
            deduped.push(candidate);
            if deduped.len() >= limit {
                break;
            }
        }
    }

    Ok(deduped)
}

fn enrich_results_with_titles(
    db: &Database,
    fused: Vec<FusedCandidate>,
) -> AppResult<Vec<SearchResultDto>> {
    if fused.is_empty() {
        return Ok(Vec::new());
    }

    let lecture_ids: HashSet<i64> = fused.iter().map(|item| item.lecture_id).collect();
    let metadata: HashMap<i64, (i64, String, String)> = db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT l.course_id, l.title, c.title
             FROM lectures l
             JOIN courses c ON c.id = l.course_id AND c.account_id = l.account_id
             WHERE l.id = ?1",
        )?;

        let mut map = HashMap::with_capacity(lecture_ids.len());
        for lecture_id in lecture_ids {
            if let Some(entry) = stmt
                .query_row(params![lecture_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .optional()?
            {
                map.insert(lecture_id, entry);
            }
        }
        Ok(map)
    })?;

    Ok(fused
        .into_iter()
        .map(|item| {
            let (course_id, lecture_title, course_title) =
                metadata.get(&item.lecture_id).cloned().unwrap_or_else(|| {
                    (
                        item.course_id,
                        format!("Lecture #{}", item.lecture_id),
                        format!("Course #{}", item.course_id),
                    )
                });
            SearchResultDto {
                source_type: item.source_type,
                course_id,
                course_title,
                lecture_id: item.lecture_id,
                lecture_title,
                timestamp_ms: item.timestamp_ms,
                snippet: item.snippet,
                score: item.score,
                match_source: item.match_source,
            }
        })
        .collect())
}

pub fn search_library_in_db(
    db: &Database,
    model: &StaticEmbeddingModel,
    query: &str,
    mode: SearchMode,
) -> AppResult<Vec<SearchResultDto>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let fused = match mode {
        SearchMode::Lexical => {
            let fts_hits = search_fts_candidates(db, trimmed, SEARCH_CANDIDATE_LIMIT)?;
            let unique_fts = dedupe_ranked_candidates(&fts_hits);
            unique_fts
                .into_iter()
                .take(SEARCH_RESULT_LIMIT)
                .map(|hit| FusedCandidate {
                    source_type: hit.source_type.clone(),
                    course_id: hit.course_id,
                    lecture_id: hit.lecture_id,
                    timestamp_ms: hit.timestamp_ms,
                    snippet: hit.snippet.clone(),
                    score: hit.raw_score,
                    match_source: "fts5".to_string(),
                })
                .collect()
        }
        SearchMode::Semantic => {
            let semantic_hits =
                search_semantic_candidates(db, model, trimmed, SEARCH_RESULT_LIMIT)?;
            semantic_hits
                .into_iter()
                .map(|hit| FusedCandidate {
                    source_type: hit.source_type,
                    course_id: hit.course_id,
                    lecture_id: hit.lecture_id,
                    timestamp_ms: hit.timestamp_ms,
                    snippet: hit.snippet,
                    score: hit.raw_score,
                    match_source: "semantic".to_string(),
                })
                .collect()
        }
        SearchMode::Hybrid => {
            let fts_hits = search_fts_candidates(db, trimmed, SEARCH_CANDIDATE_LIMIT)?;
            let semantic_hits =
                search_semantic_candidates(db, model, trimmed, SEARCH_CANDIDATE_LIMIT)?;
            rrf_fuse(&fts_hits, &semantic_hits, SEARCH_RESULT_LIMIT)
        }
    };

    enrich_results_with_titles(db, fused)
}

#[tauri::command]
pub async fn search_library(
    state: tauri::State<'_, AppState>,
    query: String,
    mode: SearchMode,
) -> AppResult<Vec<SearchResultDto>> {
    let db = state.db.clone();
    let embedder = Arc::clone(&state.embedder);
    tokio::task::spawn_blocking(move || search_library_in_db(&db, &embedder, &query, mode))
        .await
        .map_err(|err| AppError::Database(format!("search task failed: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitles::{ingest_lecture_subtitles, ingest_lecture_subtitles_with_embedder};
    use uuid::Uuid;

    fn seed_test_library(db: &Database) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Personal', 'personal', 'www', 'lectra/acc-1')",
                [],
            )?;
            conn.execute(
                "INSERT INTO courses (id, account_id, title, instructor_name)
                 VALUES (10, 'acc-1', 'Rust Systems Programming', 'Jane Doe'),
                        (20, 'acc-1', 'Modern CSS Architecture', 'John Smith')",
                [],
            )?;
            conn.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (1, 10, 'acc-1', 1, 'Memory Model'),
                        (2, 20, 'acc-1', 1, 'Layout Systems')",
                [],
            )?;
            conn.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec)
                 VALUES (100, 1, 10, 'acc-1', 1, 'Ownership and Borrowing Deep Dive', 'Video', 600),
                        (200, 2, 20, 'acc-1', 1, 'Flexbox and Grid Alignment', 'Video', 480)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn lm2v_binary_write_read_round_trip_and_validation() {
        let mut vocab = HashMap::new();
        vocab.insert("memory".to_string(), vec![1.0, 0.0, 0.25, -0.5]);
        vocab.insert("ownership".to_string(), vec![0.5, 0.75, 0.0, 0.25]);
        vocab.insert("borrow".to_string(), vec![0.25, 0.5, 0.75, 0.0]);

        let model = StaticEmbeddingModel::from_vocab(4, vocab).unwrap();
        let temp_dir = std::env::temp_dir().join(format!("lectra-lm2v-{}", Uuid::new_v4()));
        let file_path = temp_dir.join("potion-test.lm2v");

        model.write_to_file(&file_path).unwrap();
        let loaded = StaticEmbeddingModel::load_from_file(&file_path).unwrap();

        assert_eq!(loaded.dim(), 4);
        assert_eq!(loaded.vocab_size(), 3);
        assert!(loaded.is_weights_loaded());
        assert_eq!(loaded.model_path(), Some(file_path.as_path()));

        let expected = model.embed_text("Memory Ownership");
        let actual = loaded.embed_text("memory ownership");
        assert_eq!(actual, expected);
        assert!(cosine_similarity(&actual, &expected) > 0.9999);

        let bad_magic = b"NOPE\x01\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00";
        assert!(StaticEmbeddingModel::from_lm2v_bytes(bad_magic, None).is_err());

        let truncated = b"LM2V\x01\x00\x00\x00\x04\x00\x00\x00\x01\x00\x00\x00\x05\x00ab";
        assert!(StaticEmbeddingModel::from_lm2v_bytes(truncated, None).is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn load_default_uses_installed_lm2v_or_falls_back_cleanly() {
        let temp_dir = std::env::temp_dir().join(format!("lectra-lm2v-def-{}", Uuid::new_v4()));

        let fallback = StaticEmbeddingModel::load_default(&temp_dir);
        assert_eq!(fallback.dim(), DEFAULT_EMBEDDING_DIM);
        assert!(!fallback.is_weights_loaded());

        let mut vocab = HashMap::new();
        vocab.insert("rust".to_string(), vec![1.0; 8]);
        let custom = StaticEmbeddingModel::from_vocab(8, vocab).unwrap();
        let default_path = StaticEmbeddingModel::default_model_path(&temp_dir);
        custom.write_to_file(&default_path).unwrap();

        let loaded = StaticEmbeddingModel::load_default(&temp_dir);
        assert_eq!(loaded.dim(), 8);
        assert!(loaded.is_weights_loaded());
        assert_eq!(loaded.vocab_size(), 1);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn embedding_blob_encode_decode_round_trip() {
        let vec = vec![0.0_f32, -1.5, 0.25, 3.125];
        let encoded = encode_embedding(&vec);
        assert_eq!(encoded.len(), 16);
        assert_eq!(decode_embedding(&encoded), Some(vec));
        assert_eq!(decode_embedding(&[1, 2, 3]), None);
    }

    #[test]
    fn semantic_similarity_ranks_conceptual_memory_ownership_borrow_above_unrelated() {
        let model = StaticEmbeddingModel::fallback_hash(DEFAULT_EMBEDDING_DIM);

        let query = model.embed_text("memory ownership borrow");
        let relevant = model.embed_text(
            "Rust enforces memory safety through ownership rules and immutable borrowing",
        );
        let partial = model.embed_text("Shared references borrow heap allocations safely");
        let unrelated = model.embed_text("CSS flexbox aligns navigation buttons horizontally");

        let sim_relevant = cosine_similarity(&query, &relevant);
        let sim_partial = cosine_similarity(&query, &partial);
        let sim_unrelated = cosine_similarity(&query, &unrelated);

        assert!(
            sim_relevant > sim_unrelated + 0.2,
            "expected relevant ({sim_relevant}) to rank well above unrelated ({sim_unrelated})"
        );
        assert!(
            sim_partial > sim_unrelated,
            "expected partial ({sim_partial}) to rank above unrelated ({sim_unrelated})"
        );
    }

    #[test]
    fn rrf_fuse_combines_scores_and_deduplicates_within_same_second() {
        let fts = vec![
            RankedCandidate {
                source_type: "subtitle".to_string(),
                course_id: 10,
                lecture_id: 100,
                timestamp_ms: 12_200,
                snippet: "Rust <mark>ownership</mark> prevents data races".to_string(),
                raw_score: 0.9,
            },
            RankedCandidate {
                source_type: "note".to_string(),
                course_id: 10,
                lecture_id: 100,
                timestamp_ms: 45_000,
                snippet: "Review <mark>borrow</mark> checker lifetimes".to_string(),
                raw_score: 0.5,
            },
        ];

        let semantic = vec![
            RankedCandidate {
                source_type: "subtitle".to_string(),
                course_id: 10,
                lecture_id: 100,
                timestamp_ms: 12_800,
                snippet: "Rust ownership prevents data races".to_string(),
                raw_score: 0.88,
            },
            RankedCandidate {
                source_type: "subtitle".to_string(),
                course_id: 20,
                lecture_id: 200,
                timestamp_ms: 5_000,
                snippet: "Allocators manage heap blocks".to_string(),
                raw_score: 0.61,
            },
        ];

        let fused = rrf_fuse(&fts, &semantic, 10);
        assert_eq!(fused.len(), 3);
        assert_eq!(fused[0].lecture_id, 100);
        assert_eq!(fused[0].match_source, "hybrid");
        assert!(fused[0].snippet.contains("<mark>ownership</mark>"));

        let expected_top_score = 1.0 / (60.0 + 1.0) + 1.0 / (60.0 + 1.0);
        assert!((fused[0].score - expected_top_score).abs() < 1e-12);
    }

    #[test]
    fn search_library_supports_lexical_semantic_and_hybrid_modes_with_title_enrichment() {
        let db = Database::open_in_memory().unwrap();
        seed_test_library(&db);
        let model = StaticEmbeddingModel::default();

        let rust_vtt = "\
WEBVTT

00:00:05.000 --> 00:00:10.000
Rust guarantees memory safety through ownership and borrowing rules

00:00:25.000 --> 00:00:30.000
Stack frames drop values deterministically when scope ends
";
        let css_vtt = "\
WEBVTT

00:00:08.000 --> 00:00:14.000
CSS flexbox distributes horizontal spacing across responsive cards
";

        assert_eq!(
            ingest_lecture_subtitles_with_embedder(&db, &model, 100, "en", rust_vtt).unwrap(),
            2
        );
        assert_eq!(
            ingest_lecture_subtitles(&db, 200, "en", css_vtt).unwrap(),
            1
        );

        assert_eq!(index_lecture_cue_embeddings(&db, &model, 100).unwrap(), 2);

        let lexical =
            search_library_in_db(&db, &model, "ownership borrowing", SearchMode::Lexical).unwrap();
        assert_eq!(lexical.len(), 1);
        assert_eq!(lexical[0].match_source, "fts5");
        assert_eq!(lexical[0].course_id, 10);
        assert_eq!(lexical[0].course_title, "Rust Systems Programming");
        assert_eq!(lexical[0].lecture_id, 100);
        assert_eq!(
            lexical[0].lecture_title,
            "Ownership and Borrowing Deep Dive"
        );
        assert_eq!(lexical[0].timestamp_ms, 5_000);

        let semantic =
            search_library_in_db(&db, &model, "memory ownership borrow", SearchMode::Semantic)
                .unwrap();
        assert!(!semantic.is_empty());
        assert_eq!(semantic[0].match_source, "semantic");
        assert_eq!(semantic[0].lecture_id, 100);
        assert_eq!(semantic[0].timestamp_ms, 5_000);
        assert_eq!(semantic[0].course_title, "Rust Systems Programming");

        let auto_indexed_css = search_library_in_db(
            &db,
            &model,
            "flexbox responsive layout",
            SearchMode::Semantic,
        )
        .unwrap();
        assert!(!auto_indexed_css.is_empty());
        assert_eq!(auto_indexed_css[0].lecture_id, 200);
        assert_eq!(auto_indexed_css[0].course_title, "Modern CSS Architecture");

        let hybrid =
            search_library_in_db(&db, &model, "memory ownership", SearchMode::Hybrid).unwrap();
        assert!(!hybrid.is_empty());
        assert_eq!(hybrid[0].match_source, "hybrid");
        assert_eq!(hybrid[0].lecture_id, 100);
        assert_eq!(hybrid[0].timestamp_ms, 5_000);
        assert_eq!(hybrid[0].course_title, "Rust Systems Programming");
        assert_eq!(hybrid[0].lecture_title, "Ownership and Borrowing Deep Dive");

        assert!(search_library_in_db(&db, &model, "   ", SearchMode::Hybrid)
            .unwrap()
            .is_empty());
    }
}
