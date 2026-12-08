use anyhow::{Context, Result};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::memory::MemoryManager;
use crate::tools::{Tool, try_lock_memory};

pub struct ArchivalMemoryInsertTool {
    memory: Arc<Mutex<MemoryManager>>,
}

impl ArchivalMemoryInsertTool {
    pub fn new(memory: Arc<Mutex<MemoryManager>>) -> Self {
        Self { memory }
    }
}

#[async_trait]
impl Tool for ArchivalMemoryInsertTool {
    fn name(&self) -> &str {
        "archival_memory_insert"
    }

    fn description(&self) -> &str {
        "Store long-term knowledge in archival memory. Use for important facts too verbose \
         for core blocks or agverse.md. Prefer agverse.md for active project conventions."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "content": {
                    "type": "string",
                    "description": "The knowledge content to store"
                },
                "metadata": {
                    "type": "string",
                    "description": "Optional metadata (JSON string)"
                }
            },
            "required": ["content"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let content = args["content"].as_str().context("missing 'content'")?;
        let metadata = args["metadata"].as_str();

        let memory = match try_lock_memory(&self.memory) {
            Ok(m) => m,
            Err(busy_msg) => return Ok(busy_msg),
        };
        let id = memory.archival().insert(content, metadata)?;

        Ok(json!({
            "success": true,
            "id": id,
            "message": "Content stored in archival memory"
        })
        .to_string())
    }
}

pub struct ArchivalMemorySearchTool {
    memory: Arc<Mutex<MemoryManager>>,
}

impl ArchivalMemorySearchTool {
    pub fn new(memory: Arc<Mutex<MemoryManager>>) -> Self {
        Self { memory }
    }
}

#[async_trait]
impl Tool for ArchivalMemorySearchTool {
    fn name(&self) -> &str {
        "archival_memory_search"
    }

    fn description(&self) -> &str {
        "Search archival memory for long-term stored knowledge. \
         USE when: looking up distilled facts, old decisions, or knowledge promoted from recall. \
         For recent conversations use conversation_search instead."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query"
                },
                "top_k": {
                    "type": "integer",
                    "description": "Number of results (default 5)",
                    "default": 5
                }
            },
            "required": ["query"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let query = args["query"].as_str().context("missing 'query'")?;
        let top_k = args["top_k"].as_u64().unwrap_or(5) as usize;

        // Compute query embedding outside the MemoryManager lock when available.
        let model = {
            let memory = match try_lock_memory(&self.memory) {
                Ok(m) => m,
                Err(busy_msg) => return Ok(busy_msg),
            };
            memory.embedding_model().cloned()
        };
        let query_embedding = model.as_ref().and_then(|m| m.embed_single(query).ok());

        let memory = match try_lock_memory(&self.memory) {
            Ok(m) => m,
            Err(busy_msg) => return Ok(busy_msg),
        };
        let results = if top_k == 0 {
            Vec::new()
        } else if let Some(ref emb) = query_embedding {
            let candidate_k = top_k.saturating_mul(3).max(15);
            let vec_results = memory
                .archival()
                .search_by_vector(emb, query, candidate_k)
                .unwrap_or_default();
            let kw_results = memory
                .archival()
                .search_by_keyword(query, candidate_k)
                .unwrap_or_default();

            let mut by_id = std::collections::HashMap::new();
            let mut vec_ids = Vec::with_capacity(vec_results.len());
            for record in vec_results {
                vec_ids.push(record.id.clone());
                by_id.entry(record.id.clone()).or_insert(record);
            }
            let mut kw_ids = Vec::with_capacity(kw_results.len());
            for record in kw_results {
                kw_ids.push(record.id.clone());
                by_id.entry(record.id.clone()).or_insert(record);
            }

            let fused = crate::memory::rrf::fuse_normalized(&[vec_ids, kw_ids], 60);
            fused
                .into_iter()
                .take(top_k)
                .filter_map(|(id, _)| by_id.remove(&id))
                .collect()
        } else {
            memory.archival().search_by_keyword(query, top_k)?
        };

        let items: Vec<Value> = results
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "content": r.content,
                    "metadata": r.metadata,
                    "created_at": r.created_at
                })
            })
            .collect();

        Ok(json!({ "results": items }).to_string())
    }
}

pub struct ArchivalMemoryDeleteTool {
    memory: Arc<Mutex<MemoryManager>>,
}

impl ArchivalMemoryDeleteTool {
    pub fn new(memory: Arc<Mutex<MemoryManager>>) -> Self {
        Self { memory }
    }
}

#[async_trait]
impl Tool for ArchivalMemoryDeleteTool {
    fn name(&self) -> &str {
        "archival_memory_delete"
    }

    fn description(&self) -> &str {
        "Delete a record from archival memory by ID."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The record ID to delete"
                }
            },
            "required": ["id"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let id = args["id"].as_str().context("missing 'id'")?;

        let memory = match try_lock_memory(&self.memory) {
            Ok(m) => m,
            Err(busy_msg) => return Ok(busy_msg),
        };
        let deleted = memory.archival().delete(id)?;

        Ok(json!({
            "success": deleted,
            "message": if deleted { "Record deleted" } else { "Record not found" }
        })
        .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn archival_search_tool_works_with_and_without_embeddings() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("archival.db");
        let mm = Arc::new(Mutex::new(
            MemoryManager::without_embedding(db.to_str().unwrap(), 2000, None).unwrap(),
        ));
        let insert = ArchivalMemoryInsertTool::new(mm.clone());
        let search = ArchivalMemorySearchTool::new(mm);

        insert
            .execute(json!({ "content": "Rust workspace safety verification notes" }))
            .await
            .unwrap();
        let out = search
            .execute(json!({ "query": "workspace safety", "top_k": 5 }))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let results = parsed["results"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0]["content"]
            .as_str()
            .unwrap()
            .contains("workspace safety"));
    }
}
