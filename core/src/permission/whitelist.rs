//! Whitelist manager — precompiled matching, monotonic expiry fast-path,
//! deduplicated reload, and schema-correct TOML persistence (global & project-local).

use anyhow::Result;
use chrono::Utc;
use std::path::Path;
use std::time::{Duration, Instant};

use super::compiled::CompiledPattern;
use super::shell_ast::{CommandAnalysis, shell_pattern_allows_safely_with_analysis};
use super::types::{ApprovalScope, DangerLevel, ToolPermissionPattern, WhitelistEntry};

/// Lightweight match summary returned by hot-path whitelist queries (zero deep clone).
#[derive(Debug, Clone)]
pub struct WhitelistHit {
    pub tool_pattern: String,
    pub scope: ApprovalScope,
    pub use_count: u64,
}

#[derive(Debug, Clone)]
struct CompiledEntry {
    entry: WhitelistEntry,
    compiled: CompiledPattern,
    /// Monotonic expiry instant for `ApprovalScope::Duration` entries (`None` = never expires).
    monotonic_expires: Option<Instant>,
}

impl CompiledEntry {
    fn from_entry(entry: WhitelistEntry) -> Self {
        let compiled = CompiledPattern::compile(&entry.pattern);
        let monotonic_expires = entry.expires.map(|exp| {
            let remaining = (exp - Utc::now()).to_std().unwrap_or(Duration::ZERO);
            Instant::now() + remaining
        });
        Self {
            entry,
            compiled,
            monotonic_expires,
        }
    }
}

/// Manages the whitelist: add, query, expire, persist.
#[derive(Clone)]
pub struct WhitelistManager {
    /// Compiled entries (session, once, timed, project, persistent)
    entries: Vec<CompiledEntry>,
    /// Earliest monotonic expiry across all timed entries. When `None` (common case),
    /// hot-path queries skip all clock syscalls and expiry scans completely!
    earliest_expiry: Option<Instant>,
    /// Path to config.toml for global persistence
    config_path: Option<String>,
}

impl WhitelistManager {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            earliest_expiry: None,
            config_path: None,
        }
    }

    /// Set config path for global persistence operations.
    pub fn with_config_path(mut self, path: &str) -> Self {
        self.config_path = Some(path.to_string());
        self
    }

    pub fn set_config_path(&mut self, path: Option<String>) {
        self.config_path = path;
    }

    pub fn config_path(&self) -> Option<&str> {
        self.config_path.as_deref()
    }

    /// Replace persistent entries loaded from `config.toml` while preserving
    /// runtime Session / Once / Duration / Project entries.
    ///
    /// Unlike the legacy `.extend()` implementation, calling this repeatedly
    /// never duplicates entries or bloats memory.
    pub fn load_persistent(&mut self, entries: Vec<WhitelistEntry>) {
        self.entries
            .retain(|ce| !matches!(ce.entry.scope, ApprovalScope::Persistent));
        let total = entries.len();
        let mut expired = 0usize;
        for mut e in entries {
            if !e.is_valid() {
                expired += 1;
                continue;
            }
            e.scope = ApprovalScope::Persistent;
            self.push_dedup(e);
        }
        if expired > 0 {
            tracing::warn!(expired_count = expired, total, "pruned expired whitelist entries");
        }
        self.recompute_earliest_expiry();
    }

    /// Replace project-local entries loaded from `<workspace>/.agverse/permissions.local.toml`.
    pub fn load_project(&mut self, entries: Vec<WhitelistEntry>) {
        self.entries
            .retain(|ce| !matches!(ce.entry.scope, ApprovalScope::Project));
        for mut e in entries {
            if !e.is_valid() {
                continue;
            }
            e.scope = ApprovalScope::Project;
            self.push_dedup(e);
        }
        self.recompute_earliest_expiry();
    }

    fn push_dedup(&mut self, entry: WhitelistEntry) {
        self.entries.retain(|existing| {
            !(patterns_equal(&existing.entry.pattern, &entry.pattern)
                && existing.entry.scope == entry.scope)
        });
        let ce = CompiledEntry::from_entry(entry);
        if let Some(exp) = ce.monotonic_expires {
            self.earliest_expiry = Some(match self.earliest_expiry {
                Some(cur) => cur.min(exp),
                None => exp,
            });
        }
        self.entries.push(ce);
    }

    /// Add a new whitelist entry.
    pub fn add(&mut self, entry: WhitelistEntry) {
        self.push_dedup(entry);
    }

    /// Query whitelist for a matching entry. Returns `Some(entry)` (cloned) if found.
    pub fn query(
        &mut self,
        tool_name: &str,
        command: Option<&str>,
        path: Option<&str>,
        host: Option<&str>,
    ) -> Option<WhitelistEntry> {
        let path_slice: &[&str] = path.as_ref().map_or(&[][..], std::slice::from_ref);
        self.query_scoped(
            tool_name,
            command,
            path_slice,
            host,
            DangerLevel::ReadOnly,
        )
    }

    pub fn query_scoped(
        &mut self,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
    ) -> Option<WhitelistEntry> {
        let analysis = if crate::runtime::platform_shell::is_shell_tool(tool_name) {
            command.map(|c| super::shell_ast::analyze_shell_command(c, &[], &[]))
        } else {
            None
        };
        let idx = self.find_match_index(tool_name, command, paths, host, danger, analysis.as_ref())?;
        self.entries[idx].entry.touch();
        if matches!(self.entries[idx].entry.scope, ApprovalScope::Once) {
            let ce = self.entries.remove(idx);
            self.recompute_earliest_expiry();
            Some(ce.entry)
        } else {
            Some(self.entries[idx].entry.clone())
        }
    }

    /// Hot-path zero-clone whitelist query reusing a precomputed `CommandAnalysis`.
    #[inline]
    pub fn query_fast(
        &mut self,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
        shell_analysis: Option<&CommandAnalysis>,
        need_hit_metadata: bool,
    ) -> Option<Option<WhitelistHit>> {
        if self.entries.is_empty() {
            return None;
        }
        let idx = self.find_match_index(tool_name, command, paths, host, danger, shell_analysis)?;
        self.entries[idx].entry.use_count += 1;
        let is_once = matches!(self.entries[idx].entry.scope, ApprovalScope::Once);
        let hit = if need_hit_metadata {
            Some(WhitelistHit {
                tool_pattern: self.entries[idx].entry.pattern.tool_pattern.clone(),
                scope: self.entries[idx].entry.scope.clone(),
                use_count: self.entries[idx].entry.use_count,
            })
        } else {
            None
        };
        if is_once {
            self.entries.remove(idx);
            self.recompute_earliest_expiry();
        }
        Some(hit)
    }

    #[inline]
    fn find_match_index(
        &mut self,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
        shell_analysis: Option<&CommandAnalysis>,
    ) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        // Fast expiry guard: skip all clock reads and scans when no timed entries exist.
        if let Some(earliest) = self.earliest_expiry
            && Instant::now() >= earliest
        {
            self.purge_expired();
            if self.entries.is_empty() {
                return None;
            }
        }

        let is_shell = crate::runtime::platform_shell::is_shell_tool(tool_name);

        self.entries.iter().position(|ce| {
            if !ce
                .compiled
                .matches_invocation(tool_name, command, paths, host, danger)
            {
                return false;
            }
            if is_shell {
                if let Some(ref cmds) = ce.entry.pattern.commands {
                    let Some(raw_cmd) = command else {
                        return false;
                    };
                    if let Some(analysis) = shell_analysis {
                        return shell_pattern_allows_safely_with_analysis(
                            cmds,
                            ce.entry.pattern.max_danger,
                            raw_cmd,
                            danger,
                            analysis,
                        );
                    }
                    let fallback = super::shell_ast::analyze_shell_command(raw_cmd, &[], &[]);
                    return shell_pattern_allows_safely_with_analysis(
                        cmds,
                        ce.entry.pattern.max_danger,
                        raw_cmd,
                        danger,
                        &fallback,
                    );
                }
            }
            true
        })
    }

    /// Remove expired timed entries using monotonic clock.
    pub fn purge_expired(&mut self) {
        let now = Instant::now();
        self.entries.retain(|ce| match ce.monotonic_expires {
            Some(exp) => now < exp,
            None => true,
        });
        self.recompute_earliest_expiry();
    }

    fn recompute_earliest_expiry(&mut self) {
        self.earliest_expiry = self
            .entries
            .iter()
            .filter_map(|ce| ce.monotonic_expires)
            .min();
    }

    /// Remove a whitelist entry by its tool pattern.
    pub fn remove(&mut self, tool_pattern: &str) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|ce| ce.entry.pattern.tool_pattern != tool_pattern);
        self.recompute_earliest_expiry();
        before - self.entries.len()
    }

    /// Remove a specific whitelist entry by exact pattern + scope.
    pub fn remove_exact(&mut self, pattern: &ToolPermissionPattern, scope: &ApprovalScope) -> bool {
        let before = self.entries.len();
        self.entries.retain(|ce| {
            !(patterns_equal(&ce.entry.pattern, pattern) && &ce.entry.scope == scope)
        });
        self.recompute_earliest_expiry();
        self.entries.len() < before
    }

    /// Clear only session-scoped and timed runtime entries (keep persistent/project).
    pub fn clear_session(&mut self) {
        self.entries.retain(|ce| {
            matches!(
                ce.entry.scope,
                ApprovalScope::Persistent | ApprovalScope::Project
            )
        });
        self.recompute_earliest_expiry();
    }

    /// List all active entries (materialized slice copy for UI/config display).
    pub fn list(&self) -> Vec<WhitelistEntry> {
        self.entries.iter().map(|ce| ce.entry.clone()).collect()
    }

    /// Get entries suitable for global persistence (`Persistent` scope only).
    pub fn persistent_entries(&self) -> Vec<&WhitelistEntry> {
        self.entries
            .iter()
            .filter(|ce| matches!(ce.entry.scope, ApprovalScope::Persistent))
            .map(|ce| &ce.entry)
            .collect()
    }

    /// Get entries suitable for project-local persistence (`Project` scope only).
    pub fn project_entries(&self) -> Vec<&WhitelistEntry> {
        self.entries
            .iter()
            .filter(|ce| matches!(ce.entry.scope, ApprovalScope::Project))
            .map(|ce| &ce.entry)
            .collect()
    }

    /// Persist `Persistent` entries to `config.toml` using `toml_edit` with exact
    /// serde-compatible nested `[pattern]` schema so `Config::load` round-trips cleanly.
    pub fn persist_to_config(&self) -> Result<()> {
        let Some(ref config_path) = self.config_path else {
            return Ok(());
        };
        let persistent: Vec<WhitelistEntry> = self
            .entries
            .iter()
            .filter(|ce| matches!(ce.entry.scope, ApprovalScope::Persistent) && ce.entry.is_valid())
            .map(|ce| ce.entry.clone())
            .collect();
        persist_whitelist_to_toml(Path::new(config_path), &persistent)
    }

    /// Clear all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.earliest_expiry = None;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Build a `toml_edit::Table` matching `ToolPermissionPattern`'s serde schema.
pub(crate) fn pattern_to_toml_table(pattern: &ToolPermissionPattern) -> toml_edit::Table {
    use toml_edit::{Array, Item, Table, value};
    let mut pt = Table::new();
    pt.insert("tool_pattern", value(pattern.tool_pattern.as_str()));
    if let Some(ref cmds) = pattern.commands {
        let mut arr = Array::new();
        for cmd in cmds {
            arr.push(cmd.as_str());
        }
        pt.insert("commands", Item::Value(arr.into()));
    }
    if let Some(ref paths) = pattern.paths {
        let mut arr = Array::new();
        for p in paths {
            arr.push(p.as_str());
        }
        pt.insert("paths", Item::Value(arr.into()));
    }
    if let Some(ref hosts) = pattern.hosts {
        let mut arr = Array::new();
        for h in hosts {
            arr.push(h.as_str());
        }
        pt.insert("hosts", Item::Value(arr.into()));
    }
    if let Some(max_danger) = pattern.max_danger {
        // Serde uses lowercase (`#[serde(rename_all = "lowercase")]`).
        pt.insert("max_danger", value(max_danger.as_str()));
    }
    pt
}

/// Build a `toml_edit::Table` matching `WhitelistEntry`'s exact serde schema.
fn whitelist_entry_to_toml_table(entry: &WhitelistEntry) -> toml_edit::Table {
    use toml_edit::{Item, Table, value};
    let mut tbl = Table::new();
    let scope_str = match &entry.scope {
        ApprovalScope::Once => "once".to_string(),
        ApprovalScope::Session => "session".to_string(),
        ApprovalScope::Duration(d) => d.clone(),
        ApprovalScope::Task(id) => format!("task:{id}"),
        ApprovalScope::Project => "project".to_string(),
        ApprovalScope::Persistent => "persistent".to_string(),
    };
    tbl.insert("scope", value(scope_str));
    tbl.insert("created_at", value(entry.created_at.to_rfc3339()));
    tbl.insert("use_count", value(entry.use_count as i64));
    if let Some(last_used) = entry.last_used {
        tbl.insert("last_used", value(last_used.to_rfc3339()));
    }
    if let Some(expires) = entry.expires {
        tbl.insert("expires", value(expires.to_rfc3339()));
    }
    tbl.insert("pattern", Item::Table(pattern_to_toml_table(&entry.pattern)));
    tbl
}

/// Persist `[[permissions.whitelist]]` entries into a TOML file (`config.toml`
/// or `.agverse/permissions.local.toml`) while preserving unrelated comments & keys.
pub fn persist_whitelist_to_toml(path: &Path, entries: &[WhitelistEntry]) -> Result<()> {
    use toml_edit::{ArrayOfTables, DocumentMut, Entry, Item, Table};

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let content = if path.exists() {
        std::fs::read_to_string(path)?
    } else {
        String::new()
    };
    let mut doc = content
        .parse::<DocumentMut>()
        .map_err(|e| anyhow::anyhow!("failed to parse TOML at {}: {e}", path.display()))?;

    let mut whitelist_arr = ArrayOfTables::new();
    for entry in entries {
        whitelist_arr.push(whitelist_entry_to_toml_table(entry));
    }

    match doc.entry("permissions") {
        Entry::Occupied(mut o) => {
            let perm_table = o
                .get_mut()
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("[permissions] is not a table"))?;
            if entries.is_empty() {
                perm_table.remove("whitelist");
            } else {
                perm_table.insert("whitelist", Item::ArrayOfTables(whitelist_arr));
            }
        }
        Entry::Vacant(v) => {
            let mut perm_table = Table::new();
            if !entries.is_empty() {
                perm_table.insert("whitelist", Item::ArrayOfTables(whitelist_arr));
            }
            v.insert(Item::Table(perm_table));
        }
    }

    atomic_write_string(path, &doc.to_string())
}

/// Persist `[[permissions.blacklist]]` entries into a TOML file.
pub fn persist_blacklist_to_toml(path: &Path, patterns: &[ToolPermissionPattern]) -> Result<()> {
    use toml_edit::{ArrayOfTables, DocumentMut, Entry, Item, Table};

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let content = if path.exists() {
        std::fs::read_to_string(path)?
    } else {
        String::new()
    };
    let mut doc = content
        .parse::<DocumentMut>()
        .map_err(|e| anyhow::anyhow!("failed to parse TOML at {}: {e}", path.display()))?;

    let mut arr = ArrayOfTables::new();
    for pat in patterns {
        arr.push(pattern_to_toml_table(pat));
    }

    match doc.entry("permissions") {
        Entry::Occupied(mut o) => {
            let perm_table = o
                .get_mut()
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("[permissions] is not a table"))?;
            if patterns.is_empty() {
                perm_table.remove("blacklist");
            } else {
                perm_table.insert("blacklist", Item::ArrayOfTables(arr));
            }
        }
        Entry::Vacant(v) => {
            let mut perm_table = Table::new();
            if !patterns.is_empty() {
                perm_table.insert("blacklist", Item::ArrayOfTables(arr));
            }
            v.insert(Item::Table(perm_table));
        }
    }

    atomic_write_string(path, &doc.to_string())
}

/// Project-local permission overlay file: `<workspace>/.agverse/permissions.local.toml`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ProjectPermissionsFile {
    #[serde(default)]
    pub permissions: ProjectPermissionsSection,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ProjectPermissionsSection {
    #[serde(default)]
    pub whitelist: Vec<WhitelistEntry>,
    #[serde(default)]
    pub blacklist: Vec<ToolPermissionPattern>,
}

pub fn project_permissions_path(workspace_dir: &Path) -> std::path::PathBuf {
    workspace_dir
        .join(".agverse")
        .join("permissions.local.toml")
}

pub fn load_project_permissions(workspace_dir: &Path) -> ProjectPermissionsSection {
    let path = project_permissions_path(workspace_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return ProjectPermissionsSection::default();
    };
    toml::from_str::<ProjectPermissionsFile>(&raw)
        .map(|f| f.permissions)
        .unwrap_or_default()
}

fn atomic_write_string(path: &Path, content: &str) -> Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, content)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub(crate) fn patterns_equal(a: &ToolPermissionPattern, b: &ToolPermissionPattern) -> bool {
    a.tool_pattern == b.tool_pattern
        && a.commands == b.commands
        && a.paths == b.paths
        && a.hosts == b.hosts
        && a.max_danger == b.max_danger
}

impl Default for WhitelistManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{PermissionConfig, ToolPermissionPattern};

    #[test]
    fn test_add_and_query() {
        let mut wl = WhitelistManager::new();
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("git_*"),
            ApprovalScope::Session,
        ));
        assert!(wl.query("git_status", None, None, None).is_some());
        assert!(wl.query("git_commit", None, None, None).is_some());
        assert!(wl.query("shell", None, None, None).is_none());
    }

    #[test]
    fn test_command_filter() {
        let mut wl = WhitelistManager::new();
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("shell").with_commands(vec!["git".into(), "npm".into()]),
            ApprovalScope::Persistent,
        ));
        assert!(wl.query("shell", Some("git status"), None, None).is_some());
        assert!(wl.query("shell", Some("npm test"), None, None).is_some());
        assert!(wl.query("shell", Some("rm -rf /"), None, None).is_none());
    }

    #[test]
    fn test_purge_once_entries() {
        let mut wl = WhitelistManager::new();
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("shell"),
            ApprovalScope::Once,
        ));
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("read_file"),
            ApprovalScope::Session,
        ));
        assert_eq!(wl.len(), 2);
        wl.query("shell", None, None, None);
        assert_eq!(wl.len(), 1);
        wl.purge_expired();
        assert_eq!(wl.len(), 1);
    }

    #[test]
    fn test_remove_entry() {
        let mut wl = WhitelistManager::new();
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("grep"),
            ApprovalScope::Session,
        ));
        assert_eq!(wl.len(), 1);
        let removed = wl.remove("grep");
        assert_eq!(removed, 1);
        assert!(wl.is_empty());
    }

    #[test]
    fn test_add_preserves_distinct_shell_commands() {
        let mut wl = WhitelistManager::new();
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("shell").with_commands(vec!["cargo check".into()]),
            ApprovalScope::Session,
        ));
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("shell").with_commands(vec!["cargo test".into()]),
            ApprovalScope::Session,
        ));
        assert_eq!(wl.len(), 2);
        assert!(wl.query("shell", Some("cargo check"), None, None).is_some());
        assert!(wl.query("shell", Some("cargo test"), None, None).is_some());

        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("shell").with_commands(vec!["cargo check".into()]),
            ApprovalScope::Session,
        ));
        assert_eq!(wl.len(), 2);
    }

    #[test]
    fn load_persistent_replaces_without_duplicating() {
        let mut wl = WhitelistManager::new();
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("edit"),
            ApprovalScope::Session,
        ));
        let persistent = vec![WhitelistEntry::new(
            ToolPermissionPattern::simple("shell").with_commands(vec!["cargo test".into()]),
            ApprovalScope::Persistent,
        )];
        for _ in 0..50 {
            wl.load_persistent(persistent.clone());
        }
        assert_eq!(wl.len(), 2, "repeated load_persistent must not duplicate entries");
    }

    #[test]
    fn persist_to_config_round_trips_valid_toml_with_special_chars() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "# keep comment\n[permissions]\nmode = \"developer\"\n").unwrap();

        let mut wl = WhitelistManager::new().with_config_path(cfg_path.to_str().unwrap());
        wl.add(WhitelistEntry::new(
            ToolPermissionPattern::simple("shell")
                .with_commands(vec!["cargo test *".into(), "echo \"quoted\"".into()])
                .with_max_danger(DangerLevel::System),
            ApprovalScope::Persistent,
        ));
        wl.persist_to_config().unwrap();

        let raw = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(raw.contains("# keep comment"));

        #[derive(serde::Deserialize)]
        struct Wrapper {
            permissions: PermissionConfig,
        }
        let parsed: Wrapper = toml::from_str(&raw).expect("persisted TOML must parse cleanly");
        assert_eq!(parsed.permissions.whitelist.len(), 1);
        assert_eq!(parsed.permissions.whitelist[0].scope, ApprovalScope::Persistent);
        assert_eq!(
            parsed.permissions.whitelist[0].pattern.max_danger,
            Some(DangerLevel::System)
        );
        assert_eq!(
            parsed.permissions.whitelist[0].pattern.commands.as_deref(),
            Some(&["cargo test *".to_string(), "echo \"quoted\"".to_string()][..])
        );
    }
}
