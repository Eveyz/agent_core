use anyhow::{Context, Result};
use chrono::Utc;
use std::sync::Arc;

use super::embedding::{EmbeddingModel, bytes_to_embedding, cosine_similarity, embedding_to_bytes};
use super::salience::{MemoryCategory, SalienceConfig, SalienceScorer};
use super::storage::Storage;

/// A record in the recall (short-term conversational) memory.
#[derive(Debug, Clone)]
pub struct RecallRecord {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub embedding: Vec<f32>,
    pub importance: f32,
    pub memory_strength: f32,
    pub access_count: u32,
    pub last_accessed_at: Option<String>,
    pub category: MemoryCategory,
    pub created_at: String,
}

pub struct RecallMemory {
    storage: Storage,
    embedding_model: Option<Arc<EmbeddingModel>>,
    scorer: SalienceScorer,
}

impl RecallMemory {
    pub fn new(storage: Storage, embedding_model: Arc<EmbeddingModel>) -> Self {
        Self {
            storage,
            embedding_model: Some(embedding_model),
            scorer: SalienceScorer::new(SalienceConfig::default()),
        }
    }

    pub fn without_embedding(storage: Storage) -> Self {
        Self {
            storage,
            embedding_model: None,
            scorer: SalienceScorer::new(SalienceConfig::default()),
        }
    }

    pub fn with_config(mut self, config: SalienceConfig) -> Self {
        self.scorer = SalienceScorer::new(config);
        self
    }

    pub fn scorer(&self) -> &SalienceScorer {
        &self.scorer
    }

    /// Access the embedding model (for HNSW index sync).
    pub fn embedding_model(&self) -> Option<&Arc<EmbeddingModel>> {
        self.embedding_model.as_ref()
    }

    /// Clone the underlying storage handle (for background index building).
    pub fn storage(&self) -> super::Storage {
        self.storage.clone()
    }

    /// Access the primary DB connection (for writes / transactions).
    pub fn storage_conn(&self) -> parking_lot::MutexGuard<'_, rusqlite::Connection> {
        self.storage.conn()
    }

    /// Access a read-only WAL connection from the reader pool (for searches).
    pub fn read_conn(&self) -> parking_lot::MutexGuard<'_, rusqlite::Connection> {
        self.storage.read_conn()
    }

    /// Parse a recall row statically (for use from MemoryManager).
    pub fn parse_recall_row_static(row: &rusqlite::Row) -> rusqlite::Result<RecallRecord> {
        Self::parse_recall_row(row)
    }

    /// Parse a recall row whose SQL projection omits the heavy `embedding` BLOB.
    pub fn parse_recall_row_without_embedding(
        row: &rusqlite::Row,
    ) -> rusqlite::Result<RecallRecord> {
        let category_str: String = row.get(8)?;
        Ok(RecallRecord {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            embedding: Vec::new(),
            importance: row.get(4)?,
            memory_strength: row.get(5)?,
            access_count: row.get(6)?,
            last_accessed_at: row.get(7)?,
            category: MemoryCategory::from_str(&category_str),
            created_at: row.get(9)?,
        })
    }

    // ── Store ───────────────────────────────────────────────────────

    /// Store a memory with automatic importance rating.
    /// importance: optional override (0.0-1.0). If None, uses auto-rating.
    pub fn store(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        importance: Option<f32>,
    ) -> Result<String> {
        self.store_with_embedding(session_id, role, content, importance, None)
    }

    /// Store a memory using an optional precomputed embedding vector.
    pub fn store_with_embedding(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        importance: Option<f32>,
        precomputed_embedding: Option<&[f32]>,
    ) -> Result<String> {
        self.store_returning_embedding(session_id, role, content, importance, precomputed_embedding)
            .map(|(id, _)| id)
    }

    pub(crate) fn store_returning_embedding(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        importance: Option<f32>,
        precomputed_embedding: Option<&[f32]>,
    ) -> Result<(String, Vec<f32>)> {
        let id = uuid::Uuid::new_v4().to_string();
        let embedding = match precomputed_embedding {
            Some(emb) if !emb.is_empty() => emb.to_vec(),
            _ => match self.embedding_model {
                Some(ref model) => model.embed_single(content)?,
                None => Vec::new(),
            },
        };
        let embedding_bytes = if embedding.is_empty() {
            Vec::new()
        } else {
            embedding_to_bytes(&embedding)
        };
        let now = Utc::now().to_rfc3339();

        let importance =
            importance.unwrap_or_else(|| self.scorer.auto_rate_importance(content, role));

        let category = MemoryCategory::classify(content, role);
        let category_str = match category {
            MemoryCategory::Conversation => "Conversation",
            MemoryCategory::Decision => "Decision",
            MemoryCategory::Code => "Code",
            MemoryCategory::Preference => "Preference",
            MemoryCategory::Trivia => "Trivia",
        };

        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let reflection_sequence: i64 = tx.query_row(
            "UPDATE reflection_sequence_counter SET value = value + 1 WHERE singleton = 1 RETURNING value",
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO recall_memory (id, session_id, role, content, embedding, importance, memory_strength, access_count, category, created_at, reflection_sequence) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1.0, 0, ?7, ?8, ?9)",
            rusqlite::params![id, session_id, role, content, embedding_bytes, importance, category_str, now, reflection_sequence],
        )
        .context("failed to store recall memory")?;
        tx.commit()?;

        Ok((id, embedding))
    }

    /// Legacy compatibility: store with raw importance float.
    pub fn store_raw(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        importance: f32,
    ) -> Result<String> {
        self.store(session_id, role, content, Some(importance))
    }

    // ── Search ──────────────────────────────────────────────────────

    /// Search recall memory using the salience scorer
    /// (Ebbinghaus decay × semantic similarity × importance).
    /// Falls back to keyword search when no embedding model is available.
    pub fn search(&self, query: &str, top_k: usize) -> Result<Vec<RecallRecord>> {
        if let Some(ref model) = self.embedding_model {
            let query_embedding = model.embed_single(query)?;
            self.search_by_vector(&query_embedding, query, top_k)
        } else {
            self.search_by_keyword(query, top_k)
        }
    }

    /// Build an FTS5 MATCH query string from user input.
    /// Returns None if no usable terms remain after filtering.
    fn build_fts_query(text: &str) -> Option<String> {
        let terms: Vec<String> = text
            .split_whitespace()
            .filter(|s| s.chars().count() >= 2)
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_alphanumeric() || !c.is_ascii())
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .collect();

        if terms.is_empty() {
            return None;
        }

        Some(
            terms
                .iter()
                .map(|t| format!("{t}*"))
                .collect::<Vec<_>>()
                .join(" OR "),
        )
    }

    /// Collect candidate IDs from FTS5 keyword match + recent records.
    /// Returns a Vec of record IDs to score.
    fn collect_candidates(
        db: &rusqlite::Connection,
        query_text: &str,
        fts_limit: usize,
        recent_limit: usize,
    ) -> Vec<i64> {
        let mut candidates = std::collections::HashSet::new();

        // Source 1: FTS5 keyword match
        if let Some(fts_query) = Self::build_fts_query(query_text) {
            if let Ok(mut stmt) = db.prepare_cached(
                "SELECT rowid FROM recall_memory_fts WHERE recall_memory_fts MATCH ?1 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt
                    .query_map(rusqlite::params![fts_query, fts_limit as i64], |row| {
                        row.get::<_, i64>(0)
                    })
                {
                    for row in rows.flatten() {
                        candidates.insert(row);
                    }
                }
            }
        }

        // Source 2: Most recent records (always include for recency-based recall)
        if let Ok(mut stmt) =
            db.prepare_cached("SELECT rowid FROM recall_memory ORDER BY created_at DESC LIMIT ?1")
        {
            if let Ok(rows) = stmt.query_map(rusqlite::params![recent_limit as i64], |row| {
                row.get::<_, i64>(0)
            }) {
                for row in rows.flatten() {
                    candidates.insert(row);
                }
            }
        }

        candidates.into_iter().collect()
    }

    fn collect_session_candidates(
        db: &rusqlite::Connection,
        session_id: &str,
        query_text: &str,
        fts_limit: usize,
        recent_limit: usize,
    ) -> Vec<i64> {
        let mut candidates = std::collections::HashSet::new();
        if let Some(fts_query) = Self::build_fts_query(query_text) {
            if let Ok(mut stmt) = db.prepare_cached(
                "SELECT r.rowid FROM recall_memory_fts f JOIN recall_memory r ON r.rowid = f.rowid \
                 WHERE recall_memory_fts MATCH ?1 AND r.session_id = ?2 LIMIT ?3",
            ) {
                if let Ok(rows) = stmt.query_map(
                    rusqlite::params![fts_query, session_id, fts_limit as i64],
                    |row| row.get::<_, i64>(0),
                ) {
                    candidates.extend(rows.flatten());
                }
            }
        }
        if let Ok(mut stmt) = db.prepare_cached(
            "SELECT rowid FROM recall_memory WHERE session_id = ?1 ORDER BY created_at DESC LIMIT ?2",
        ) {
            if let Ok(rows) = stmt.query_map(
                rusqlite::params![session_id, recent_limit as i64],
                |row| row.get::<_, i64>(0),
            ) {
                candidates.extend(rows.flatten());
            }
        }
        candidates.into_iter().collect()
    }

    /// Keyword-based search fallback (no embedding model).
    /// Uses FTS5 full-text search instead of LIKE for better performance.
    pub fn search_by_keyword(&self, query: &str, top_k: usize) -> Result<Vec<RecallRecord>> {
        let db = self.storage.read_conn();

        // Try FTS5 first
        if let Some(fts_query) = Self::build_fts_query(query) {
            let mut stmt = db.prepare_cached(
                "SELECT r.id, r.session_id, r.role, r.content, r.embedding, r.importance, \
                 COALESCE(r.memory_strength, 1.0), COALESCE(r.access_count, 0), \
                 r.last_accessed_at, COALESCE(r.category, 'Conversation'), r.created_at \
                 FROM recall_memory_fts f \
                 JOIN recall_memory r ON r.rowid = f.rowid \
                 WHERE recall_memory_fts MATCH ?1 \
                 ORDER BY rank LIMIT ?2",
            )?;

            let rows = stmt.query_map(rusqlite::params![fts_query, top_k as i64], |row| {
                Self::parse_recall_row(row)
            })?;

            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            if !results.is_empty() {
                return Ok(results);
            }
        }

        // Fallback: LIKE search
        let pattern = format!("%{}%", query);
        let mut stmt = db.prepare_cached(
            "SELECT id, session_id, role, content, embedding, importance, \
             COALESCE(memory_strength, 1.0), COALESCE(access_count, 0), \
             last_accessed_at, COALESCE(category, 'Conversation'), created_at \
             FROM recall_memory WHERE content LIKE ?1 \
             ORDER BY created_at DESC LIMIT ?2",
        )?;

        let rows = stmt.query_map(rusqlite::params![pattern, top_k as i64], |row| {
            Self::parse_recall_row(row)
        })?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    pub fn search_by_keyword_for_session(
        &self,
        session_id: &str,
        query: &str,
        top_k: usize,
    ) -> Result<Vec<RecallRecord>> {
        let db = self.storage.read_conn();
        if let Some(fts_query) = Self::build_fts_query(query) {
            let mut stmt = db.prepare_cached(
                "SELECT r.id, r.session_id, r.role, r.content, r.embedding, r.importance, \
                 COALESCE(r.memory_strength, 1.0), COALESCE(r.access_count, 0), \
                 r.last_accessed_at, COALESCE(r.category, 'Conversation'), r.created_at \
                 FROM recall_memory_fts f JOIN recall_memory r ON r.rowid = f.rowid \
                 WHERE recall_memory_fts MATCH ?1 AND r.session_id = ?2 ORDER BY rank LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                rusqlite::params![fts_query, session_id, top_k as i64],
                Self::parse_recall_row,
            )?;
            let results: Vec<_> = rows.collect::<rusqlite::Result<_>>()?;
            if !results.is_empty() {
                return Ok(results);
            }
        }
        let pattern = format!("%{}%", query);
        let mut stmt = db.prepare_cached(
            "SELECT id, session_id, role, content, embedding, importance, \
             COALESCE(memory_strength, 1.0), COALESCE(access_count, 0), \
             last_accessed_at, COALESCE(category, 'Conversation'), created_at \
             FROM recall_memory WHERE session_id = ?1 AND content LIKE ?2 \
             ORDER BY created_at DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![session_id, pattern, top_k as i64],
            Self::parse_recall_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Parse a row into a RecallRecord.
    fn parse_recall_row(row: &rusqlite::Row) -> rusqlite::Result<RecallRecord> {
        let embedding_bytes: Option<Vec<u8>> = row.get(4)?;
        let category_str: String = row.get(9)?;
        Ok(RecallRecord {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            embedding: embedding_bytes
                .as_deref()
                .map(bytes_to_embedding)
                .unwrap_or_default(),
            importance: row.get(5)?,
            memory_strength: row.get(6)?,
            access_count: row.get(7)?,
            last_accessed_at: row.get(8)?,
            category: MemoryCategory::from_str(&category_str),
            created_at: row.get(10)?,
        })
    }

    /// Search by query embedding vector.
    /// Uses FTS5 pre-filtering to reduce candidate set from 1000 to ~150.
    pub fn search_by_vector(
        &self,
        query_embedding: &[f32],
        query_text: &str,
        top_k: usize,
    ) -> Result<Vec<RecallRecord>> {
        self.search_by_vector_scoped(query_embedding, query_text, None, top_k)
    }

    pub fn search_by_vector_for_session(
        &self,
        session_id: &str,
        query_embedding: &[f32],
        query_text: &str,
        top_k: usize,
    ) -> Result<Vec<RecallRecord>> {
        self.search_by_vector_scoped(query_embedding, query_text, Some(session_id), top_k)
    }

    fn search_by_vector_scoped(
        &self,
        query_embedding: &[f32],
        query_text: &str,
        session_id: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<RecallRecord>> {
        let db = self.storage.read_conn();

        // Phase 1: Collect candidates via FTS5 + recent records
        let rowids = match session_id {
            Some(session_id) => {
                Self::collect_session_candidates(&db, session_id, query_text, 50, 100)
            }
            None => Self::collect_candidates(&db, query_text, 50, 100),
        };

        if rowids.is_empty() {
            return Ok(Vec::new());
        }

        // Phase 2: Load full records for candidates
        let placeholders = rowids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");

        let sql = format!(
            "SELECT id, session_id, role, content, embedding, importance, \
             COALESCE(memory_strength, 1.0), COALESCE(access_count, 0), \
             last_accessed_at, COALESCE(category, 'Conversation'), created_at \
             FROM recall_memory WHERE rowid IN ({})",
            placeholders
        );

        let params: Vec<&dyn rusqlite::ToSql> =
            rowids.iter().map(|r| r as &dyn rusqlite::ToSql).collect();

        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(params.as_slice(), |row| Self::parse_recall_row(row))?;

        let now = Utc::now();
        let mut scored: Vec<(f32, RecallRecord)> = Vec::new();

        for row in rows {
            let record = row?;

            let semantic = cosine_similarity(query_embedding, &record.embedding);

            let hours_since = chrono::DateTime::parse_from_rfc3339(&record.created_at)
                .ok()
                .map(|dt| (now - dt.with_timezone(&Utc)).num_hours().max(0) as f32)
                .unwrap_or(0.0);

            let score = self.scorer.retrieval_score(
                semantic,
                hours_since,
                record.memory_strength,
                record.importance,
                record.category,
            );

            scored.push((score, record));
        }

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_k);

        Ok(scored.into_iter().map(|(_, r)| r).collect())
    }

    // ── Scored search (returns breakdown) ───────────────────────────

    /// Search and return scored records with score breakdown.
    /// Uses FTS5 pre-filtering to reduce candidate set.
    pub fn search_scored(
        &self,
        query: &str,
        top_k: usize,
    ) -> Result<Vec<super::salience::ScoredRecord>> {
        let model = self.embedding_model.as_ref().ok_or_else(|| {
            anyhow::anyhow!("embedding model not available; search_scored requires embedding")
        })?;
        let query_embedding = model.embed_single(query)?;

        let db = self.storage.read_conn();

        // Phase 1: Collect candidates via FTS5 + recent records
        let rowids = Self::collect_candidates(&db, query, 50, 100);

        if rowids.is_empty() {
            return Ok(Vec::new());
        }

        // Phase 2: Load and score candidates
        let placeholders = rowids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");

        let sql = format!(
            "SELECT id, content, embedding, importance, \
             COALESCE(memory_strength, 1.0), \
             COALESCE(category, 'Conversation'), \
             created_at \
             FROM recall_memory WHERE rowid IN ({})",
            placeholders
        );

        let params: Vec<&dyn rusqlite::ToSql> =
            rowids.iter().map(|r| r as &dyn rusqlite::ToSql).collect();

        let mut stmt = db.prepare(&sql)?;
        let now = Utc::now();
        let mut scored: Vec<(f32, super::salience::ScoredRecord)> = Vec::new();

        let rows = stmt.query_map(params.as_slice(), |row| {
            let embedding_bytes: Vec<u8> = row.get(2)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                bytes_to_embedding(&embedding_bytes),
                row.get::<_, f32>(3)?,
                row.get::<_, f32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;

        for row in rows {
            let (id, content, embedding, importance, memory_strength, category_str, created_at) =
                row?;

            let semantic = cosine_similarity(&query_embedding, &embedding);

            let hours_since = chrono::DateTime::parse_from_rfc3339(&created_at)
                .ok()
                .map(|dt| (now - dt.with_timezone(&Utc)).num_hours().max(0) as f32)
                .unwrap_or(0.0);

            let category = MemoryCategory::from_str(&category_str);
            let recall =
                self.scorer
                    .recall_score(hours_since, memory_strength, importance, category);
            let total = self.scorer.retrieval_score(
                semantic,
                hours_since,
                memory_strength,
                importance,
                category,
            );

            scored.push((
                total,
                super::salience::ScoredRecord {
                    id,
                    content,
                    total_score: total,
                    semantic_score: semantic,
                    recall_score: recall,
                    importance,
                    memory_strength,
                    hours_since_created: hours_since,
                    category,
                },
            ));
        }

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_k);

        Ok(scored.into_iter().map(|(_, r)| r).collect())
    }

    // ── Strength reinforcement ──────────────────────────────────────

    /// Bump the memory_strength and access_count of a record (called after retrieval).
    pub fn bump_strength(&self, id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let db = self.storage.conn();

        // Read current strength
        let current_strength: f32 = db
            .query_row(
                "SELECT COALESCE(memory_strength, 1.0) FROM recall_memory WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get(0),
            )
            .unwrap_or(1.0);

        let new_strength = self.scorer.bump_strength(current_strength);

        db.execute(
            "UPDATE recall_memory SET memory_strength = ?1, access_count = access_count + 1, last_accessed_at = ?2 WHERE id = ?3",
            rusqlite::params![new_strength, now, id],
        )
        .context("failed to bump memory strength")?;

        Ok(())
    }

    /// Bump strength for multiple records (e.g., top-K search results).
    /// Holds a single lock for the entire batch.
    pub fn bump_strength_batch(&self, ids: &[&str]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        let db = self.storage.conn();

        for id in ids {
            let current_strength: f32 = db
                .query_row(
                    "SELECT COALESCE(memory_strength, 1.0) FROM recall_memory WHERE id = ?1",
                    rusqlite::params![id],
                    |row| row.get(0),
                )
                .unwrap_or(1.0);

            let new_strength = self.scorer.bump_strength(current_strength);

            let _ = db.execute(
                "UPDATE recall_memory SET memory_strength = ?1, access_count = access_count + 1, last_accessed_at = ?2 WHERE id = ?3",
                rusqlite::params![new_strength, now, id],
            );
        }
        Ok(())
    }

    // ── Date search ─────────────────────────────────────────────────

    pub fn search_by_date(
        &self,
        start: &str,
        end: &str,
        top_k: usize,
    ) -> Result<Vec<RecallRecord>> {
        let db = self.storage.conn();
        let mut stmt = db
            .prepare(
                "SELECT id, session_id, role, content, embedding, importance, \
                 COALESCE(memory_strength, 1.0), \
                 COALESCE(access_count, 0), \
                 last_accessed_at, \
                 COALESCE(category, 'Conversation'), \
                 created_at \
                 FROM recall_memory WHERE created_at >= ?1 AND created_at <= ?2 \
                 ORDER BY created_at DESC LIMIT ?3",
            )
            .context("failed to prepare date search query")?;

        let rows = stmt.query_map(rusqlite::params![start, end, top_k as i64], |row| {
            let embedding_bytes: Vec<u8> = row.get(4)?;
            let category_str: String = row.get(9)?;
            Ok(RecallRecord {
                id: row.get(0)?,
                session_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                embedding: bytes_to_embedding(&embedding_bytes),
                importance: row.get(5)?,
                memory_strength: row.get(6)?,
                access_count: row.get(7)?,
                last_accessed_at: row.get(8)?,
                category: MemoryCategory::from_str(&category_str),
                created_at: row.get(10)?,
            })
        })?;

        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    // ── Stats ───────────────────────────────────────────────────────

    /// Get count and average strength of memories.
    pub fn stats(&self) -> Result<MemoryStats> {
        let db = self.storage.conn();
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM recall_memory", [], |row| row.get(0))
            .unwrap_or(0);
        let avg_strength: f64 = db
            .query_row(
                "SELECT AVG(COALESCE(memory_strength, 1.0)) FROM recall_memory",
                [],
                |row| row.get(0),
            )
            .unwrap_or(1.0);
        let avg_importance: f64 = db
            .query_row("SELECT AVG(importance) FROM recall_memory", [], |row| {
                row.get(0)
            })
            .unwrap_or(0.5);

        Ok(MemoryStats {
            total_count: count as usize,
            avg_strength: avg_strength as f32,
            avg_importance: avg_importance as f32,
        })
    }

    // ── Proactive forgetting ────────────────────────────────────────

    /// Prune cold memories: delete records whose estimated recall score
    /// has fallen below `min_score` AND importance is below `min_importance`.
    /// Returns the number of deleted records.
    pub fn prune_cold_memories(
        &self,
        min_score: f32,
        min_importance: f32,
        max_to_delete: usize,
    ) -> Result<usize> {
        Ok(self
            .prune_cold_memories_returning_ids(min_score, min_importance, max_to_delete)?
            .len())
    }

    /// Like [`Self::prune_cold_memories`], returning deleted recall IDs so
    /// in-RAM BM25/HNSW indexes can evict them immediately.
    pub fn prune_cold_memories_returning_ids(
        &self,
        min_score: f32,
        min_importance: f32,
        max_to_delete: usize,
    ) -> Result<Vec<String>> {
        let db = self.storage.conn();
        let now = Utc::now();

        let mut stmt = db
            .prepare(
                "SELECT r.id, r.importance, COALESCE(r.memory_strength, 1.0), \
                 COALESCE(r.category, 'Conversation'), r.created_at \
                 FROM recall_memory r LEFT JOIN reflection_state s ON s.session_id = r.session_id \
                 CROSS JOIN reflection_control c \
                 WHERE (c.enabled = 0 OR r.reflection_sequence <= COALESCE(s.last_reflected_sequence, 0)) \
                   AND importance < ?1 \
                 ORDER BY r.created_at ASC LIMIT ?2",
            )
            .context("failed to prepare prune query")?;

        let mut to_delete = Vec::new();
        let rows = stmt.query_map(
            rusqlite::params![min_importance, max_to_delete as i64],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, f32>(1)?,
                    row.get::<_, f32>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?;

        for row in rows {
            let (id, importance, strength, category_str, created_at) = row?;
            let hours_since = chrono::DateTime::parse_from_rfc3339(&created_at)
                .ok()
                .map(|dt| (now - dt.with_timezone(&Utc)).num_hours().max(0) as f32)
                .unwrap_or(0.0);

            let category = MemoryCategory::from_str(&category_str);
            let recall = self
                .scorer
                .recall_score(hours_since, strength, importance, category);
            if recall < min_score {
                to_delete.push(id);
            }
        }

        let deleted = to_delete.len();
        if deleted > 0 {
            // Build IN clause
            let placeholders: Vec<String> = to_delete
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", i + 1))
                .collect();
            let sql = format!(
                "DELETE FROM recall_memory WHERE id IN ({})",
                placeholders.join(", ")
            );
            let params: Vec<rusqlite::types::Value> = to_delete
                .iter()
                .map(|id| rusqlite::types::Value::Text(id.clone()))
                .collect();
            let param_refs: Vec<&dyn rusqlite::types::ToSql> = params
                .iter()
                .map(|p| p as &dyn rusqlite::types::ToSql)
                .collect();

            db.execute(&sql, param_refs.as_slice())
                .context("failed to prune cold memories")?;
        }

        Ok(to_delete)
    }

    /// Promote old high-importance memories to archival memory.
    /// Returns the number of promoted records.
    pub fn promote_to_archival(
        &self,
        archival: &super::archival::ArchivalMemory,
        min_importance: f32,
        max_to_promote: usize,
    ) -> Result<usize> {
        Ok(self
            .promote_to_archival_returning_ids(archival, min_importance, max_to_promote)?
            .len())
    }

    /// Atomically promote old high-importance recall rows to `archival_memory`
    /// inside a single transaction without re-entering the non-reentrant `Storage` mutex.
    pub fn promote_to_archival_returning_ids(
        &self,
        _archival: &super::archival::ArchivalMemory,
        min_importance: f32,
        max_to_promote: usize,
    ) -> Result<Vec<String>> {
        let mut db = self.storage.conn();

        let candidates: Vec<(String, String, Vec<u8>, String, String, f32, String)> = {
            let mut stmt = db
                .prepare(
                    "SELECT r.id, r.content, r.embedding, r.role, r.session_id, r.importance, \
                     COALESCE(r.category, 'Conversation') \
                     FROM recall_memory r LEFT JOIN reflection_state s ON s.session_id = r.session_id \
                     CROSS JOIN reflection_control c \
                     WHERE (c.enabled = 0 OR r.reflection_sequence <= COALESCE(s.last_reflected_sequence, 0)) \
                       AND importance >= ?1 \
                     ORDER BY r.created_at ASC LIMIT ?2",
                )
                .context("failed to prepare promote query")?;

            let rows = stmt.query_map(
                rusqlite::params![min_importance, max_to_promote as i64],
                |row| {
                    let embedding_bytes: Option<Vec<u8>> = row.get(2)?;
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        embedding_bytes.unwrap_or_default(),
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, f32>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let mut promoted_ids = Vec::with_capacity(candidates.len());
        {
            let mut insert_stmt = tx.prepare_cached(
                "INSERT INTO archival_memory (id, content, embedding, metadata, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            let mut delete_stmt = tx.prepare_cached("DELETE FROM recall_memory WHERE id = ?1")?;

            for (id, content, embedding_bytes, role, session_id, importance, category_str) in
                candidates
            {
                let archival_id = uuid::Uuid::new_v4().to_string();
                let metadata = serde_json::json!({
                    "promoted_from": "recall",
                    "original_role": role,
                    "original_session_id": session_id,
                    "original_importance": importance,
                    "original_category": category_str,
                })
                .to_string();

                insert_stmt.execute(rusqlite::params![
                    archival_id,
                    content,
                    embedding_bytes,
                    metadata,
                    now,
                ])?;
                delete_stmt.execute(rusqlite::params![id])?;
                promoted_ids.push(id);
            }
        }
        tx.commit()?;

        Ok(promoted_ids)
    }
}

#[derive(Debug, Clone)]
pub struct MemoryStats {
    pub total_count: usize,
    pub avg_strength: f32,
    pub avg_importance: f32,
}
