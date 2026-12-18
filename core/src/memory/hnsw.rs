//! HNSW approximate nearest neighbor index (powered by instant-distance).
//!
//! Uses inner-product distance on normalized embeddings for approximate
//! cosine-similarity nearest-neighbor search.
//!
//! Supports lock-free background graph rebuilds (`build_graph` + `swap_rebuilt_graph`)
//! and instant tombstoning (`mark_deleted`) so deleted SQLite rows never pollute
//! search results between rebuilds.

use anyhow::Result;
use instant_distance::{Builder, HnswMap, Search};
use std::collections::HashSet;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use super::embedding::cosine_similarity;

/// A normalized embedding vector for HNSW.
#[derive(Clone)]
pub struct NormalizedEmbedding(Vec<f32>);

impl instant_distance::Point for NormalizedEmbedding {
    fn distance(&self, other: &Self) -> f32 {
        let dot: f32 = self.0.iter().zip(&other.0).map(|(a, b)| a * b).sum();
        1.0 - dot.clamp(-1.0, 1.0)
    }
}

/// Pre-built immutable HNSW graph ready to swap into [`HNSWIndex`] atomically.
pub struct BuiltHnswGraph {
    map: HnswMap<NormalizedEmbedding, String>,
    included_ids: HashSet<String>,
}

/// In-memory HNSW vector search index.
pub struct HNSWIndex {
    map: RwLock<HnswMap<NormalizedEmbedding, String>>,
    /// Fallback records for brute-force search (records added after index build).
    /// Folded into `map` on rebuild.
    fallback: RwLock<Vec<(String, Vec<f32>)>>,
    /// Deleted IDs masked out of the immutable HNSW graph until the next rebuild.
    tombstones: RwLock<HashSet<String>>,
    /// Fast-path flag indicating whether `tombstones` is non-empty.
    has_tombstones: AtomicBool,
    /// Guard preventing concurrent background rebuilds.
    rebuilding: AtomicBool,
}

impl Default for HNSWIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl HNSWIndex {
    /// Build an HNSW index from a list of (id, embedding) pairs.
    /// Embeddings should already be normalized.
    pub fn from_records(records: Vec<(String, Vec<f32>)>) -> Result<Self> {
        let built = Self::build_graph(records);
        Ok(Self {
            map: RwLock::new(built.map),
            fallback: RwLock::new(Vec::new()),
            tombstones: RwLock::new(HashSet::new()),
            has_tombstones: AtomicBool::new(false),
            rebuilding: AtomicBool::new(false),
        })
    }

    /// Create an empty HNSW index.
    pub fn new() -> Self {
        let builder = Builder::default().ef_search(150);
        let map = builder.build::<NormalizedEmbedding, String>(Vec::new(), Vec::new());

        Self {
            map: RwLock::new(map),
            fallback: RwLock::new(Vec::new()),
            tombstones: RwLock::new(HashSet::new()),
            has_tombstones: AtomicBool::new(false),
            rebuilding: AtomicBool::new(false),
        }
    }

    /// Construct a new HNSW graph completely lock-free (safe to run on a
    /// background worker thread without holding `MemoryManager` or `HNSWIndex` locks).
    pub fn build_graph(records: Vec<(String, Vec<f32>)>) -> BuiltHnswGraph {
        let mut included_ids = HashSet::with_capacity(records.len());
        let mut points = Vec::with_capacity(records.len());
        let mut values = Vec::with_capacity(records.len());
        for (id, emb) in records {
            included_ids.insert(id.clone());
            points.push(NormalizedEmbedding(normalize_embedding(&emb)));
            values.push(id);
        }
        let builder = Builder::default().ef_search(150);
        let map = builder.build(points, values);
        BuiltHnswGraph { map, included_ids }
    }

    /// Atomically install a pre-built HNSW graph while preserving any fallback
    /// vectors inserted concurrently after the snapshot was loaded.
    pub fn swap_rebuilt_graph(&self, built: BuiltHnswGraph) {
        *self.map.write().expect("HNSW map lock poisoned") = built.map;
        {
            let mut fb = self.fallback.write().expect("HNSW fallback lock poisoned");
            fb.retain(|(id, _)| !built.included_ids.contains(id));
        }
        {
            let mut dead = self
                .tombstones
                .write()
                .expect("HNSW tombstone lock poisoned");
            // Keep tombstones only for IDs that might still be present in the rebuilt snapshot
            // if a delete raced after the SQLite read.
            dead.retain(|id| built.included_ids.contains(id));
            self.has_tombstones
                .store(!dead.is_empty(), Ordering::Release);
        }
    }

    /// Try to claim the rebuild slot so only one background rebuild runs at a time.
    pub fn try_begin_rebuild(&self) -> bool {
        self.rebuilding
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Release the rebuild slot.
    pub fn finish_rebuild(&self) {
        self.rebuilding.store(false, Ordering::Release);
    }

    /// Append a new record to the fallback list (since HnswMap is immutable).
    /// Records in the fallback are searched via brute-force cosine.
    pub fn add_fallback(&self, id: String, embedding: Vec<f32>) {
        if self.has_tombstones.load(Ordering::Acquire) {
            let mut dead = self
                .tombstones
                .write()
                .expect("HNSW tombstone lock poisoned");
            if dead.remove(&id) {
                self.has_tombstones
                    .store(!dead.is_empty(), Ordering::Release);
            }
        }
        let mut fb = self.fallback.write().expect("HNSW fallback lock poisoned");
        fb.push((id, embedding));
    }

    /// Remove an entry with the given id from the fallback list AND mask it out
    /// of the immutable HNSW graph immediately.
    pub fn remove_fallback(&self, id: &str) {
        {
            let mut fb = self.fallback.write().expect("HNSW fallback lock poisoned");
            fb.retain(|(entry_id, _)| entry_id != id);
        }
        let mut dead = self
            .tombstones
            .write()
            .expect("HNSW tombstone lock poisoned");
        dead.insert(id.to_string());
        self.has_tombstones.store(true, Ordering::Release);
    }

    /// Batch-tombstone deleted IDs from both fallback pool and immutable graph.
    pub fn remove_ids(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
        {
            let mut fb = self.fallback.write().expect("HNSW fallback lock poisoned");
            fb.retain(|(entry_id, _)| !id_set.contains(entry_id.as_str()));
        }
        let mut dead = self
            .tombstones
            .write()
            .expect("HNSW tombstone lock poisoned");
        for id in ids {
            dead.insert(id.clone());
        }
        self.has_tombstones.store(true, Ordering::Release);
    }

    /// Number of entries in the fallback list.
    pub fn fallback_count(&self) -> usize {
        self.fallback
            .read()
            .expect("HNSW fallback lock poisoned")
            .len()
    }

    /// Number of tombstoned entries pending cleanup on next rebuild.
    pub fn tombstone_count(&self) -> usize {
        if !self.has_tombstones.load(Ordering::Acquire) {
            return 0;
        }
        self.tombstones
            .read()
            .expect("HNSW tombstone lock poisoned")
            .len()
    }

    /// Atomically rebuild the immutable HNSW graph from fresh normalized `(id, embedding)`
    /// records and clear the brute-force fallback pool.
    pub fn rebuild_in_place(&self, records: Vec<(String, Vec<f32>)>) {
        let built = Self::build_graph(records);
        *self.map.write().expect("HNSW map lock poisoned") = built.map;
        self.fallback
            .write()
            .expect("HNSW fallback lock poisoned")
            .clear();
        self.tombstones
            .write()
            .expect("HNSW tombstone lock poisoned")
            .clear();
        self.has_tombstones.store(false, Ordering::Release);
    }

    /// Search for the top_k nearest neighbors to the query embedding.
    /// Merges HNSW results with brute-force fallback results by distance before truncation,
    /// filtering out any tombstoned IDs.
    pub fn search(&self, query: &[f32], top_k: usize) -> Vec<String> {
        if top_k == 0 {
            return Vec::new();
        }
        let query_norm = normalize_embedding(query);
        let query_point = NormalizedEmbedding(query_norm.clone());

        let mut scored: Vec<(f32, String)> = Vec::new();

        // Search HNSW index
        {
            let map = self.map.read().expect("HNSW lock poisoned");
            if map.iter().next().is_some() {
                let mut search = Search::default();
                let results = map.search(&query_point, &mut search);
                scored.extend(results.map(|item| (item.distance, item.value.clone())));
            }
        }

        // Brute-force search fallback records (same cosine distance metric: 1.0 - dot)
        {
            let fb = self.fallback.read().expect("HNSW fallback lock poisoned");
            for (id, emb) in fb.iter() {
                let sim = cosine_similarity(&query_norm, emb).clamp(-1.0, 1.0);
                let distance = 1.0 - sim;
                scored.push((distance, id.clone()));
            }
        }

        scored.sort_by(|a, b| a.0.total_cmp(&b.0));

        let tombstones_guard = self.has_tombstones.load(Ordering::Acquire).then(|| {
            self.tombstones
                .read()
                .expect("HNSW tombstone lock poisoned")
        });

        let mut seen = HashSet::with_capacity(scored.len());
        let mut ids = Vec::with_capacity(top_k.min(scored.len()));
        for (_, id) in scored {
            if let Some(ref dead) = tombstones_guard
                && dead.contains(&id)
            {
                continue;
            }
            if seen.insert(id.clone()) {
                ids.push(id);
                if ids.len() >= top_k {
                    break;
                }
            }
        }
        ids
    }
}

/// Normalize a raw embedding vector to unit length for HNSW.
pub fn normalize_embedding(embedding: &[f32]) -> Vec<f32> {
    let norm: f32 = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        embedding.iter().map(|x| x / norm).collect()
    } else {
        embedding.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_search() {
        let index = HNSWIndex::new();
        let results = index.search(&[1.0f32; 4], 5);
        assert!(results.is_empty());
    }

    #[test]
    fn rebuild_in_place_folds_fallback_and_clears_pool() {
        let index = HNSWIndex::new();
        index.add_fallback("a".into(), normalize_embedding(&[1.0, 0.0, 0.0, 0.0]));
        index.add_fallback("b".into(), normalize_embedding(&[0.0, 1.0, 0.0, 0.0]));
        assert_eq!(index.fallback_count(), 2);

        index.rebuild_in_place(vec![
            ("a".into(), vec![1.0, 0.0, 0.0, 0.0]),
            ("b".into(), vec![0.0, 1.0, 0.0, 0.0]),
        ]);
        assert_eq!(index.fallback_count(), 0);
        let top = index.search(&[0.95, 0.05, 0.0, 0.0], 1);
        assert_eq!(top, vec!["a".to_string()]);
    }

    #[test]
    fn tombstones_immediately_hide_deleted_graph_nodes_until_rebuild() {
        let records = vec![
            ("a".into(), vec![1.0, 0.0, 0.0, 0.0]),
            ("b".into(), vec![0.0, 1.0, 0.0, 0.0]),
        ];
        let index = HNSWIndex::from_records(records).unwrap();
        assert_eq!(
            index.search(&[1.0, 0.0, 0.0, 0.0], 1),
            vec!["a".to_string()]
        );

        index.remove_ids(&["a".to_string()]);
        let results = index.search(&[1.0, 0.0, 0.0, 0.0], 2);
        assert!(!results.contains(&"a".to_string()));
        assert_eq!(results, vec!["b".to_string()]);

        let built = HNSWIndex::build_graph(vec![("b".into(), vec![0.0, 1.0, 0.0, 0.0])]);
        index.swap_rebuilt_graph(built);
        assert_eq!(index.tombstone_count(), 0);
    }

    #[test]
    fn test_search_returns_nearest() {
        let records = vec![
            ("a".into(), vec![1.0, 0.0, 0.0, 0.0]),
            ("b".into(), vec![0.0, 1.0, 0.0, 0.0]),
            ("c".into(), vec![0.0, 0.0, 1.0, 0.0]),
        ];
        let index = HNSWIndex::from_records(records).unwrap();

        let query = vec![1.0, 0.0, 0.0, 0.0];
        let results = index.search(&query, 3);
        assert_eq!(results[0], "a");
    }

    #[test]
    fn test_fallback_search() {
        let records = vec![("a".into(), vec![1.0, 0.0, 0.0, 0.0])];
        let index = HNSWIndex::from_records(records).unwrap();

        // Add new record via fallback
        index.add_fallback("b".into(), vec![0.0, 1.0, 0.0, 0.0]);

        let query = vec![0.0, 1.0, 0.0, 0.0];
        let results = index.search(&query, 2);
        assert!(results.contains(&"b".to_string()));
    }

    #[test]
    fn test_normalize_embedding() {
        let raw = vec![3.0, 4.0]; // norm = 5
        let normalized = normalize_embedding(&raw);
        assert!((normalized[0] - 0.6).abs() < 0.001);
        assert!((normalized[1] - 0.8).abs() < 0.001);
    }

    #[test]
    fn test_normalize_zero_vector() {
        let raw = vec![0.0; 10];
        let normalized = normalize_embedding(&raw);
        assert_eq!(normalized, raw);
    }

    #[test]
    fn test_search_returns_newly_inserted_fallback_past_160_initial_vectors() {
        let mut initial = Vec::with_capacity(180);
        for i in 0..180 {
            let angle = (i as f32) * 0.01;
            initial.push((
                format!("init-{i}"),
                normalize_embedding(&[0.0, 1.0, angle.cos(), angle.sin()]),
            ));
        }
        let index = HNSWIndex::from_records(initial).unwrap();

        let target = vec![1.0, 0.0, 0.0, 0.0];
        index.add_fallback("fresh-runtime-memory".to_string(), target.clone());

        let results = index.search(&target, 5);
        assert_eq!(
            results.first().map(String::as_str),
            Some("fresh-runtime-memory"),
            "fallback vector must be ranked by distance ahead of distant initial graph results: {results:?}"
        );
    }
}
