//! BM25 full-text search index (powered by tantivy).
//!
//! Builds an in-memory index from all recall records. Writes are synchronous
//! — tantivy's writer handles concurrent add/delete with internal locking.
//!
//! The index is rebuilt from SQLite on restart (Brain initialization).

use anyhow::{Context, Result};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use parking_lot::Mutex;
use tantivy::{
    Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, collector::TopDocs, doc,
    query::QueryParser, schema::*,
};

const BM25_AUTO_COMMIT_THRESHOLD: usize = 64;
/// Tantivy's minimum per-thread writer heap is 15 MB; 1 writer thread avoids
/// spawning N CPU-core background threads and cuts startup RAM from 50 MB to 15 MB.
const BM25_WRITER_HEAP_BYTES: usize = 15_000_000;

/// In-memory BM25 search index wrapping tantivy.
pub struct BM25Index {
    index: Index,
    #[allow(dead_code)]
    schema: Schema,
    content_field: Field,
    id_field: Field,
    writer: Arc<Mutex<IndexWriter>>,
    reader: IndexReader,
    dirty: AtomicBool,
    pending_writes: AtomicUsize,
}

impl BM25Index {
    /// Create an empty BM25 index in memory.
    pub fn new() -> Result<Self> {
        let mut schema_builder = Schema::builder();
        let id_field = schema_builder.add_text_field("id", STRING | STORED);
        // Only index `content` without STORED: searches only retrieve `id` and
        // load full records from SQLite, eliminating duplicate body text in RAM.
        let content_field = schema_builder.add_text_field("content", TEXT);
        let schema = schema_builder.build();

        let index = Index::create_in_ram(schema.clone());
        let writer = Arc::new(Mutex::new(
            index
                .writer_with_num_threads(1, BM25_WRITER_HEAP_BYTES)
                .context("failed to create tantivy writer")?,
        ));
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .context("failed to create tantivy reader")?;

        Ok(Self {
            index,
            schema,
            content_field,
            id_field,
            writer,
            reader,
            dirty: AtomicBool::new(false),
            pending_writes: AtomicUsize::new(0),
        })
    }

    /// Build index from existing records. Faster than inserting one by one.
    pub fn from_records(records: &[(String, String)]) -> Result<Self> {
        let this = Self::new()?;
        if records.is_empty() {
            return Ok(this);
        }

        let mut writer = this.writer.lock();
        for (id, content) in records {
            writer.add_document(
                doc!(this.id_field => id.clone(), this.content_field => content.clone()),
            )?;
        }
        writer.commit()?;
        drop(writer);
        this.reader
            .reload()
            .context("failed to reload tantivy reader")?;
        Ok(this)
    }

    /// Add a single document to the index without forcing an immediate segment commit.
    pub fn insert(&self, id: &str, content: &str) -> Result<()> {
        let mut writer = self.writer.lock();
        writer.add_document(
            doc!(self.id_field => id.to_string(), self.content_field => content.to_string()),
        )?;
        self.dirty.store(true, Ordering::Release);
        let pending = self.pending_writes.fetch_add(1, Ordering::AcqRel) + 1;
        if pending >= BM25_AUTO_COMMIT_THRESHOLD {
            writer.commit()?;
            self.pending_writes.store(0, Ordering::Release);
            self.dirty.store(false, Ordering::Release);
            drop(writer);
            self.reader
                .reload()
                .context("failed to reload tantivy reader")?;
        }
        Ok(())
    }

    /// Remove a document from the index by id without forcing an immediate segment commit.
    pub fn delete(&self, id: &str) -> Result<()> {
        let mut writer = self.writer.lock();
        let term = tantivy::Term::from_field_text(self.id_field, id);
        writer.delete_term(term);
        self.dirty.store(true, Ordering::Release);
        let pending = self.pending_writes.fetch_add(1, Ordering::AcqRel) + 1;
        if pending >= BM25_AUTO_COMMIT_THRESHOLD {
            writer.commit()?;
            self.pending_writes.store(0, Ordering::Release);
            self.dirty.store(false, Ordering::Release);
            drop(writer);
            self.reader
                .reload()
                .context("failed to reload tantivy reader")?;
        }
        Ok(())
    }

    /// Flush any pending buffered inserts/deletes and reload the reader.
    pub fn commit(&self) -> Result<()> {
        if !self.dirty.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut writer = self.writer.lock();
        if !self.dirty.load(Ordering::Acquire) {
            return Ok(());
        }
        writer.commit()?;
        self.pending_writes.store(0, Ordering::Release);
        self.dirty.store(false, Ordering::Release);
        drop(writer);
        self.reader
            .reload()
            .context("failed to reload tantivy reader")?;
        Ok(())
    }

    /// Search for the top_k documents matching the query.
    /// Returns a list of ids in descending relevance order.
    pub fn search(&self, query: &str, top_k: usize) -> Result<Vec<String>> {
        if self.dirty.load(Ordering::Acquire) {
            self.commit()?;
        }
        let searcher = self.reader.searcher();
        let query_parser = QueryParser::for_index(&self.index, vec![self.content_field]);
        let query = query_parser
            .parse_query(query)
            .context("failed to parse tantivy query")?;

        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(top_k))
            .context("tantivy search failed")?;

        let mut ids = Vec::with_capacity(top_docs.len());
        for (_score, doc_address) in top_docs {
            let doc: TantivyDocument = searcher.doc(doc_address)?;
            let id_field_val = doc
                .get_first(self.id_field)
                .and_then(|v| v.as_str())
                .unwrap_or("");
            ids.push(id_field_val.to_string());
        }

        Ok(ids)
    }

    /// Rebuild index from disk (SQLite) on startup.
    /// `root_dir` is for tantivy's mmap directory — unused since we use in-RAM index.
    pub fn rebuild(_dir: &Path, records: &[(String, String)]) -> Result<Self> {
        Self::from_records(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_inserts_and_deletes_flush_on_search_and_commit() {
        let index = BM25Index::new().unwrap();
        index.insert("doc-1", "rust async tokio runtime").unwrap();
        index.insert("doc-2", "python pandas dataframe").unwrap();
        assert!(index.dirty.load(Ordering::Acquire));

        let hits = index.search("tokio", 5).unwrap();
        assert_eq!(hits, vec!["doc-1".to_string()]);
        assert!(!index.dirty.load(Ordering::Acquire));

        // Verify content is indexed-only (not duplicated in Tantivy docstore).
        assert!(
            !index
                .schema
                .get_field_entry(index.content_field)
                .is_stored()
        );

        index.delete("doc-1").unwrap();
        assert!(index.dirty.load(Ordering::Acquire));
        index.commit().unwrap();
        assert!(!index.dirty.load(Ordering::Acquire));
        assert!(index.search("tokio", 5).unwrap().is_empty());
    }
}
