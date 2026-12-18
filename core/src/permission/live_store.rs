//! Shared live permission store enabling real-time mid-run config hot-reload,
//! cross-Run session approvals, project-local & global persistence, and unified
//! asynchronous audit logging across `Brain`, `Run`, `Subagent`, and Tauri/CLI UIs.

use anyhow::Result;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::audit::{AuditLog, AuditStats};
use super::compiled::CompiledConfigIndex;
use super::sandbox::{OsSandboxSpec, os_sandbox_available, os_sandbox_backend_name};
use super::shell_ast::CommandAnalysis;
use super::types::{
    ApprovalLevel, ApprovalScope, AuditEntry, ConfigRule, DangerLevel, OsSandboxMode,
    PermissionConfig, PermissionMode, ToolPermissionPattern, WhitelistEntry,
};
use super::whitelist::{
    WhitelistHit, WhitelistManager, load_project_permissions, patterns_equal,
    persist_blacklist_to_toml, persist_whitelist_to_toml, project_permissions_path,
};

struct LivePermissionInner {
    config: PermissionConfig,
    compiled: Arc<CompiledConfigIndex>,
    sandbox_spec: Arc<OsSandboxSpec>,
    config_path: Option<PathBuf>,
    global_whitelist: WhitelistManager,
    session_whitelists: HashMap<String, WhitelistManager>,
    session_denies: HashMap<String, Vec<ConfigRule>>,
    project_whitelists: HashMap<PathBuf, WhitelistManager>,
    project_blacklists: HashMap<PathBuf, Vec<ToolPermissionPattern>>,
}

/// Snapshot returned to Settings > Permissions UI for rule/sandbox/audit governance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionGovernanceSnapshot {
    pub mode: PermissionMode,
    pub auto_allow_up_to: Option<DangerLevel>,
    pub sandbox_mode: OsSandboxMode,
    pub os_sandbox_available: bool,
    pub os_sandbox_backend: String,
    pub scrub_sensitive_env: bool,
    pub sandbox_paths: Vec<String>,
    pub protected_paths: Vec<String>,
    pub session_whitelist: Vec<WhitelistEntry>,
    pub project_whitelist: Vec<WhitelistEntry>,
    pub global_whitelist: Vec<WhitelistEntry>,
    pub blacklist: Vec<ToolPermissionPattern>,
    pub config_rules: Vec<ConfigRule>,
    pub audit_stats: Option<AuditStats>,
    pub recent_audit: Vec<AuditEntry>,
}

/// Thread-safe shared permission state owned by `Brain` via `Arc`.
///
/// Survives `Arc::make_mut(&mut self.brain)` clones so active `Run`s and
/// `Subagent`s pick up mid-run mode switches, newly added session/project/global
/// approvals, and persistent blacklists immediately in O(1) via `AtomicU64`.
pub struct LivePermissionStore {
    version: AtomicU64,
    inner: RwLock<LivePermissionInner>,
    audit: Option<Arc<AuditLog>>,
}

impl LivePermissionStore {
    pub fn new(config: PermissionConfig, config_path: Option<PathBuf>) -> Self {
        let compiled = Arc::new(CompiledConfigIndex::from_config(&config));
        let sandbox_spec = Arc::new(OsSandboxSpec::from_config(&config));
        let mut global_whitelist = WhitelistManager::new();
        if let Some(ref p) = config_path {
            global_whitelist.set_config_path(Some(p.to_string_lossy().into_owned()));
        }
        global_whitelist.load_persistent(config.whitelist.clone());

        let audit = Self::init_audit_log(&config);

        Self {
            version: AtomicU64::new(1),
            inner: RwLock::new(LivePermissionInner {
                config,
                compiled,
                sandbox_spec,
                config_path,
                global_whitelist,
                session_whitelists: HashMap::new(),
                session_denies: HashMap::new(),
                project_whitelists: HashMap::new(),
                project_blacklists: HashMap::new(),
            }),
            audit,
        }
    }

    fn init_audit_log(config: &PermissionConfig) -> Option<Arc<AuditLog>> {
        if config.audit_path.trim().is_empty() {
            return None;
        }
        let raw = Path::new(&config.audit_path);
        let full_path = if raw.is_absolute() || config.audit_path.starts_with('~') {
            PathBuf::from(crate::util::expand_tilde(&config.audit_path))
        } else {
            crate::paths::get_agverse_dir().join(raw)
        };
        match AuditLog::new(&full_path.to_string_lossy(), config.audit_max_entries) {
            Ok(log) => Some(Arc::new(log)),
            Err(e) => {
                tracing::warn!(error = %e, path = %full_path.display(), "failed to initialize permission audit log");
                None
            }
        }
    }

    #[inline]
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    #[inline]
    pub fn compiled(&self) -> Arc<CompiledConfigIndex> {
        Arc::clone(&self.inner.read().compiled)
    }

    #[inline]
    pub fn sandbox_spec(&self) -> Arc<OsSandboxSpec> {
        Arc::clone(&self.inner.read().sandbox_spec)
    }

    #[inline]
    pub fn audit(&self) -> Option<Arc<AuditLog>> {
        self.audit.clone()
    }

    pub fn set_config_path(&self, path: PathBuf) {
        let mut guard = self.inner.write();
        guard
            .global_whitelist
            .set_config_path(Some(path.to_string_lossy().into_owned()));
        guard.config_path = Some(path);
    }

    pub fn config_snapshot(&self) -> PermissionConfig {
        self.inner.read().config.clone()
    }

    /// Hot-reload permission configuration without losing active session approvals.
    pub fn update_config(&self, config: PermissionConfig) {
        let mut guard = self.inner.write();
        guard.compiled = Arc::new(CompiledConfigIndex::from_config(&config));
        guard.sandbox_spec = Arc::new(OsSandboxSpec::from_config(&config));
        guard
            .global_whitelist
            .load_persistent(config.whitelist.clone());
        guard.config = config;
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Ensure project-local permissions from `<workspace>/.agverse/permissions.local.toml`
    /// are loaded into the cache for `workspace`.
    pub fn ensure_project_loaded(&self, workspace: &Path) {
        let canon = super::canonicalize_path(workspace);
        if self.inner.read().project_whitelists.contains_key(&canon) {
            return;
        }
        let section = load_project_permissions(&canon);
        let mut wl = WhitelistManager::new();
        wl.load_project(section.whitelist);
        let mut guard = self.inner.write();
        guard.project_whitelists.entry(canon.clone()).or_insert(wl);
        guard
            .project_blacklists
            .entry(canon)
            .or_insert(section.blacklist);
    }

    /// Query session, project, and global whitelists with zero deep clone.
    pub fn query_whitelists_fast(
        &self,
        session_id: Option<&str>,
        workspace: Option<&Path>,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
        shell_analysis: Option<&CommandAnalysis>,
        need_metadata: bool,
    ) -> Option<Option<WhitelistHit>> {
        let mut guard = self.inner.write();

        if let Some(sid) = session_id
            && let Some(wl) = guard.session_whitelists.get_mut(sid)
            && let Some(hit) = wl.query_fast(
                tool_name,
                command,
                paths,
                host,
                danger,
                shell_analysis,
                need_metadata,
            )
        {
            return Some(hit);
        }

        if let Some(ws) = workspace
            && let Some(wl) = guard.project_whitelists.get_mut(ws)
            && let Some(hit) = wl.query_fast(
                tool_name,
                command,
                paths,
                host,
                danger,
                shell_analysis,
                need_metadata,
            )
        {
            return Some(hit);
        }

        guard.global_whitelist.query_fast(
            tool_name,
            command,
            paths,
            host,
            danger,
            shell_analysis,
            need_metadata,
        )
    }

    /// Check per-session denies and project-local blacklists.
    pub fn matches_overlay_deny(
        &self,
        session_id: Option<&str>,
        workspace: Option<&Path>,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
    ) -> bool {
        let guard = self.inner.read();
        if let Some(sid) = session_id
            && let Some(rules) = guard.session_denies.get(sid)
            && rules.iter().any(|r| {
                r.level == ApprovalLevel::Deny
                    && r.pattern
                        .matches_invocation(tool_name, command, paths, host, danger)
            })
        {
            return true;
        }
        if let Some(ws) = workspace
            && let Some(bl) = guard.project_blacklists.get(ws)
            && bl
                .iter()
                .any(|p| p.matches_invocation(tool_name, command, paths, host, danger))
        {
            return true;
        }
        false
    }

    /// Record a Session or Timed approval shared across all Runs & Subagents in `session_id`.
    pub fn record_session_allow(&self, session_id: &str, entry: WhitelistEntry) {
        let mut guard = self.inner.write();
        guard
            .session_whitelists
            .entry(session_id.to_string())
            .or_default()
            .add(entry);
    }

    /// Record a Project-local approval and persist to `<workspace>/.agverse/permissions.local.toml`.
    pub fn record_project_allow(&self, workspace: &Path, mut entry: WhitelistEntry) -> Result<()> {
        let canon = super::canonicalize_path(workspace);
        entry.scope = ApprovalScope::Project;
        let entries_to_save = {
            let mut guard = self.inner.write();
            let wl = guard.project_whitelists.entry(canon.clone()).or_default();
            wl.add(entry);
            wl.project_entries()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        };
        let path = project_permissions_path(&canon);
        persist_whitelist_to_toml(&path, &entries_to_save)?;
        self.version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Record a Global persistent approval and persist to `config.toml`.
    pub fn record_global_allow(&self, mut entry: WhitelistEntry) -> Result<()> {
        entry.scope = ApprovalScope::Persistent;
        let (config_path, entries_to_save) = {
            let mut guard = self.inner.write();
            guard.global_whitelist.add(entry);
            let list: Vec<WhitelistEntry> = guard
                .global_whitelist
                .persistent_entries()
                .into_iter()
                .cloned()
                .collect();
            guard.config.whitelist = list.clone();
            (guard.config_path.clone(), list)
        };
        self.version.fetch_add(1, Ordering::Release);
        if let Some(path) = config_path {
            persist_whitelist_to_toml(&path, &entries_to_save)?;
        }
        Ok(())
    }

    /// Record a permanent Deny (added to Blacklist so even Yolo/Whitelist cannot override)
    /// and persist to `config.toml`.
    pub fn record_persistent_deny(
        &self,
        session_id: Option<&str>,
        pattern: ToolPermissionPattern,
    ) -> Result<()> {
        let (config_path, blacklist_to_save) = {
            let mut guard = self.inner.write();
            if let Some(sid) = session_id {
                guard
                    .session_denies
                    .entry(sid.to_string())
                    .or_default()
                    .push(ConfigRule {
                        pattern: pattern.clone(),
                        level: ApprovalLevel::Deny,
                    });
            }
            if !guard
                .config
                .blacklist
                .iter()
                .any(|existing| patterns_equal(existing, &pattern))
            {
                guard.config.blacklist.push(pattern);
            }
            let updated_compiled = CompiledConfigIndex::from_config(&guard.config);
            guard.compiled = Arc::new(updated_compiled);
            (guard.config_path.clone(), guard.config.blacklist.clone())
        };
        self.version.fetch_add(1, Ordering::Release);
        if let Some(path) = config_path {
            persist_blacklist_to_toml(&path, &blacklist_to_save)?;
        }
        Ok(())
    }

    /// Remove a whitelist entry from Session, Project, or Global scope (for Settings UI).
    pub fn remove_whitelist_entry(
        &self,
        scope: &ApprovalScope,
        pattern: &ToolPermissionPattern,
        session_id: Option<&str>,
        workspace: Option<&Path>,
    ) -> Result<bool> {
        let mut persist_target: Option<(PathBuf, Vec<WhitelistEntry>)> = None;
        let removed = {
            let mut guard = self.inner.write();
            match scope {
                ApprovalScope::Persistent => {
                    let ok = guard.global_whitelist.remove_exact(pattern, scope);
                    if ok {
                        let list: Vec<WhitelistEntry> = guard
                            .global_whitelist
                            .persistent_entries()
                            .into_iter()
                            .cloned()
                            .collect();
                        guard.config.whitelist = list.clone();
                        if let Some(ref p) = guard.config_path {
                            persist_target = Some((p.clone(), list));
                        }
                    }
                    ok
                }
                ApprovalScope::Project => {
                    if let Some(ws) = workspace {
                        let canon = super::canonicalize_path(ws);
                        let ok = guard
                            .project_whitelists
                            .get_mut(&canon)
                            .is_some_and(|wl| wl.remove_exact(pattern, scope));
                        if ok {
                            let list = guard
                                .project_whitelists
                                .get(&canon)
                                .map(|wl| wl.project_entries().into_iter().cloned().collect())
                                .unwrap_or_default();
                            persist_target = Some((project_permissions_path(&canon), list));
                        }
                        ok
                    } else {
                        false
                    }
                }
                _ => {
                    if let Some(sid) = session_id {
                        guard
                            .session_whitelists
                            .get_mut(sid)
                            .is_some_and(|wl| wl.remove_exact(pattern, scope))
                    } else {
                        let mut any = false;
                        for wl in guard.session_whitelists.values_mut() {
                            if wl.remove_exact(pattern, scope) {
                                any = true;
                            }
                        }
                        any
                    }
                }
            }
        };
        if removed {
            self.version.fetch_add(1, Ordering::Release);
            if let Some((path, list)) = persist_target {
                persist_whitelist_to_toml(&path, &list)?;
            }
        }
        Ok(removed)
    }

    pub fn remove_blacklist_entry(&self, pattern: &ToolPermissionPattern) -> Result<bool> {
        let (removed, config_path, list) = {
            let mut guard = self.inner.write();
            let before = guard.config.blacklist.len();
            guard
                .config
                .blacklist
                .retain(|existing| !patterns_equal(existing, pattern));
            let removed = guard.config.blacklist.len() < before;
            if removed {
                guard.compiled = Arc::new(CompiledConfigIndex::from_config(&guard.config));
            }
            (
                removed,
                guard.config_path.clone(),
                guard.config.blacklist.clone(),
            )
        };
        if removed {
            self.version.fetch_add(1, Ordering::Release);
            if let Some(path) = config_path {
                persist_blacklist_to_toml(&path, &list)?;
            }
        }
        Ok(removed)
    }

    pub fn clear_session_approvals(&self, session_id: Option<&str>) {
        let mut guard = self.inner.write();
        if let Some(sid) = session_id {
            guard.session_whitelists.remove(sid);
            guard.session_denies.remove(sid);
        } else {
            guard.session_whitelists.clear();
            guard.session_denies.clear();
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn governance_snapshot(
        &self,
        session_id: Option<&str>,
        workspace: Option<&Path>,
        audit_limit: usize,
    ) -> PermissionGovernanceSnapshot {
        if let Some(ws) = workspace {
            self.ensure_project_loaded(ws);
        }
        let guard = self.inner.read();
        let session_whitelist = match session_id {
            Some(sid) => guard
                .session_whitelists
                .get(sid)
                .map(|wl| wl.list())
                .unwrap_or_default(),
            None => guard
                .session_whitelists
                .values()
                .flat_map(|wl| wl.list())
                .collect(),
        };
        let project_whitelist = workspace
            .map(super::canonicalize_path)
            .and_then(|canon| guard.project_whitelists.get(&canon).map(|wl| wl.list()))
            .unwrap_or_default();
        let global_whitelist = guard.global_whitelist.list();

        let mut protected_paths: Vec<String> = super::compiled::default_protected_paths()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        for extra in &guard.config.protected_paths {
            if !protected_paths.contains(extra) {
                protected_paths.push(extra.clone());
            }
        }

        let (audit_stats, recent_audit) = match &self.audit {
            Some(log) => (
                log.stats().ok(),
                log.read_recent(audit_limit).unwrap_or_default(),
            ),
            None => (None, Vec::new()),
        };

        PermissionGovernanceSnapshot {
            mode: guard.config.mode,
            auto_allow_up_to: guard.config.auto_allow_up_to,
            sandbox_mode: guard.config.sandbox_mode,
            os_sandbox_available: os_sandbox_available(),
            os_sandbox_backend: os_sandbox_backend_name().to_string(),
            scrub_sensitive_env: guard.config.scrub_sensitive_env,
            sandbox_paths: guard.config.sandbox_paths.clone(),
            protected_paths,
            session_whitelist,
            project_whitelist,
            global_whitelist,
            blacklist: guard.config.blacklist.clone(),
            config_rules: guard.config.rules.clone(),
            audit_stats,
            recent_audit,
        }
    }
}
