//! Precompiled O(1) permission rule index & bounded canonical path cache.
//!
//! Designed for sub-microsecond (< 200ns) hot-path evaluation:
//! - Exact tool rules go into `HashMap<Box<str>, Vec<...>>` (O(1) lookup).
//! - Wildcard patterns compile to `FastPattern` (Exact / Prefix / Suffix / Contains / Glob)
//!   with zero Regex compilation and zero per-call heap allocations.
//! - Builtin rules compile once process-wide into a shared `Arc<CompiledBuiltins>`.
//! - `CanonicalDirCache` eliminates repeated `std::fs::canonicalize` syscalls
//!   for files within the same directory.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::types::{
    ApprovalLevel, ConfigRule, DangerLevel, PermissionConfig, PermissionMode,
    ToolPermissionPattern, command_matches_prefix, glob_match,
};

// ── Precompiled zero-alloc pattern ──────────────────────────────────

#[derive(Debug, Clone)]
pub enum FastPattern {
    Any,
    Exact(Box<str>),
    /// Matches `p` followed by any characters (from `foo**`).
    PrefixAny(Box<str>),
    /// Matches `p` followed by non-`/` characters (from `foo*`).
    PrefixSegment(Box<str>),
    /// Matches non-`/` characters followed by `s` (from `*bar`).
    SuffixSegment(Box<str>),
    Glob(Box<str>),
}

impl FastPattern {
    pub fn compile(pat: &str) -> Self {
        if pat == "*" || pat == "**" {
            return Self::Any;
        }
        if !pat.contains('*') && !pat.contains('?') {
            return Self::Exact(pat.into());
        }
        if !pat.contains('?') {
            // `foo**` -> PrefixAny("foo")
            if let Some(prefix) = pat.strip_suffix("**")
                && !prefix.contains('*')
            {
                return Self::PrefixAny(prefix.into());
            }
            // `foo*` -> PrefixSegment("foo") (does not cross `/`)
            if let Some(prefix) = pat.strip_suffix('*')
                && !prefix.contains('*')
            {
                return Self::PrefixSegment(prefix.into());
            }
            // `*bar` -> SuffixSegment("bar") (does not cross `/`)
            if let Some(suffix) = pat.strip_prefix('*')
                && !suffix.contains('*')
            {
                return Self::SuffixSegment(suffix.into());
            }
        }
        Self::Glob(pat.into())
    }

    #[inline]
    pub fn is_exact(&self) -> Option<&str> {
        match self {
            Self::Exact(s) => Some(s),
            _ => None,
        }
    }

    #[inline]
    pub fn matches(&self, text: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(s) => text == s.as_ref(),
            Self::PrefixAny(p) => text.starts_with(p.as_ref()),
            Self::PrefixSegment(p) => text
                .strip_prefix(p.as_ref())
                .is_some_and(|rest| !rest.contains('/')),
            Self::SuffixSegment(s) => text
                .strip_suffix(s.as_ref())
                .is_some_and(|rest| !rest.contains('/')),
            Self::Glob(g) => glob_match(g, text),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledPattern {
    pub raw_tool_pattern: Box<str>,
    pub tool: FastPattern,
    /// Trimmed, deduplicated command prefixes.
    pub commands: Option<Box<[Box<str>]>>,
    pub paths: Option<Box<[FastPattern]>>,
    pub hosts: Option<Box<[FastPattern]>>,
    pub max_danger: Option<DangerLevel>,
}

impl CompiledPattern {
    pub fn compile(pat: &ToolPermissionPattern) -> Self {
        let commands = pat.commands.as_ref().map(|cmds| {
            let mut deduped: Vec<Box<str>> = Vec::with_capacity(cmds.len());
            for raw in cmds {
                let trimmed = raw.trim();
                if !trimmed.is_empty()
                    && !deduped.iter().any(|existing| existing.as_ref() == trimmed)
                {
                    deduped.push(trimmed.into());
                }
            }
            deduped.into_boxed_slice()
        });
        let paths = pat.paths.as_ref().map(|ps| {
            ps.iter()
                .map(|p| FastPattern::compile(p))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let hosts = pat.hosts.as_ref().map(|hs| {
            hs.iter()
                .map(|h| FastPattern::compile(h))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        Self {
            raw_tool_pattern: pat.tool_pattern.as_str().into(),
            tool: FastPattern::compile(&pat.tool_pattern),
            commands,
            paths,
            hosts,
            max_danger: pat.max_danger,
        }
    }

    #[inline]
    pub fn matches_tool(&self, tool_name: &str) -> bool {
        self.tool.matches(tool_name)
    }

    #[inline]
    pub fn matches_command(&self, command: &str) -> bool {
        match &self.commands {
            Some(allowed) => {
                let cmd = command.trim();
                allowed.iter().any(|p| command_matches_prefix(cmd, p))
            }
            None => true,
        }
    }

    #[inline]
    pub fn matches_invocation_prechecked_tool(
        &self,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
    ) -> bool {
        if self.commands.is_some() && !command.is_some_and(|v| self.matches_command(v)) {
            return false;
        }
        if let Some(ref allowed_paths) = self.paths
            && (paths.is_empty()
                || !paths
                    .iter()
                    .all(|p| allowed_paths.iter().any(|fp| fp.matches(p))))
        {
            return false;
        }
        if let Some(ref allowed_hosts) = self.hosts
            && !host.is_some_and(|h| allowed_hosts.iter().any(|fp| fp.matches(h)))
        {
            return false;
        }
        if self.max_danger.is_some_and(|max| danger > max) {
            return false;
        }
        true
    }

    #[inline]
    pub fn matches_invocation(
        &self,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
    ) -> bool {
        if !self.tool.matches(tool_name) {
            return false;
        }
        self.matches_invocation_prechecked_tool(command, paths, host, danger)
    }
}

#[derive(Debug, Clone)]
pub struct CompiledBuiltinRule {
    pub pattern: CompiledPattern,
    pub danger: DangerLevel,
    pub level: ApprovalLevel,
}

#[derive(Debug, Clone)]
pub struct CompiledConfigRule {
    pub pattern: CompiledPattern,
    pub level: ApprovalLevel,
    /// Original command strings needed for AST safety checks.
    pub raw_commands: Option<Box<[String]>>,
}

/// Process-wide immutable compiled built-in rules index.
pub struct CompiledBuiltins {
    pub exact: HashMap<Box<str>, Box<[CompiledBuiltinRule]>>,
    pub wildcard: Box<[CompiledBuiltinRule]>,
}

impl CompiledBuiltins {
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<CompiledBuiltins>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| {
            let raw = super::rules::shared_default_rules();
            Arc::new(Self::from_rules(&raw))
        }))
    }

    pub fn from_rules(rules: &[(ToolPermissionPattern, DangerLevel, ApprovalLevel)]) -> Self {
        let mut exact: HashMap<Box<str>, Vec<CompiledBuiltinRule>> = HashMap::new();
        let mut wildcard = Vec::new();
        for (pat, danger, level) in rules {
            let compiled = CompiledBuiltinRule {
                pattern: CompiledPattern::compile(pat),
                danger: *danger,
                level: *level,
            };
            if let Some(name) = compiled.pattern.tool.is_exact() {
                exact.entry(name.into()).or_default().push(compiled);
            } else {
                wildcard.push(compiled);
            }
        }
        Self {
            exact: exact
                .into_iter()
                .map(|(k, v)| (k, v.into_boxed_slice()))
                .collect(),
            wildcard: wildcard.into_boxed_slice(),
        }
    }

    #[inline]
    pub fn danger_for(&self, tool_name: &str) -> Option<DangerLevel> {
        if let Some(bucket) = self.exact.get(tool_name)
            && let Some(first) = bucket.first()
        {
            return Some(first.danger);
        }
        for rule in self.wildcard.iter() {
            if rule.pattern.matches_tool(tool_name) {
                return Some(rule.danger);
            }
        }
        None
    }
}

/// Immutable compiled snapshot of user configuration (blacklist, config rules,
/// sandbox paths, protected paths). Swapped atomically on config update.
#[derive(Debug, Clone)]
pub struct CompiledConfigIndex {
    pub mode: PermissionMode,
    pub auto_allow_up_to: Option<DangerLevel>,
    pub exact_blacklist: HashMap<Box<str>, Box<[CompiledPattern]>>,
    pub wildcard_blacklist: Box<[CompiledPattern]>,
    pub exact_rules: HashMap<Box<str>, Box<[CompiledConfigRule]>>,
    pub wildcard_rules: Box<[CompiledConfigRule]>,
    pub sandbox_paths: Box<[PathBuf]>,
    pub canonical_sandbox_paths: Box<[PathBuf]>,
    pub canonical_protected_paths: Box<[PathBuf]>,
}

/// Built-in default sensitive credential/config paths protected from unauthorized access.
pub fn default_protected_paths() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    vec![
        home.join(".ssh"),
        home.join(".aws"),
        home.join(".gnupg"),
        home.join(".kube"),
        home.join(".netrc"),
        home.join(".agverse").join("config.toml"),
    ]
}

impl CompiledConfigIndex {
    pub fn from_config(config: &PermissionConfig) -> Self {
        let mut exact_blacklist: HashMap<Box<str>, Vec<CompiledPattern>> = HashMap::new();
        let mut wildcard_blacklist = Vec::new();
        for bp in &config.blacklist {
            let cp = CompiledPattern::compile(bp);
            if let Some(name) = cp.tool.is_exact() {
                exact_blacklist.entry(name.into()).or_default().push(cp);
            } else {
                wildcard_blacklist.push(cp);
            }
        }

        let mut exact_rules: HashMap<Box<str>, Vec<CompiledConfigRule>> = HashMap::new();
        let mut wildcard_rules = Vec::new();
        for r in &config.rules {
            let compiled = CompiledConfigRule {
                pattern: CompiledPattern::compile(&r.pattern),
                level: r.level,
                raw_commands: r.pattern.commands.clone().map(Vec::into_boxed_slice),
            };
            if let Some(name) = compiled.pattern.tool.is_exact() {
                exact_rules.entry(name.into()).or_default().push(compiled);
            } else {
                wildcard_rules.push(compiled);
            }
        }

        let sandbox_paths: Vec<PathBuf> = config
            .sandbox_paths
            .iter()
            .map(|s| PathBuf::from(crate::util::expand_tilde(s)))
            .collect();
        let canonical_sandbox_paths: Vec<PathBuf> = sandbox_paths
            .iter()
            .map(|p| super::canonicalize_path(p))
            .collect();

        let mut protected = default_protected_paths();
        for p in &config.protected_paths {
            let expanded = PathBuf::from(crate::util::expand_tilde(p));
            if !protected.contains(&expanded) {
                protected.push(expanded);
            }
        }
        let canonical_protected_paths: Vec<PathBuf> = protected
            .iter()
            .map(|p| super::canonicalize_path(p))
            .collect();

        Self {
            mode: config.mode,
            auto_allow_up_to: config.auto_allow_up_to,
            exact_blacklist: exact_blacklist
                .into_iter()
                .map(|(k, v)| (k, v.into_boxed_slice()))
                .collect(),
            wildcard_blacklist: wildcard_blacklist.into_boxed_slice(),
            exact_rules: exact_rules
                .into_iter()
                .map(|(k, v)| (k, v.into_boxed_slice()))
                .collect(),
            wildcard_rules: wildcard_rules.into_boxed_slice(),
            sandbox_paths: sandbox_paths.into_boxed_slice(),
            canonical_sandbox_paths: canonical_sandbox_paths.into_boxed_slice(),
            canonical_protected_paths: canonical_protected_paths.into_boxed_slice(),
        }
    }

    pub fn add_config_rule(&mut self, rule: &ConfigRule) {
        let compiled = CompiledConfigRule {
            pattern: CompiledPattern::compile(&rule.pattern),
            level: rule.level,
            raw_commands: rule.pattern.commands.clone().map(Vec::into_boxed_slice),
        };
        if let Some(name) = compiled.pattern.tool.is_exact() {
            let key: Box<str> = name.into();
            let mut next = self
                .exact_rules
                .get(&key)
                .map(|b| b.to_vec())
                .unwrap_or_default();
            next.push(compiled);
            self.exact_rules.insert(key, next.into_boxed_slice());
        } else {
            let mut next = self.wildcard_rules.to_vec();
            next.push(compiled);
            self.wildcard_rules = next.into_boxed_slice();
        }
    }

    pub fn add_blacklist(&mut self, pattern: &ToolPermissionPattern) {
        let compiled = CompiledPattern::compile(pattern);
        if let Some(name) = compiled.tool.is_exact() {
            let key: Box<str> = name.into();
            let mut next = self
                .exact_blacklist
                .get(&key)
                .map(|b| b.to_vec())
                .unwrap_or_default();
            next.push(compiled);
            self.exact_blacklist.insert(key, next.into_boxed_slice());
        } else {
            let mut next = self.wildcard_blacklist.to_vec();
            next.push(compiled);
            self.wildcard_blacklist = next.into_boxed_slice();
        }
    }

    #[inline]
    pub fn matches_blacklist(
        &self,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
    ) -> bool {
        if let Some(bucket) = self.exact_blacklist.get(tool_name) {
            for bp in bucket.iter() {
                if bp.matches_invocation_prechecked_tool(command, paths, host, danger) {
                    return true;
                }
            }
        }
        for bp in self.wildcard_blacklist.iter() {
            if bp.matches_invocation(tool_name, command, paths, host, danger) {
                return true;
            }
        }
        false
    }
}

// ── Bounded canonical directory cache ───────────────────────────────

const DIR_CACHE_CAPACITY: usize = 256;
const DIR_CACHE_TTL: Duration = Duration::from_secs(2);

/// Bounded, short-TTL canonicalization cache that eliminates repeated
/// `std::fs::canonicalize()` syscalls on hot file-tool loops while staying
/// resilient to symlink changes (evicted after 2s TTL).
pub struct CanonicalDirCache {
    inner: Mutex<HashMap<PathBuf, (PathBuf, Instant)>>,
}

impl Default for CanonicalDirCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CanonicalDirCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::with_capacity(64)),
        }
    }

    /// Canonicalize `abs_path` using cached canonical parent directories when
    /// safe (no `..` segments in leaf, leaf is not a symlink).
    pub fn canonicalize_cached(&self, abs_path: &Path) -> PathBuf {
        // Fast path: check exact path hit first (common for repeated reads/edits of same file).
        let now = Instant::now();
        {
            let map = self.inner.lock();
            if let Some((canon, ts)) = map.get(abs_path)
                && now.duration_since(*ts) < DIR_CACHE_TTL
            {
                return canon.clone();
            }
        }

        // If the path has a parent without `..` in the filename, try caching parent canonicalization
        // AND ensure the leaf itself is not a symlink (a single fast `symlink_metadata` or fallback).
        if let (Some(parent), Some(file_name)) = (abs_path.parent(), abs_path.file_name())
            && !parent.as_os_str().is_empty()
            && !file_name.is_empty()
        {
            let parent_hit = {
                let map = self.inner.lock();
                map.get(parent)
                    .filter(|(_, ts)| now.duration_since(*ts) < DIR_CACHE_TTL)
                    .map(|(canon, _)| canon.clone())
            };
            if let Some(canon_parent) = parent_hit {
                let leaf_is_symlink = std::fs::symlink_metadata(abs_path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false);
                if !leaf_is_symlink {
                    let resolved = canon_parent.join(file_name);
                    self.insert(abs_path.to_path_buf(), resolved.clone(), now);
                    return resolved;
                }
            }
        }

        let resolved = super::canonicalize_path(abs_path);
        // Cache both the resolved path and its parent if the parent had no `..` traversal.
        let has_parent_dir_comp = abs_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
        if !has_parent_dir_comp {
            if let (Some(parent), Some(res_parent)) = (abs_path.parent(), resolved.parent())
                && !parent.as_os_str().is_empty()
            {
                self.insert(parent.to_path_buf(), res_parent.to_path_buf(), now);
            }
            self.insert(abs_path.to_path_buf(), resolved.clone(), now);
        }
        resolved
    }

    fn insert(&self, key: PathBuf, value: PathBuf, now: Instant) {
        let mut map = self.inner.lock();
        if map.len() >= DIR_CACHE_CAPACITY && !map.contains_key(&key) {
            map.retain(|_, (_, ts)| now.duration_since(*ts) < DIR_CACHE_TTL);
            if map.len() >= DIR_CACHE_CAPACITY {
                map.clear();
            }
        }
        map.insert(key, (value, now));
    }
}
