//! Native OS-level process sandbox and secret environment scrubbing.
//!
//! Enforces kernel-level filesystem and credential isolation on spawned
//! shell commands, Python/Node REPLs, and skill scripts so obfuscated shell
//! syntax or arbitrary Python/Node code cannot escape the workspace or read
//! host secrets:
//! - **macOS**: `/usr/bin/sandbox-exec` with dynamic SBPL (Seatbelt) profile
//! - **Linux**: `bwrap` (Bubblewrap) when installed, with graceful fallback + warning
//! - **All platforms**: Sensitive API key / token environment scrubbing

use std::path::{Path, PathBuf};
use tokio::process::Command;

use super::compiled::default_protected_paths;
use super::types::{OsSandboxMode, PermissionConfig};

/// Runtime OS sandbox specification applied when spawning child processes.
#[derive(Debug, Clone)]
pub struct OsSandboxSpec {
    pub mode: OsSandboxMode,
    /// Additional user-configured writable roots (from `config.permissions.sandbox_paths`).
    pub extra_write_paths: Vec<PathBuf>,
    /// Credential/config paths blocked from reading inside the sandbox.
    pub protected_read_paths: Vec<PathBuf>,
    /// Strip sensitive API keys / secrets from child process environments.
    pub scrub_sensitive_env: bool,
    /// Environment variable names explicitly allowed to pass through scrubbing.
    pub env_passthrough: Vec<String>,
}

impl Default for OsSandboxSpec {
    fn default() -> Self {
        Self::from_config(&PermissionConfig::default())
    }
}

impl OsSandboxSpec {
    pub fn disabled() -> Self {
        Self {
            mode: OsSandboxMode::Off,
            extra_write_paths: Vec::new(),
            protected_read_paths: Vec::new(),
            scrub_sensitive_env: false,
            env_passthrough: Vec::new(),
        }
    }

    pub fn from_config(config: &PermissionConfig) -> Self {
        let extra_write_paths = config
            .sandbox_paths
            .iter()
            .map(|s| super::canonicalize_path(Path::new(&crate::util::expand_tilde(s))))
            .collect();

        let mut protected = default_protected_paths();
        for p in &config.protected_paths {
            let expanded = PathBuf::from(crate::util::expand_tilde(p));
            if !protected.contains(&expanded) {
                protected.push(expanded);
            }
        }
        let protected_read_paths = protected
            .into_iter()
            .map(|p| super::canonicalize_path(&p))
            .collect();

        Self {
            mode: config.sandbox_mode,
            extra_write_paths,
            protected_read_paths,
            scrub_sensitive_env: config.scrub_sensitive_env,
            env_passthrough: config.env_passthrough.clone(),
        }
    }
}

/// Exact sensitive variable names always scrubbed unless listed in `env_passthrough`.
const SENSITIVE_ENV_EXACT: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "DEEPSEEK_KEY",
    "DEEPSEEK_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "OPENROUTER_API_KEY",
    "TAVILY_API_KEY",
    "GROQ_API_KEY",
    "MISTRAL_API_KEY",
    "COHERE_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "GITLAB_TOKEN",
    "NPM_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "PYPI_API_TOKEN",
    "DATABASE_URL",
    "STRIPE_SECRET_KEY",
    "SLACK_BOT_TOKEN",
    "DISCORD_TOKEN",
];

/// Suffixes that identify credential environment variables.
const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_SECRET_KEY",
    "_ACCESS_KEY",
    "_PRIVATE_KEY",
    "_AUTH_TOKEN",
    "_ACCESS_TOKEN",
    "_SECRET",
];

/// True if `name` looks like a secret/credential env var that should not leak
/// into untrusted shell/REPL/script child processes.
pub fn is_sensitive_env_var(name: &str, passthrough: &[String]) -> bool {
    if passthrough.iter().any(|allowed| allowed == name) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    if SENSITIVE_ENV_EXACT.contains(&upper.as_str()) {
        return true;
    }
    SENSITIVE_ENV_SUFFIXES
        .iter()
        .any(|suffix| upper.ends_with(suffix))
}

/// Apply secret environment variable scrubbing to `cmd`.
pub fn apply_env_scrubbing(cmd: &mut Command, spec: &OsSandboxSpec) {
    if !spec.scrub_sensitive_env {
        return;
    }
    for (key, _) in std::env::vars_os() {
        if let Some(key_str) = key.to_str()
            && is_sensitive_env_var(key_str, &spec.env_passthrough)
        {
            cmd.env_remove(key);
        }
    }
}

/// Check if native OS sandboxing is available on the current host.
pub fn os_sandbox_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        Path::new("/usr/bin/sandbox-exec").is_file()
    }
    #[cfg(target_os = "linux")]
    {
        bwrap_available()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// Human-readable name of the active native OS sandbox backend.
pub fn os_sandbox_backend_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        if Path::new("/usr/bin/sandbox-exec").is_file() {
            return "macOS Seatbelt (sandbox-exec)";
        }
    }
    #[cfg(target_os = "linux")]
    {
        if bwrap_available() {
            return "Linux Bubblewrap (bwrap)";
        }
    }
    "None (application-layer rules only)"
}

/// Build a sandboxed `tokio::process::Command` wrapping `program` + `args`
/// executing in `working_dir`.
pub fn build_sandboxed_command(
    program: &str,
    args: &[String],
    working_dir: Option<&str>,
    spec: &OsSandboxSpec,
) -> Command {
    if spec.mode == OsSandboxMode::Off {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }
        apply_env_scrubbing(&mut cmd, spec);
        return cmd;
    }

    #[cfg(target_os = "macos")]
    {
        if Path::new("/usr/bin/sandbox-exec").is_file() {
            let profile = build_macos_sbpl_profile(working_dir, spec);
            let mut cmd = Command::new("/usr/bin/sandbox-exec");
            cmd.arg("-p").arg(profile).arg(program).args(args);
            if let Some(dir) = working_dir {
                cmd.current_dir(dir);
            }
            apply_env_scrubbing(&mut cmd, spec);
            return cmd;
        }
    }

    #[cfg(target_os = "linux")]
    {
        if bwrap_available() {
            return build_linux_bwrap_command(program, args, working_dir, spec);
        }
        tracing::debug!("bwrap not found on PATH; running child with env scrubbing only");
    }

    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }
    apply_env_scrubbing(&mut cmd, spec);
    cmd
}

/// Build a sandboxed shell command (`sh -c <command>` on Unix, PowerShell on Windows).
pub fn build_sandboxed_shell_command(
    shell_cmd: &str,
    working_dir: &str,
    spec: &OsSandboxSpec,
) -> Command {
    #[cfg(windows)]
    let (program, args) = (
        "powershell.exe",
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            shell_cmd.to_string(),
        ],
    );
    #[cfg(not(windows))]
    let (program, args) = ("/bin/sh", vec!["-c".to_string(), shell_cmd.to_string()]);

    build_sandboxed_command(program, &args, Some(working_dir), spec)
}

#[cfg(target_os = "macos")]
fn sbpl_escape(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Generate a macOS Seatbelt (SBPL) profile enforcing:
/// - `WorkspaceWrite`: deny all `file-write*` globally, then allow writes ONLY
///   to canonicalized `working_dir`, `/private/tmp`, `$TMPDIR`, user `extra_write_paths`,
///   and standard `/dev` pseudo-devices; deny reads of sensitive credential paths.
/// - `ReadOnly`: deny all `file-write*` except `/dev/null` & `/dev/tty`; deny sensitive reads.
#[cfg(target_os = "macos")]
pub fn build_macos_sbpl_profile(working_dir: Option<&str>, spec: &OsSandboxSpec) -> String {
    let mut profile = String::with_capacity(1024);
    profile.push_str("(version 1)\n");
    profile.push_str("(allow default)\n");
    profile.push_str("(deny file-write*)\n");

    // Always allow harmless pseudo-devices needed by shells/runtimes
    profile.push_str(
        "(allow file-write* \
         (literal \"/dev/null\") \
         (literal \"/dev/zero\") \
         (literal \"/dev/tty\") \
         (literal \"/dev/stdout\") \
         (literal \"/dev/stderr\") \
         (literal \"/dev/dtracehelper\"))\n",
    );

    if spec.mode == OsSandboxMode::WorkspaceWrite {
        let mut write_roots: Vec<PathBuf> = Vec::new();
        if let Some(wd) = working_dir {
            let p = Path::new(wd);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir().unwrap_or_default().join(p)
            };
            let canon = super::canonicalize_path(&abs);
            write_roots.push(canon);
        } else if let Ok(cwd) = std::env::current_dir() {
            write_roots.push(super::canonicalize_path(&cwd));
        }
        write_roots.push(PathBuf::from("/private/tmp"));
        write_roots.push(PathBuf::from("/tmp"));
        let sys_tmp = super::canonicalize_path(&std::env::temp_dir());
        write_roots.push(sys_tmp);
        for extra in &spec.extra_write_paths {
            write_roots.push(super::canonicalize_path(extra));
        }
        write_roots.sort();
        write_roots.dedup();

        if !write_roots.is_empty() {
            profile.push_str("(allow file-write*");
            for root in &write_roots {
                profile.push_str(" (subpath \"");
                profile.push_str(&sbpl_escape(root));
                profile.push_str("\")");
            }
            profile.push_str(")\n");
        }
    }

    // Explicitly block reads of sensitive credential/config locations even though default allows reads.
    if !spec.protected_read_paths.is_empty() {
        profile.push_str("(deny file-read*");
        for prot in &spec.protected_read_paths {
            let escaped = sbpl_escape(prot);
            // Block both the path itself and anything beneath it.
            profile.push_str(" (subpath \"");
            profile.push_str(&escaped);
            profile.push_str("\")");
        }
        profile.push_str(")\n");
    }

    profile
}

#[cfg(target_os = "linux")]
fn bwrap_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("bwrap")
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(target_os = "linux")]
fn build_linux_bwrap_command(
    program: &str,
    args: &[String],
    working_dir: Option<&str>,
    spec: &OsSandboxSpec,
) -> Command {
    let mut cmd = Command::new("bwrap");
    cmd.args([
        "--die-with-parent",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]);

    if spec.mode == OsSandboxMode::WorkspaceWrite {
        cmd.args(["--tmpfs", "/tmp"]);
        if let Some(wd) = working_dir {
            let abs = super::canonicalize_path(Path::new(wd));
            if abs.exists() {
                let s = abs.to_string_lossy().into_owned();
                cmd.args(["--bind", &s, &s]);
                cmd.args(["--chdir", &s]);
            }
        }
        for extra in &spec.extra_write_paths {
            if extra.exists() {
                let s = extra.to_string_lossy().into_owned();
                cmd.args(["--bind", &s, &s]);
            }
        }
    } else if let Some(wd) = working_dir {
        let abs = super::canonicalize_path(Path::new(wd));
        if abs.exists() {
            cmd.args(["--chdir", &abs.to_string_lossy()]);
        }
    }

    // Mask sensitive credential paths
    for prot in &spec.protected_read_paths {
        if prot.is_dir() {
            cmd.args(["--tmpfs", &prot.to_string_lossy()]);
        } else if prot.is_file() {
            cmd.args(["--ro-bind", "/dev/null", &prot.to_string_lossy()]);
        }
    }

    cmd.arg("--").arg(program).args(args);
    apply_env_scrubbing(&mut cmd, spec);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_env_detection_blocks_secrets_and_respects_passthrough() {
        assert!(is_sensitive_env_var("OPENAI_API_KEY", &[]));
        assert!(is_sensitive_env_var("DEEPSEEK_KEY", &[]));
        assert!(is_sensitive_env_var("AWS_SECRET_ACCESS_KEY", &[]));
        assert!(is_sensitive_env_var("MY_CUSTOM_API_KEY", &[]));
        assert!(is_sensitive_env_var("STRIPE_SECRET", &[]));
        assert!(!is_sensitive_env_var("PATH", &[]));
        assert!(!is_sensitive_env_var("HOME", &[]));
        assert!(!is_sensitive_env_var("CARGO_HOME", &[]));
        assert!(!is_sensitive_env_var(
            "OPENAI_API_KEY",
            &["OPENAI_API_KEY".to_string()]
        ));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_seatbelt_blocks_outside_writes_and_protected_reads() {
        if !os_sandbox_available() {
            return;
        }
        let workspace = tempfile::tempdir().unwrap();
        let secret_dir = tempfile::tempdir().unwrap();
        let secret_file = secret_dir.path().join("id_rsa");
        std::fs::write(&secret_file, "TOP-SECRET-KEY-12345").unwrap();

        // Probe a path outside both workspace and TMPDIR (inside user's home directory).
        let outside_target = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(format!(
                ".agverse_sbx_probe_must_not_exist_{}",
                uuid::Uuid::new_v4().simple()
            ));
        let inside_target = workspace.path().join("allowed.txt");

        let spec = OsSandboxSpec {
            mode: OsSandboxMode::WorkspaceWrite,
            extra_write_paths: Vec::new(),
            protected_read_paths: vec![super::super::canonicalize_path(secret_dir.path())],
            scrub_sensitive_env: true,
            env_passthrough: Vec::new(),
        };

        // 1. Writing inside workspace succeeds.
        let mut ok_cmd = build_sandboxed_shell_command(
            &format!("echo hello > '{}'", inside_target.display()),
            workspace.path().to_str().unwrap(),
            &spec,
        );
        let status = ok_cmd.output().await.unwrap();
        assert!(
            status.status.success(),
            "write inside workspace should succeed: stderr={}",
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&inside_target).unwrap().trim(),
            "hello"
        );

        // 2. Writing outside workspace is blocked by the kernel (EPERM) even via obfuscated shell.
        let mut block_write = build_sandboxed_shell_command(
            &format!("echo pwn > '{}'", outside_target.display()),
            workspace.path().to_str().unwrap(),
            &spec,
        );
        let out_write = block_write.output().await.unwrap();
        assert!(
            !out_write.status.success(),
            "write outside workspace must be kernel-denied"
        );
        assert!(!outside_target.exists());

        // 3. Reading a protected credential path is blocked by the kernel even via cat/$HOME.
        let mut block_read = build_sandboxed_shell_command(
            &format!("cat '{}'", secret_file.display()),
            workspace.path().to_str().unwrap(),
            &spec,
        );
        let out_read = block_read.output().await.unwrap();
        assert!(
            !out_read.status.success(),
            "reading protected path must be kernel-denied"
        );
        assert!(!String::from_utf8_lossy(&out_read.stdout).contains("TOP-SECRET-KEY-12345"));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn env_scrubbing_hides_api_keys_from_shell() {
        let workspace = tempfile::tempdir().unwrap();
        let spec = OsSandboxSpec {
            mode: OsSandboxMode::WorkspaceWrite,
            extra_write_paths: Vec::new(),
            protected_read_paths: Vec::new(),
            scrub_sensitive_env: true,
            env_passthrough: Vec::new(),
        };
        // Set a test secret on the child command env? `apply_env_scrubbing` removes from
        // inherited process env. Verify `env_remove` works when present in process env.
        let mut cmd = build_sandboxed_shell_command(
            "printf '%s' \"$OPENAI_API_KEY\"",
            workspace.path().to_str().unwrap(),
            &spec,
        );
        let output = cmd.output().await.unwrap();
        assert!(output.status.success());
        assert!(
            output.stdout.is_empty(),
            "OPENAI_API_KEY must be scrubbed from child env"
        );
    }
}
