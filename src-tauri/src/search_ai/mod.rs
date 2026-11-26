pub mod whisper;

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
const MIN_L2_NORM: f32 = 1e-8;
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
        l2_normalize_in_place(&mut pooled);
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
    l2_normalize_in_place(out);
}

pub fn l2_normalize_in_place(vec: &mut [f32]) -> bool {
    let norm = vec.iter().map(|&v| v * v).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= MIN_L2_NORM {
        return false;
    }

    let inv_norm = 1.0_f32 / norm;
    for value in vec.iter_mut() {
        *value *= inv_norm;
    }
    true
}

#[must_use]
pub fn dot_product_le_bytes(query_unit: &[f32], blob: &[u8]) -> Option<f32> {
    if query_unit.len().checked_mul(4) != Some(blob.len()) {
        return None;
    }

    let (q_quads, q_rem) = query_unit.as_chunks::<4>();
    let (b_quads, b_rem) = blob.as_chunks::<16>();

    let mut acc0 = 0.0_f32;
    let mut acc1 = 0.0_f32;
    let mut acc2 = 0.0_f32;
    let mut acc3 = 0.0_f32;

    for (q, b) in q_quads.iter().zip(b_quads.iter()) {
        let v0 = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let v1 = f32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        let v2 = f32::from_le_bytes([b[8], b[9], b[10], b[11]]);
        let v3 = f32::from_le_bytes([b[12], b[13], b[14], b[15]]);
        acc0 += q[0] * v0;
        acc1 += q[1] * v1;
        acc2 += q[2] * v2;
        acc3 += q[3] * v3;
    }

    let mut sum = (acc0 + acc1) + (acc2 + acc3);
    let (b_tail, _) = b_rem.as_chunks::<4>();
    for (&q, &b) in q_rem.iter().zip(b_tail.iter()) {
        sum += q * f32::from_le_bytes(b);
    }

    Some(sum)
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

struct TopSemanticRow {
    score: f32,
    course_id: i64,
    lecture_id: i64,
    timestamp_ms: i64,
    second_bucket: i64,
    snippet: String,
}

fn cmp_semantic_rank(
    a_score: f32,
    a_lecture_id: i64,
    a_timestamp_ms: i64,
    b_score: f32,
    b_lecture_id: i64,
    b_timestamp_ms: i64,
) -> std::cmp::Ordering {
    a_score
        .total_cmp(&b_score)
        .then_with(|| b_lecture_id.cmp(&a_lecture_id))
        .then_with(|| b_timestamp_ms.cmp(&a_timestamp_ms))
}

fn find_worst_semantic_idx(items: &[TopSemanticRow]) -> Option<usize> {
    items
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            cmp_semantic_rank(
                a.score,
                a.lecture_id,
                a.timestamp_ms,
                b.score,
                b.lecture_id,
                b.timestamp_ms,
            )
        })
        .map(|(idx, _)| idx)
}

fn search_semantic_candidates(
    db: &Database,
    model: &StaticEmbeddingModel,
    query: &str,
    limit: usize,
) -> AppResult<Vec<RankedCandidate>> {
    if limit == 0 {
        return Ok(Vec::new());
    }

    let query_vec = model.embed_text(query);
    if query_vec.iter().all(|&v| v.abs() <= f32::EPSILON) {
        return Ok(Vec::new());
    }

    let mut top: Vec<TopSemanticRow> = db.with_conn(|conn| {
        let mut stmt = conn.prepare_cached(
            "SELECT sc.embedding_blob, sc.lecture_id, l.course_id, sc.start_ms, sc.repaired_text, sc.raw_text
             FROM subtitle_cues sc
             JOIN lectures l ON l.id = sc.lecture_id
             WHERE sc.embedding_blob IS NOT NULL",
        )?;

        let mut rows = stmt.query([])?;
        let mut heap: Vec<TopSemanticRow> = Vec::with_capacity(limit);
        let mut worst_idx: Option<usize> = None;

        while let Some(row) = rows.next()? {
            let rusqlite::types::ValueRef::Blob(blob) = row.get_ref(0)? else {
                continue;
            };
            let Some(raw_sim) = dot_product_le_bytes(&query_vec, blob) else {
                continue;
            };
            let sim = raw_sim.clamp(-1.0, 1.0);
            if sim < MIN_SEMANTIC_SIMILARITY {
                continue;
            }

            if let Some(wi) = worst_idx {
                if sim < heap[wi].score {
                    continue;
                }
            }

            let lecture_id: i64 = row.get(1)?;
            let timestamp_ms: i64 = row.get(3)?;
            if let Some(wi) = worst_idx {
                let worst = &heap[wi];
                if !cmp_semantic_rank(
                    sim,
                    lecture_id,
                    timestamp_ms,
                    worst.score,
                    worst.lecture_id,
                    worst.timestamp_ms,
                )
                .is_gt()
                {
                    continue;
                }
            }

            let second_bucket = timestamp_ms.max(0) / 1_000;
            let existing_idx = heap
                .iter()
                .position(|h| h.lecture_id == lecture_id && h.second_bucket == second_bucket);
            if let Some(idx) = existing_idx {
                let existing = &heap[idx];
                if !cmp_semantic_rank(
                    sim,
                    lecture_id,
                    timestamp_ms,
                    existing.score,
                    existing.lecture_id,
                    existing.timestamp_ms,
                )
                .is_gt()
                {
                    continue;
                }
            }

            let course_id: i64 = row.get(2)?;
            let repaired: String = row.get(4)?;
            let snippet = if repaired.trim().is_empty() {
                row.get(5)?
            } else {
                repaired
            };
            let entry = TopSemanticRow {
                score: sim,
                course_id,
                lecture_id,
                timestamp_ms,
                second_bucket,
                snippet,
            };

            if let Some(idx) = existing_idx {
                heap[idx] = entry;
                if worst_idx == Some(idx) {
                    worst_idx = find_worst_semantic_idx(&heap);
                }
            } else if let Some(wi) = worst_idx {
                heap[wi] = entry;
                worst_idx = find_worst_semantic_idx(&heap);
            } else {
                heap.push(entry);
                if heap.len() == limit {
                    worst_idx = find_worst_semantic_idx(&heap);
                }
            }
        }

        Ok(heap)
    })?;

    top.sort_by(|a, b| {
        cmp_semantic_rank(
            b.score,
            b.lecture_id,
            b.timestamp_ms,
            a.score,
            a.lecture_id,
            a.timestamp_ms,
        )
    });

    Ok(top
        .into_iter()
        .map(|item| RankedCandidate {
            source_type: SUBTITLE_SOURCE_TYPE.to_string(),
            course_id: item.course_id,
            lecture_id: item.lecture_id,
            timestamp_ms: item.timestamp_ms,
            snippet: item.snippet,
            raw_score: f64::from(item.score),
        })
        .collect())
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
        let mut stmt = conn.prepare_cached(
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

    #[test]
    fn embed_text_outputs_unit_norm_and_dot_product_matches_cosine_similarity() {
        let mut raw = vec![3.0_f32, 4.0];
        assert!(l2_normalize_in_place(&mut raw));
        assert!((raw[0] - 0.6).abs() < 1e-6);
        assert!((raw[1] - 0.8).abs() < 1e-6);

        let mut zero = vec![0.0_f32; 4];
        assert!(!l2_normalize_in_place(&mut zero));
        assert_eq!(zero, vec![0.0_f32; 4]);

        let mut tiny = vec![1e-10_f32, -1e-10];
        assert!(!l2_normalize_in_place(&mut tiny));
        assert_eq!(tiny, vec![1e-10_f32, -1e-10]);

        let hash_model = StaticEmbeddingModel::fallback_hash(DEFAULT_EMBEDDING_DIM);
        let a = hash_model.embed_text("Rust ownership lifetimes and borrow checker");
        let b = hash_model.embed_text("Shared references borrow stack memory safely");
        let norm_a = a.iter().map(|v| v * v).sum::<f32>().sqrt();
        let norm_b = b.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!(
            (norm_a - 1.0).abs() < 1e-5,
            "expected hash embed norm ~1.0, got {norm_a}"
        );
        assert!(
            (norm_b - 1.0).abs() < 1e-5,
            "expected hash embed norm ~1.0, got {norm_b}"
        );

        let blob_b = encode_embedding(&b);
        let dot = dot_product_le_bytes(&a, &blob_b).unwrap();
        let cos = cosine_similarity(&a, &b);
        assert!(
            (dot - cos).abs() < 1e-5,
            "expected dot ({dot}) to match cosine ({cos}) within 1e-5"
        );
        assert_eq!(dot_product_le_bytes(&a, &blob_b[..blob_b.len() - 4]), None);
        assert_eq!(dot_product_le_bytes(&a, &[0, 1, 2]), None);

        let mut vocab = HashMap::new();
        vocab.insert(
            "rust".to_string(),
            vec![3.0, -4.0, 2.0, 1.0, 5.0, -2.0, 0.5],
        );
        vocab.insert(
            "memory".to_string(),
            vec![1.0, 2.5, -3.0, 4.0, -1.5, 3.0, 2.0],
        );
        vocab.insert(
            "allocator".to_string(),
            vec![2.0, 1.0, 4.0, -2.0, 3.5, 1.0, -1.5],
        );
        let vocab_model = StaticEmbeddingModel::from_vocab(7, vocab).unwrap();

        let va = vocab_model.embed_text("rust memory");
        let vb = vocab_model.embed_text("memory allocator");
        let norm_va = va.iter().map(|v| v * v).sum::<f32>().sqrt();
        let norm_vb = vb.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!(
            (norm_va - 1.0).abs() < 1e-5,
            "expected vocab embed norm ~1.0, got {norm_va}"
        );
        assert!(
            (norm_vb - 1.0).abs() < 1e-5,
            "expected vocab embed norm ~1.0, got {norm_vb}"
        );

        let blob_vb = encode_embedding(&vb);
        let vocab_dot = dot_product_le_bytes(&va, &blob_vb).unwrap();
        let vocab_cos = cosine_similarity(&va, &vb);
        assert!(
            (vocab_dot - vocab_cos).abs() < 1e-5,
            "expected vocab dot ({vocab_dot}) to match cosine ({vocab_cos}) within 1e-5"
        );
    }

    #[test]
    fn hybrid_search_over_3000_cues_completes_under_50ms() {
        let db = Database::open_in_memory().unwrap();
        let model = StaticEmbeddingModel::fallback_hash(DEFAULT_EMBEDDING_DIM);

        let courses: &[(i64, &str)] = &[
            (1, "Rust Systems Programming"),
            (2, "SQLite Storage Internals"),
            (3, "Distributed Consensus Architecture"),
            (4, "Modern Frontend Engineering"),
            (5, "Container Networking and Security"),
        ];

        let domain_templates: &[&str] = &[
            "Exploring thread scheduling primitives and stack frame layout across modules",
            "Measuring page cache eviction behavior under sequential write heavy workloads",
            "Comparing heartbeat intervals across replicated state machine clusters in production",
            "Refactoring component composition patterns to minimize unnecessary layout recalculations",
            "Configuring packet filtering rules and virtual bridge interfaces for isolated services",
            "Profiling heap allocation hotspots during streaming parser execution paths",
            "Inspecting btree leaf splits and overflow page pointers in embedded databases",
            "Handling network partitions and split brain recovery across multi region nodes",
            "Optimizing viewport rendering pipelines with CSS grid template tracks and gaps",
            "Auditing mutual TLS certificate rotation schedules across ingress gateways",
        ];

        let target_cues: &[(i64, i64, &str, &str)] = &[
            (
                101,
                1,
                "Rust borrow checker enforces exclusive mutable references and prevents data races",
                "borrow checker exclusive mutable references",
            ),
            (
                202,
                2,
                "SQLite write ahead logging enables concurrent readers alongside checkpointing writers",
                "sqlite write ahead logging checkpointing",
            ),
            (
                303,
                3,
                "Raft leader election requires randomized timeout intervals and majority quorum votes",
                "raft leader election majority quorum",
            ),
            (
                404,
                4,
                "React reconciliation diffs virtual fiber trees before committing DOM mutations",
                "react reconciliation virtual fiber trees",
            ),
            (
                505,
                5,
                "Linux cgroups and namespaces isolate container memory limits and process trees",
                "linux cgroups namespaces container memory",
            ),
        ];

        db.with_tx(|tx| {
            tx.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-bench', 'Bench', 'personal', 'www', 'lectra/acc-bench')",
                [],
            )?;

            for &(course_id, title) in courses {
                tx.execute(
                    "INSERT INTO courses (id, account_id, title, instructor_name)
                     VALUES (?1, 'acc-bench', ?2, 'Bench Instructor')",
                    params![course_id, title],
                )?;
                tx.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title)
                     VALUES (?1, ?2, 'acc-bench', 1, 'Core Curriculum')",
                    params![course_id, course_id],
                )?;
                for offset in 0..6_i64 {
                    let lecture_id = course_id * 100 + offset + 1;
                    tx.execute(
                        "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, duration_sec)
                         VALUES (?1, ?2, ?3, 'acc-bench', ?4, ?5, 'Video', 900)",
                        params![
                            lecture_id,
                            course_id,
                            course_id,
                            offset + 1,
                            format!("{title} — Lecture {}", offset + 1)
                        ],
                    )?;
                }
            }

            let mut cue_stmt = tx.prepare(
                "INSERT INTO subtitle_cues (lecture_id, lang, start_ms, end_ms, raw_text, repaired_text, embedding_blob)
                 VALUES (?1, 'en', ?2, ?3, ?4, ?4, ?5)",
            )?;
            let mut fts_stmt = tx.prepare(
                "INSERT INTO library_search_fts (source_type, course_id, lecture_id, timestamp_ms, content)
                 VALUES ('subtitle', ?1, ?2, ?3, ?4)",
            )?;

            let mut inserted = 0usize;
            for &(course_id, _) in courses {
                for offset in 0..6_i64 {
                    let lecture_id = course_id * 100 + offset + 1;
                    for cue_idx in 0..100_i64 {
                        let start_ms = cue_idx * 4_000;
                        let end_ms = start_ms + 3_500;
                        let text = target_cues
                            .iter()
                            .find(|&&(target_lec, _, _, _)| {
                                cue_idx == 42 && target_lec == lecture_id
                            })
                            .map(|&(_, _, cue_text, _)| cue_text.to_string())
                            .unwrap_or_else(|| {
                                format!(
                                    "{} episode {} segment {}",
                                    domain_templates
                                        [(inserted + cue_idx as usize) % domain_templates.len()],
                                    lecture_id,
                                    cue_idx
                                )
                            });
                        let embedding = model.embed_text(&text);
                        let blob = encode_embedding(&embedding);
                        cue_stmt.execute(params![lecture_id, start_ms, end_ms, &text, blob])?;
                        fts_stmt.execute(params![course_id, lecture_id, start_ms, &text])?;
                        inserted += 1;
                    }
                }
            }
            assert_eq!(inserted, 3_000);
            Ok(())
        })
        .unwrap();

        let _ = search_library_in_db(&db, &model, "warmup page cache", SearchMode::Hybrid).unwrap();

        for &(expected_lecture_id, expected_course_id, _, query) in target_cues {
            let started = std::time::Instant::now();
            let results = search_library_in_db(&db, &model, query, SearchMode::Hybrid).unwrap();
            let elapsed = started.elapsed();

            assert!(
                !results.is_empty(),
                "expected non-empty hybrid results for query '{query}'"
            );
            assert_eq!(
                results[0].lecture_id, expected_lecture_id,
                "expected lecture {expected_lecture_id} at rank 0 for query '{query}', got {:?}",
                results[0]
            );
            assert_eq!(results[0].course_id, expected_course_id);
            assert_eq!(results[0].match_source, "hybrid");
            assert!(
                elapsed < std::time::Duration::from_millis(50),
                "hybrid search over 3,000 cues for '{query}' took {:.2}ms (budget: < 50ms)",
                elapsed.as_secs_f64() * 1_000.0
            );
        }
    }
}
