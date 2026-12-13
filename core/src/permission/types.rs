//! Permission system types: danger levels, modes, approval scopes, patterns,
//! OS sandbox configuration, and zero-allocation glob matching.
//!
//! Design principles:
//! 1. Fail-closed by default: unknown/external tools never downgrade to ReadOnly.
//! 2. Rules are multi-dimensional: tool name + command + path + host + max_danger.
//! 3. Strict precedence: Hard Boundary > Explicit Deny > Strict Gate > Whitelist > Mode/Config > Builtin > Ask.
//! 4. Zero-allocation hot-path matching (no per-call Regex compilation or format! allocations).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

// ── OS Sandbox mode (process-level containment) ─────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OsSandboxMode {
    /// Allow writes only inside working directory, temp dirs, and configured
    /// sandbox_paths; block reads of sensitive credential paths (e.g. ~/.ssh).
    WorkspaceWrite,
    /// Block all filesystem writes (except /dev/null) and sensitive reads.
    ReadOnly,
    /// Disable OS-level process sandbox (application-layer rules still apply).
    Off,
}

impl Default for OsSandboxMode {
    fn default() -> Self {
        Self::WorkspaceWrite
    }
}

impl fmt::Display for OsSandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkspaceWrite => write!(f, "workspace-write"),
            Self::ReadOnly => write!(f, "read-only"),
            Self::Off => write!(f, "off"),
        }
    }
}

// ── Permission mode (global policy posture) ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionMode {
    /// Deny/Ask-by-default. Every tool call prompts unless explicitly allowed by
    /// user config or whitelist (never falls through to built-in Allow rules).
    Paranoid,
    /// Built-in defaults: workspace read-only tools → allow; shell/writes/network/MCP → ask; destructive → deny.
    Standard,
    /// Developer mode: safe workspace read-only tools, verified read-only shell commands,
    /// and SSRF-guarded web fetch are auto-allowed; mutations/system/MCP → ask.
    Developer,
    /// Most workspace operations allowed (ReadOnly, ReadWrite, Network); system shell & MCP → ask; destructive → deny.
    Permissive,
    /// Everything allowed except hard sandbox boundaries and explicit blacklist. Use at your own risk.
    Yolo,
}

impl Default for PermissionMode {
    fn default() -> Self {
        Self::Standard
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Paranoid => write!(f, "paranoid"),
            Self::Standard => write!(f, "standard"),
            Self::Developer => write!(f, "developer"),
            Self::Permissive => write!(f, "permissive"),
            Self::Yolo => write!(f, "yolo"),
        }
    }
}

// ── Danger level (intrinsic to each tool) ───────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DangerLevel {
    /// Read-only: read_file, glob, grep, verified read-only shell commands
    ReadOnly = 0,
    /// Read-write: write_file, edit, git_commit
    ReadWrite = 10,
    /// Network access: webfetch, tavily_search
    Network = 20,
    /// System execution or external/unknown tools (shell, repl, skill scripts, MCP)
    System = 30,
    /// Destructive: rm, mkfs, dd, sudo, chmod 777, git reset --hard, git push --force
    Destructive = 40,
}

impl Default for DangerLevel {
    fn default() -> Self {
        Self::ReadOnly
    }
}

impl DangerLevel {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "readonly",
            Self::ReadWrite => "readwrite",
            Self::Network => "network",
            Self::System => "system",
            Self::Destructive => "destructive",
        }
    }
}

impl fmt::Display for DangerLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => write!(f, "read-only"),
            Self::ReadWrite => write!(f, "read-write"),
            Self::Network => write!(f, "network"),
            Self::System => write!(f, "system"),
            Self::Destructive => write!(f, "destructive"),
        }
    }
}

// ── Approval level (per-rule decision) ──────────────────────────────

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalLevel {
    /// Run without asking.
    Allow,
    /// Prompt user for confirmation.
    Ask,
    /// Block unconditionally — overrides whitelist and Yolo.
    Deny,
}

// ── Approval scope (user's choice when prompted) ────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalScope {
    /// Single use, consumed immediately.
    Once,
    /// Valid for the entire chat session (shared across Runs and Subagents).
    Session,
    /// Valid for a limited duration from approval time (serialized as "5m", "1h", etc.)
    Duration(String),
    /// Valid for a specific task ID.
    Task(String),
    /// Saved to `<workspace>/.agverse/permissions.local.toml`, persists for this project.
    Project,
    /// Saved to `~/.agverse/config.toml`, persists globally across restarts.
    Persistent,
}

impl Default for ApprovalScope {
    fn default() -> Self {
        Self::Session
    }
}

impl Serialize for ApprovalScope {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let text = match self {
            Self::Once => "once".to_string(),
            Self::Session => "session".to_string(),
            Self::Duration(d) => d.clone(),
            Self::Task(id) => format!("task:{}", id),
            Self::Project => "project".to_string(),
            Self::Persistent => "persistent".to_string(),
        };
        s.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for ApprovalScope {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        match s.trim().to_ascii_lowercase().as_str() {
            "once" => Ok(Self::Once),
            "session" => Ok(Self::Session),
            "project" => Ok(Self::Project),
            "persistent" => Ok(Self::Persistent),
            _ => {
                if let Some(rest) = s.strip_prefix("task:") {
                    Ok(Self::Task(rest.to_string()))
                } else {
                    Ok(Self::Duration(s))
                }
            }
        }
    }
}

impl ApprovalScope {
    /// Return true if this scope is still valid (not expired).
    pub fn is_valid(&self, approved_at: &DateTime<Utc>, now: &DateTime<Utc>) -> bool {
        match self {
            Self::Once | Self::Session | Self::Task(_) | Self::Project | Self::Persistent => true,
            Self::Duration(d_str) => {
                let secs = parse_duration_str(d_str);
                let elapsed = *now - *approved_at;
                elapsed
                    .to_std()
                    .map(|e| e.as_secs() < secs)
                    .unwrap_or(false)
            }
        }
    }
}

/// Parse a duration string like "5m", "1h", "30s", "600" into seconds.
pub(crate) fn parse_duration_str(s: &str) -> u64 {
    let s = s.trim();
    if s.is_empty() {
        return 300;
    }
    if let Ok(n) = s.parse::<u64>() {
        return n;
    }
    let last_char_idx = s.char_indices().next_back().map(|(i, _)| i).unwrap_or(0);
    let (num_str, unit) = s.split_at(last_char_idx);
    let num: u64 = num_str.parse().unwrap_or(300);
    match unit {
        "s" | "S" => num,
        "m" | "M" => num.saturating_mul(60),
        "h" | "H" => num.saturating_mul(3600),
        "d" | "D" => num.saturating_mul(86400),
        _ => 300,
    }
}

// ── Rule source (where a permission decision came from) ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleSource {
    /// Hardcoded in rules.rs / built-in safety guards
    Builtin,
    /// From config.toml [permissions.rules] or blacklist/sandbox
    Config,
    /// From session / project / global whitelist
    Whitelist,
    /// From runtime user approval
    UserPrompt,
}

// ── Multi-dimensional tool permission pattern ───────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPermissionPattern {
    /// Glob pattern for tool name: "read_file", "write_*", "*"
    pub tool_pattern: String,
    /// For shell/repl/skill_run_script: list of allowed command prefixes ["git", "cargo"]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<String>>,
    /// For file ops: allowed path patterns ["/workspace/**", "~/.config/*"]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// For network ops: allowed host patterns ["api.github.com", "*.openai.com"]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosts: Option<Vec<String>>,
    /// Maximum danger level this pattern applies to
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_danger: Option<DangerLevel>,
}

impl ToolPermissionPattern {
    pub fn simple(tool_pattern: &str) -> Self {
        Self {
            tool_pattern: tool_pattern.to_string(),
            commands: None,
            paths: None,
            hosts: None,
            max_danger: None,
        }
    }

    pub fn with_commands(mut self, cmds: Vec<String>) -> Self {
        self.commands = Some(cmds);
        self
    }

    pub fn with_paths(mut self, paths: Vec<String>) -> Self {
        self.paths = Some(paths);
        self
    }

    pub fn with_hosts(mut self, hosts: Vec<String>) -> Self {
        self.hosts = Some(hosts);
        self
    }

    pub fn with_max_danger(mut self, level: DangerLevel) -> Self {
        self.max_danger = Some(level);
        self
    }

    /// Match tool name against this pattern (zero allocations).
    #[inline]
    pub fn matches_tool(&self, tool_name: &str) -> bool {
        glob_match(&self.tool_pattern, tool_name)
    }

    /// Match a command string against allowed command prefixes (zero allocations).
    /// Uses word-boundary matching: `"ls"` matches `"ls"` and `"ls -la"` but not `"lsxyz"`.
    #[inline]
    pub fn matches_command(&self, command: &str) -> bool {
        match &self.commands {
            Some(allowed) => {
                let cmd = command.trim();
                allowed.iter().any(|raw_prefix| {
                    let prefix = raw_prefix.trim();
                    if prefix.is_empty() {
                        return false;
                    }
                    command_matches_prefix(cmd, prefix)
                })
            }
            None => true,
        }
    }

    /// Match a path against allowed paths (zero allocations).
    #[inline]
    pub fn matches_path(&self, path: &str) -> bool {
        match &self.paths {
            Some(allowed) => allowed.iter().any(|p| glob_match(p, path)),
            None => true,
        }
    }

    /// Match a host against allowed hosts (zero allocations).
    #[inline]
    pub fn matches_host(&self, host: &str) -> bool {
        match &self.hosts {
            Some(allowed) => allowed.iter().any(|h| glob_match(h, host)),
            None => true,
        }
    }

    /// Match every declared dimension. A constrained dimension fails closed
    /// when the invocation did not provide a value.
    #[inline]
    pub fn matches_invocation(
        &self,
        tool_name: &str,
        command: Option<&str>,
        paths: &[&str],
        host: Option<&str>,
        danger: DangerLevel,
    ) -> bool {
        if !self.matches_tool(tool_name) {
            return false;
        }
        if self.commands.is_some() && !command.is_some_and(|value| self.matches_command(value)) {
            return false;
        }
        if self.paths.is_some()
            && (paths.is_empty() || !paths.iter().all(|path| self.matches_path(path)))
        {
            return false;
        }
        if self.hosts.is_some() && !host.is_some_and(|value| self.matches_host(value)) {
            return false;
        }
        if self.max_danger.is_some_and(|maximum| danger > maximum) {
            return false;
        }
        true
    }

    /// Human-readable compact rule representation, e.g. `shell("cargo test *")` or `edit("src/main.rs")`.
    pub fn display_rule(&self) -> String {
        if let Some(ref cmds) = self.commands
            && let Some(first) = cmds.first()
        {
            return format!("{}(\"{}\")", self.tool_pattern, first.trim());
        }
        if let Some(ref paths) = self.paths
            && let Some(first) = paths.first()
        {
            return format!("{}(\"{}\")", self.tool_pattern, first);
        }
        if let Some(ref hosts) = self.hosts
            && let Some(first) = hosts.first()
        {
            return format!("{}(\"{}\")", self.tool_pattern, first);
        }
        self.tool_pattern.clone()
    }
}

/// Zero-allocation word-boundary prefix match (`"ls"` matches `"ls"` or `"ls -la"`, not `"lsxyz"`).
/// Also supports trailing `*` wildcard like `"cargo test *"` or `"git *"`.
#[inline]
pub fn command_matches_prefix(cmd: &str, prefix: &str) -> bool {
    if prefix == "*" {
        return true;
    }
    // Handle glob-style trailing wildcard e.g. "cargo test *" or "cargo *"
    if let Some(base) = prefix.strip_suffix(" *") {
        return cmd == base
            || cmd
                .strip_prefix(base)
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\t'));
    }
    if prefix.contains('*') || prefix.contains('?') {
        return glob_match(prefix, cmd);
    }
    cmd == prefix
        || cmd
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\t'))
}

// ── Whitelist entry (persisted to config.toml / permissions.local.toml) ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhitelistEntry {
    /// Multi-dimensional match pattern
    pub pattern: ToolPermissionPattern,
    /// When this entry was created
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
    /// When this entry was last matched
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<DateTime<Utc>>,
    /// How many times this entry has been matched
    #[serde(default)]
    pub use_count: u64,
    /// When this entry expires (None = permanent/session)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<DateTime<Utc>>,
    /// Approval scope
    #[serde(default)]
    pub scope: ApprovalScope,
}

impl WhitelistEntry {
    pub fn new(pattern: ToolPermissionPattern, scope: ApprovalScope) -> Self {
        let now = Utc::now();
        let expires = match &scope {
            ApprovalScope::Duration(d_str) => {
                let secs = parse_duration_str(d_str);
                Some(now + chrono::Duration::seconds(secs as i64))
            }
            _ => None,
        };
        Self {
            pattern,
            created_at: now,
            last_used: None,
            use_count: 0,
            expires,
            scope,
        }
    }

    pub fn touch(&mut self) {
        self.last_used = Some(Utc::now());
        self.use_count += 1;
    }

    /// Check if this entry is still valid.
    pub fn is_valid(&self) -> bool {
        if self.expires.is_none() && !matches!(self.scope, ApprovalScope::Duration(_)) {
            return true;
        }
        let now = Utc::now();
        if !self.scope.is_valid(&self.created_at, &now) {
            return false;
        }
        if let Some(expires) = self.expires {
            return now < expires;
        }
        true
    }
}

// ── Audit log entry ─────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub timestamp: DateTime<Utc>,
    pub tool_name: String,
    pub tool_input: String,
    pub decision: ApprovalLevel,
    pub source: RuleSource,
    pub matched_rule: String,
    pub danger_level: DangerLevel,
    /// User-specified reason (for denials)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ── Approval prompt (shown to user) ─────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPrompt {
    pub prompt_id: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    pub danger_level: DangerLevel,
    pub matched_rule: String,
    pub explanation: String,
    /// Suggested prefix rule preview (e.g. `shell("cargo test *")`) when remembered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_prefix_rule: Option<String>,
    /// Suggested exact rule preview (e.g. `shell("cargo test --lib foo")`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_exact_rule: Option<String>,
    /// Structured risk tags surfaced in the approval card (e.g. `["writes-files", "outside-workspace"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk_flags: Vec<String>,
}

/// User's response to an approval prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalChoice {
    /// Allow this specific invocation.
    AllowOnce,
    /// Allow for the rest of this chat session (persists across Runs & Subagents).
    AllowSession,
    /// Allow for a limited time.
    AllowFor(std::time::Duration),
    /// Allow permanently for this project (`.agverse/permissions.local.toml`).
    AllowProject,
    /// Allow permanently globally (`~/.agverse/config.toml`).
    AllowPersistent,
    /// Allow with an explicit scope + granularity (e.g. Prefix vs Exact chosen in UI).
    AllowScoped {
        scope: ApprovalScope,
        use_prefix: bool,
    },
    /// Deny this invocation.
    Deny,
    /// Deny this invocation and return user guidance directly to the model.
    DenyWithFeedback(String),
    /// Deny permanently (persisted to deny rules / blacklist).
    DenyPersistent,
}

impl ApprovalChoice {
    #[inline]
    pub fn is_denied(&self) -> bool {
        matches!(
            self,
            Self::Deny | Self::DenyWithFeedback(_) | Self::DenyPersistent
        )
    }

    #[inline]
    pub fn is_allowed(&self) -> bool {
        !self.is_denied()
    }
}

// ── Permission config (for config.toml) ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionConfig {
    /// Global permission posture
    #[serde(default)]
    pub mode: PermissionMode,

    /// Maximum danger level to auto-allow (overrides mode defaults, never bypasses blacklist/destructive)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_allow_up_to: Option<DangerLevel>,

    /// OS-level process sandbox mode for shell / repl / skill scripts.
    #[serde(default)]
    pub sandbox_mode: OsSandboxMode,

    /// Scrub sensitive API keys / tokens from child process environments.
    #[serde(default = "default_true")]
    pub scrub_sensitive_env: bool,

    /// Environment variable names explicitly preserved when `scrub_sensitive_env` is enabled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_passthrough: Vec<String>,

    /// Additional protected credential/config paths that tools and sandboxed processes cannot access.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_paths: Vec<String>,

    /// User-defined rules (overlay on built-in)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<ConfigRule>,

    /// Whitelist entries (user-approved patterns)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub whitelist: Vec<WhitelistEntry>,

    /// Blacklist — unconditionally denied patterns (even in Yolo mode)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blacklist: Vec<ToolPermissionPattern>,

    /// Sandbox paths — restrict file operations to these roots
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_paths: Vec<String>,

    /// Max audit log entries (0 = unlimited)
    #[serde(default = "default_audit_max")]
    pub audit_max_entries: usize,

    /// Path for audit log (relative to `~/.agverse/` if relative)
    #[serde(default = "default_audit_path")]
    pub audit_path: String,
}

fn default_true() -> bool {
    true
}

fn default_audit_max() -> usize {
    10000
}

fn default_audit_path() -> String {
    "audit.jsonl".to_string()
}

impl Default for PermissionConfig {
    fn default() -> Self {
        Self {
            mode: PermissionMode::default(),
            auto_allow_up_to: None,
            sandbox_mode: OsSandboxMode::default(),
            scrub_sensitive_env: true,
            env_passthrough: Vec::new(),
            protected_paths: Vec::new(),
            rules: Vec::new(),
            whitelist: Vec::new(),
            blacklist: Vec::new(),
            sandbox_paths: Vec::new(),
            audit_max_entries: 10000,
            audit_path: "audit.jsonl".to_string(),
        }
    }
}

/// A config-level permission rule (for config.toml `[[permissions.rules]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigRule {
    pub pattern: ToolPermissionPattern,
    pub level: ApprovalLevel,
}

// ── Zero-allocation Glob matching ───────────────────────────────────

/// Fast, zero-allocation wildcard glob matcher supporting `*` (matches any
/// sequence of characters including `/`, matching legacy regex `.*` semantics)
/// and `?` (matches any single character).
///
/// Runs in O(N) time in typical cases (worst-case O(P×T) with zero heap
/// allocations and zero `regex::Regex` compilation).
#[inline]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') && !pattern.contains('?') {
        return pattern == text;
    }
    if pattern.is_ascii() && text.is_ascii() {
        return glob_match_bytes(pattern.as_bytes(), text.as_bytes());
    }
    glob_match_unicode(pattern, text)
}

#[inline]
fn glob_match_bytes(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    // Double-star (`**`) backtrack point (may cross `/`).
    let mut dstar_pi: Option<usize> = None;
    let mut dstar_ti: usize = 0;
    // Single-star (`*`) backtrack point (stays within current `/` segment).
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' && t[ti] != b'/' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            let start = pi;
            while pi < p.len() && p[pi] == b'*' {
                pi += 1;
            }
            let is_double = pi - start >= 2;
            if is_double {
                if pi < p.len() && p[pi] == b'/' {
                    pi += 1;
                }
                if pi == p.len() {
                    return true;
                }
                dstar_pi = Some(pi);
                dstar_ti = ti;
                star_pi = None;
            } else {
                if pi == p.len() && !t[ti..].contains(&b'/') {
                    return true;
                }
                star_pi = Some(pi);
                star_ti = ti;
            }
        } else if let Some(sp) = star_pi {
            if t[star_ti] != b'/' {
                star_ti += 1;
                ti = star_ti;
                pi = sp;
                continue;
            }
            // Single `*` cannot cross `/`; fall back to outer `**` if any.
            star_pi = None;
            if let Some(dsp) = dstar_pi {
                dstar_ti += 1;
                ti = dstar_ti;
                pi = dsp;
            } else {
                return false;
            }
        } else if let Some(dsp) = dstar_pi {
            dstar_ti += 1;
            ti = dstar_ti;
            pi = dsp;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn glob_match_unicode(pattern: &str, text: &str) -> bool {
    let mut p_iter = pattern.chars();
    let mut t_iter = text.chars();
    let mut p_cur = p_iter.next();
    let mut t_cur = t_iter.next();
    let mut dstar_p: Option<(Option<char>, std::str::Chars<'_>)> = None;
    let mut dstar_t: Option<(Option<char>, std::str::Chars<'_>)> = None;
    let mut star_p: Option<(Option<char>, std::str::Chars<'_>)> = None;
    let mut star_t: Option<(Option<char>, std::str::Chars<'_>)> = None;

    while let Some(tc) = t_cur {
        match p_cur {
            Some('*') => {
                let mut stars = 0usize;
                while p_cur == Some('*') {
                    stars += 1;
                    p_cur = p_iter.next();
                }
                let is_double = stars >= 2;
                if is_double {
                    if p_cur == Some('/') {
                        p_cur = p_iter.next();
                    }
                    if p_cur.is_none() {
                        return true;
                    }
                    dstar_p = Some((p_cur, p_iter.clone()));
                    dstar_t = Some((Some(tc), t_iter.clone()));
                    star_p = None;
                    star_t = None;
                } else {
                    if p_cur.is_none() && tc != '/' && !t_iter.as_str().contains('/') {
                        return true;
                    }
                    star_p = Some((p_cur, p_iter.clone()));
                    star_t = Some((Some(tc), t_iter.clone()));
                }
            }
            Some('?') if tc != '/' => {
                p_cur = p_iter.next();
                t_cur = t_iter.next();
            }
            Some(pc) if pc == tc => {
                p_cur = p_iter.next();
                t_cur = t_iter.next();
            }
            _ => {
                if let (Some((sp_cur, sp_iter)), Some((st_cur, mut st_iter))) =
                    (star_p.clone(), star_t.take())
                {
                    if st_cur != Some('/') {
                        let next_t = st_iter.next();
                        star_t = Some((next_t, st_iter.clone()));
                        t_cur = next_t;
                        t_iter = st_iter;
                        p_cur = sp_cur;
                        p_iter = sp_iter;
                        continue;
                    }
                    star_p = None;
                }
                if let (Some((dsp_cur, dsp_iter)), Some((_, mut dst_iter))) =
                    (dstar_p.clone(), dstar_t.take())
                {
                    let next_t = dst_iter.next();
                    dstar_t = Some((next_t, dst_iter.clone()));
                    t_cur = next_t;
                    t_iter = dst_iter;
                    p_cur = dsp_cur;
                    p_iter = dsp_iter;
                } else {
                    return false;
                }
            }
        }
    }

    while p_cur == Some('*') {
        p_cur = p_iter.next();
    }
    p_cur.is_none()
}

// ── Tests ───────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_glob_match_star() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("**", "a/b/c"));
    }

    #[test]
    fn test_glob_match_exact() {
        assert!(glob_match("read_file", "read_file"));
        assert!(!glob_match("read_file", "write_file"));
    }

    #[test]
    fn test_glob_match_wildcard() {
        assert!(glob_match("git_*", "git_status"));
        assert!(glob_match("git_*", "git_commit"));
        assert!(!glob_match("git_*", "grep"));
        assert!(glob_match("*_memory_*", "core_memory_read"));
        assert!(glob_match("file(name)?.txt", "file(name)1.txt"));
        assert!(!glob_match("file(name)?.txt", "filename1.txt"));
        assert!(glob_match("*.openai.com", "api.openai.com"));
        assert!(glob_match("中文*测试", "中文123测试"));
        assert!(glob_match("src/**/*.rs", "src/permission/shell_ast.rs"));
        assert!(glob_match("src/**/*.rs", "src/lib.rs"));
        assert!(!glob_match("*.env*", "config/.env.production"));
        assert!(glob_match("**/.env*", "config/.env.production"));
        assert!(glob_match("src/components/*", "src/components/Card.tsx"));
        assert!(!glob_match("src/components/*", "src/components/sub/Card.tsx"));
        assert!(glob_match("src/**/foo/*.rs", "src/a/foo/bar.rs"));
        assert!(!glob_match("src/**/foo/*.rs", "src/a/b/foo/c/bar.rs"));
    }

    #[test]
    fn test_tool_pattern_matches_command() {
        let pat = ToolPermissionPattern::simple("shell")
            .with_commands(vec!["git".into(), "cargo".into(), "npm run *".into()]);
        assert!(pat.matches_command("git status"));
        assert!(pat.matches_command("cargo build"));
        assert!(pat.matches_command("npm run test"));
        assert!(pat.matches_command("npm run"));
        assert!(!pat.matches_command("gitx status"));
        assert!(!pat.matches_command("rm -rf /"));
    }

    #[test]
    fn test_parse_duration_str_safe_on_empty() {
        assert_eq!(parse_duration_str(""), 300);
        assert_eq!(parse_duration_str("15m"), 900);
        assert_eq!(parse_duration_str("2h"), 7200);
        assert_eq!(parse_duration_str("45s"), 45);
        assert_eq!(parse_duration_str("120"), 120);
    }

    #[test]
    fn test_whitelist_entry_valid() {
        let entry = WhitelistEntry::new(
            ToolPermissionPattern::simple("git_*"),
            ApprovalScope::Persistent,
        );
        assert!(entry.is_valid());
    }

    #[test]
    fn test_whitelist_entry_once_consumed() {
        let entry =
            WhitelistEntry::new(ToolPermissionPattern::simple("shell"), ApprovalScope::Once);
        assert!(entry.scope.is_valid(&entry.created_at, &Utc::now()));
    }

    #[test]
    fn test_danger_level_ordering() {
        assert!(DangerLevel::ReadOnly < DangerLevel::ReadWrite);
        assert!(DangerLevel::ReadWrite < DangerLevel::Network);
        assert!(DangerLevel::System < DangerLevel::Destructive);
    }

    #[test]
    fn constrained_invocation_dimensions_fail_closed() {
        let pattern = ToolPermissionPattern::simple("webfetch")
            .with_hosts(vec!["example.com".into()])
            .with_paths(vec!["/safe/**".into()]);
        assert!(!pattern.matches_invocation(
            "webfetch",
            None,
            &[],
            Some("example.com"),
            DangerLevel::Network
        ));
        assert!(!pattern.matches_invocation(
            "webfetch",
            None,
            &["/safe/a"],
            None,
            DangerLevel::Network
        ));
        assert!(!pattern.matches_invocation(
            "webfetch",
            None,
            &["/safe/a", "/unsafe/b"],
            Some("example.com"),
            DangerLevel::Network
        ));
    }

    #[test]
    fn maximum_danger_is_enforced() {
        let mut pattern = ToolPermissionPattern::simple("shell");
        pattern.max_danger = Some(DangerLevel::ReadOnly);
        assert!(pattern.matches_invocation(
            "shell",
            Some("git status"),
            &[],
            None,
            DangerLevel::ReadOnly
        ));
        assert!(!pattern.matches_invocation(
            "shell",
            Some("git status"),
            &[],
            None,
            DangerLevel::System
        ));
    }

    #[test]
    fn approval_scope_deserializes_case_insensitively() {
        let s: ApprovalScope = serde_json::from_str("\"Persistent\"").unwrap();
        assert_eq!(s, ApprovalScope::Persistent);
        let s2: ApprovalScope = serde_json::from_str("\"project\"").unwrap();
        assert_eq!(s2, ApprovalScope::Project);
    }
}
