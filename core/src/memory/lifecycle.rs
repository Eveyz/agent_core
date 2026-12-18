//! Periodic memory lifecycle — prune cold recall rows, promote high-value
//! records to archival storage, evict removed IDs from in-RAM indexes, and
//! run lightweight SQLite maintenance.

use anyhow::Result;

use super::MemoryManager;

#[derive(Debug, Clone, Default)]
pub struct LifecycleReport {
    pub pruned: usize,
    pub promoted: usize,
}

impl MemoryManager {
    /// Run proactive forgetting, archival promotion, index eviction, and SQLite maintenance.
    pub fn run_lifecycle(&self) -> Result<LifecycleReport> {
        let pruned_ids = self
            .recall()
            .prune_cold_memories_returning_ids(0.08, 0.35, 200)?;
        let promoted_ids =
            self.recall()
                .promote_to_archival_returning_ids(self.archival(), 0.85, 50)?;

        let pruned = pruned_ids.len();
        let promoted = promoted_ids.len();

        if !pruned_ids.is_empty() || !promoted_ids.is_empty() {
            let mut evicted = pruned_ids;
            evicted.extend(promoted_ids);
            self.evict_ids(&evicted);
        }

        if let Err(e) = self.recall().storage().maintain() {
            tracing::warn!(error = %e, "SQLite maintenance skipped during memory lifecycle");
        }
        Ok(LifecycleReport { pruned, promoted })
    }
}
