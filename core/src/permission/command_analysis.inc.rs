// ── Destructive command detection & path canonicalization ───────────

/// Expand `~` in a path to the user's home directory.
fn expand_tilde(path: &str) -> String {
    crate::util::expand_tilde(path)
}

/// Canonicalize an arbitrary path by walking up to its nearest existing
/// ancestor directory, calling `std::fs::canonicalize` on that ancestor, and
/// lexically normalizing all remaining `.` and `..` components on top of it.
///
/// This prevents multi-level traversal like `/sandbox/missing_dir/../../outside`
/// from escaping `sandbox_paths` and keeps macOS `/tmp` -> `/private/tmp`
/// symlinks consistent even when the leaf or sandbox root does not yet exist.
fn canonicalize_path(path: &Path) -> PathBuf {
    let components: Vec<std::path::Component<'_>> = path.components().collect();
    let mut base = PathBuf::new();
    let mut split_idx = 0usize;

    for idx in (1..=components.len()).rev() {
        let candidate: PathBuf = components[..idx].iter().collect();
        if let Ok(canon) = candidate.canonicalize() {
            base = canon;
            split_idx = idx;
            break;
        }
    }

    for comp in &components[split_idx..] {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                base.pop();
            }
            std::path::Component::Normal(seg) => {
                base.push(seg);
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                base.push(comp.as_os_str());
            }
        }
    }

    base
}

/// Canonicalize a tool target path for sandbox comparison.
fn canonicalize_target(file_path: &str, working_dir: Option<&str>) -> PathBuf {
    let expanded = expand_tilde(file_path);
    let p = Path::new(&expanded);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        working_dir
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
            .join(p)
    };
    canonicalize_path(&abs)
}

/// Normalize a command for destructive-pattern detection: collapse all
/// Unicode whitespace (including tabs, newlines, and non-breaking spaces) to a
/// single ASCII space, and expand the `${IFS}` / `$IFS` shell-variable trick
/// used to split tokens without a literal space (e.g. `rm${IFS}-rf`).
fn normalize_command(cmd: &str) -> String {
    let mut s: String = cmd
        .chars()
        .map(|c| {
            if c.is_whitespace() || c == '\u{00a0}' {
                ' '
            } else {
                c
            }
        })
        .collect();
    s = s.replace("${IFS}", " ");
    s = s.replace("$IFS", " ");
    s
}

/// Strip surrounding quotes, leading backslashes, and leading path components
/// so `/bin/rm`, `"rm"`, `'rm'`, and `\rm` all normalize to `"rm"`.
fn normalize_program_name(token: &str) -> &str {
    let s = token.trim_matches(|c| c == '"' || c == '\'');
    let s = s.trim_start_matches('\\');
    let s = s.rsplit(['/', '\\']).next().unwrap_or(s);
    s.trim_matches(|c| c == '"' || c == '\'').trim_start_matches('\\')
}

/// Programs that merely wrap another command (e.g. `env -i rm -rf /`,
/// `nohup rm`, `xargs -0 rm`, `nice -n 10 rm`). The real target program follows
/// them, possibly after wrapper flags and `VAR=value` assignments.
const COMMAND_WRAPPERS: &[&str] = &[
    "env", "exec", "command", "nohup", "time", "nice", "ionice", "xargs",
];

fn wrapper_flag_takes_value(wrapper: &str, flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    match wrapper {
        "env" => matches!(flag, "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"),
        "nice" => matches!(flag, "-n" | "--adjustment"),
        "ionice" => matches!(flag, "-c" | "-n" | "-p" | "-P" | "-u"),
        "xargs" => matches!(
            flag,
            "-a" | "--arg-file"
                | "-d"
                | "--delimiter"
                | "-E"
                | "-e"
                | "-I"
                | "-L"
                | "-l"
                | "-n"
                | "--max-args"
                | "-P"
                | "--max-procs"
                | "-s"
                | "--max-chars"
                | "-R"
                | "-S"
        ),
        "exec" => flag == "-a",
        "time" => matches!(flag, "-o" | "--output" | "-f" | "--format"),
        _ => false,
    }
}

/// Return the index of the effective program in a sub-command's token list,
/// skipping wrapper prefixes, wrapper flags, and `VAR=value` env assignments.
fn effective_program_index(tokens: &[&str]) -> Option<usize> {
    let mut i = 0;
    while i < tokens.len() {
        let prog_lower = normalize_program_name(tokens[i]).to_ascii_lowercase();
        if COMMAND_WRAPPERS.contains(&prog_lower.as_str()) {
            i += 1;
            while i < tokens.len() {
                let t = tokens[i];
                if t == "--" {
                    i += 1;
                    break;
                }
                if t.starts_with('-') {
                    let takes_val = wrapper_flag_takes_value(prog_lower.as_str(), t);
                    i += 1;
                    if takes_val && i < tokens.len() {
                        i += 1;
                    }
                    continue;
                }
                if prog_lower == "env" && !t.starts_with('-') && t.contains('=') {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        // `VAR=value` assignment (env-style), but not flags like `-i`.
        if !tokens[i].starts_with('-') && tokens[i].contains('=') {
            i += 1;
            continue;
        }
        break;
    }
    (i < tokens.len()).then_some(i)
}

fn is_git_destructive(args: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "-C" || a == "-c" || a == "--git-dir" || a == "--work-tree" || a == "--namespace" {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let Some(&subcmd) = args.get(i) else {
        return false;
    };
    let rest = &args[i + 1..];
    match subcmd.to_ascii_lowercase().as_str() {
        "reset" => rest.iter().copied().any(|a| a == "--hard" || a == "--merge"),
        "clean" => rest.iter().copied().any(|a| {
            a == "--force"
                || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('f'))
        }),
        _ => false,
    }
}

/// Whether a (program, args) pair is destructive on its own.
fn is_destructive_tokens(prog: &str, args: &[&str]) -> bool {
    if prog == "mkfs" || prog.starts_with("mkfs.") || prog == "mke2fs" {
        return true;
    }
    match prog {
        "rm" | "rmdir" | "del" | "deltree" | "unlink" | "shred" => true,
        "dd" | "fdisk" | "format" | "parted" | "wipefs" => true,
        "shutdown" | "reboot" | "halt" | "poweroff" | "init" | "telinit" => true,
        // Privilege escalation — always treat as destructive.
        "sudo" | "doas" | "pkexec" | "su" | "runuser" | "newgrp" => true,
        // Namespace/container escape primitives.
        "nsenter" | "unshare" | "chroot" => true,
        "git" => is_git_destructive(args),
        "chmod" => args.iter().copied().any(|a| {
            let a = a.trim_start_matches('-');
            a == "777" || a == "0777" || a == "a+rwx" || a == "a=rwx" || a == "u+rwx,go+rwx"
        }),
        "chown" | "chgrp" => args
            .iter()
            .copied()
            .any(|a| a == "-R" || a == "-r" || a.starts_with("--recursive")),
        "install" => {
            let mut iter = args.iter().copied();
            while let Some(a) = iter.next() {
                if a == "-m" {
                    if let Some(mode) = iter.next() {
                        let m = mode.trim_start_matches('0');
                        if m == "777" || mode == "a+rwx" || mode == "a=rwx" {
                            return true;
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

/// Extract inner command payload from `sh -c "..."` / `bash -c '...'` invocations.
fn extract_shell_c_payload(sub: &str, args: &[&str]) -> Option<String> {
    let c_pos = args.iter().position(|a| {
        *a == "-c"
            || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('c'))
    })?;
    let flag_tok = args[c_pos];
    // Find the flag token in `sub` and take the remaining command text after it.
    let flag_byte = sub.find(flag_tok)?;
    let rest = sub[flag_byte + flag_tok.len()..].trim();
    if rest.is_empty() {
        return None;
    }
    let unquoted = if (rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2)
        || (rest.starts_with('\'') && rest.ends_with('\'') && rest.len() >= 2)
    {
        &rest[1..rest.len() - 1]
    } else {
        rest
    };
    Some(unquoted.to_string())
}

/// Check if a command string is destructive.
///
/// This is deliberately conservative (false-positives preferred over
/// false-negatives): it inspects every sub-command in a pipeline/sequence,
/// normalizes whitespace, `$IFS`, path prefixes, and quoting/backslashes, skips
/// wrapper prefixes and wrapper flags like `env -i`/`nice -n 10`/`xargs -0`,
/// and recursively inspects `sh -c`/`bash -c` payloads.
pub fn is_readonly_command(cmd: &str, sandbox_paths: &[std::path::PathBuf]) -> bool {
    // Reject embedded newlines before whitespace normalization turns them into spaces.
    if cmd.contains('\n') || cmd.contains('\r') {
        return false;
    }
    let lower = normalize_command(cmd).to_lowercase();

    // Any shell metacharacters indicate potentially complex/unsafe commands.
    // E.g. >, >>, <, |, &, ;, $(, `
    if lower.contains('>')
        || lower.contains('<')
        || lower.contains('|')
        || lower.contains('&')
        || lower.contains(';')
        || lower.contains('`')
        || lower.contains("$(")
    {
        return false;
    }

    let tokens: Vec<&str> = lower.split_whitespace().collect();
    if let Some(idx) = effective_program_index(&tokens) {
        let prog = normalize_program_name(tokens[idx]);
        let readonly_programs = [
            "ls", "cat", "echo", "pwd", "grep", "find", "rg", "head", "tail", "less", "more",
            "wc", "stat", "file", "which", "whereis", "whoami", "id", "groups", "uname",
            "date", "cal", "uptime", "w", "who", "du", "df", "ps", "top", "htop", "env",
            "printenv", "diff", "cmp", "tree", "sed", "awk",
            // PowerShell (Windows) — lowercase because `lower` is normalized
            "get-childitem", "gci", "dir", "get-content", "gc", "get-location", "gl",
            "select-string", "sls", "test-path", "get-item", "gi", "get-process", "gps",
            "get-date", "measure-object", "write-output", "write-host",
        ];

        if readonly_programs.contains(&prog) {
            let args = &tokens[idx + 1..];

            if prog == "find"
                && args.iter().copied().any(|arg| {
                    arg == "-delete"
                        || arg == "-exec"
                        || arg == "-execdir"
                        || arg == "-ok"
                        || arg == "-okdir"
                        || arg.starts_with("-fprint")
                        || arg.starts_with("-fls")
                })
            {
                return false;
            }

            if (prog == "sed" || prog == "awk")
                && args.iter().copied().any(|arg| {
                    arg.starts_with("--in-place")
                        || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('i'))
                })
            {
                return false;
            }

            if prog == "awk" {
                let joined = args.join(" ");
                if joined.contains("system(") || joined.contains("system (") {
                    return false;
                }
            }

            if prog == "rg"
                && args.iter().copied().any(|arg| {
                    arg == "--pre"
                        || arg.starts_with("--pre=")
                        || arg == "--pre-glob"
                        || arg.starts_with("--pre-glob=")
                })
            {
                return false;
            }

            // Ensure no arguments try to read outside the sandbox via absolute paths or parent dirs.
            for raw_arg in args {
                let arg = raw_arg.trim_matches(|c| c == '"' || c == '\'');
                let val = if arg.starts_with('-') {
                    match arg.split_once('=') {
                        Some((_, v)) => v.trim_matches(|c| c == '"' || c == '\''),
                        None => continue,
                    }
                } else {
                    arg
                };

                if val.contains("/../")
                    || val == ".."
                    || val.starts_with("../")
                    || val.ends_with("/..")
                    || val.starts_with('~')
                {
                    return false;
                }

                if val.starts_with('/') {
                    let target = canonicalize_path(Path::new(val));
                    let allowed = sandbox_paths
                        .iter()
                        .any(|sandbox| target.starts_with(canonicalize_path(sandbox)));
                    if !allowed {
                        return false;
                    }
                }
            }
            return true;
        }
    }
    false
}

pub fn is_destructive_command(cmd: &str) -> bool {
    is_destructive_command_depth(cmd, 0)
}

fn is_destructive_command_depth(cmd: &str, depth: usize) -> bool {
    if depth > 4 {
        return true;
    }
    let normalized = normalize_command(cmd);
    let lower = normalized.to_lowercase();

    // Fork bomb.
    if lower.contains(":(){") || lower.contains(":|:&") {
        return true;
    }
    // Writing to a block device (cat foo > /dev/sda, dd … of=/dev/nvme0n1).
    let block_device =
        lower.contains("/dev/sd") || lower.contains("/dev/nvme") || lower.contains("/dev/disk");
    if block_device && (lower.contains('>') || lower.contains("of=")) {
        return true;
    }

    // Inspect each sub-command (split on `;`, `|`, `&`, newline), preserving case
    // for case-sensitive wrapper flags (`-C` vs `-c`, `-P` vs `-p`).
    for sub in normalized.split([';', '\n', '|', '&']) {
        let sub = sub.trim();
        if sub.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = sub.split_whitespace().collect();
        if let Some(idx) = effective_program_index(&tokens) {
            let prog = normalize_program_name(tokens[idx]).to_ascii_lowercase();
            let args = &tokens[idx + 1..];
            if is_destructive_tokens(&prog, args) {
                return true;
            }
            if matches!(
                prog.as_str(),
                "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash"
            ) && let Some(inner) = extract_shell_c_payload(sub, args)
                && is_destructive_command_depth(&inner, depth + 1)
            {
                return true;
            }
        }
    }
    false
}

/// Guard prefix-based `Allow` rules (config rules and whitelist entries) against
/// compound-command injection such as `ls && curl` or `cargo check; rm -rf /`.
pub(super) fn shell_pattern_allows_safely(
    pattern: &ToolPermissionPattern,
    tool_name: &str,
    command: Option<&str>,
    danger: DangerLevel,
) -> bool {
    if !crate::runtime::platform_shell::is_shell_tool(tool_name) {
        return true;
    }
    let Some(ref prefixes) = pattern.commands else {
        return true;
    };
    let Some(raw_cmd) = command else {
        return false;
    };
    let cmd = raw_cmd.trim();

    // Exact match to an approved command string is always honored.
    if prefixes.iter().any(|p| cmd == p.trim()) {
        return true;
    }

    // Prefix match must never elevate a Destructive command unless explicitly permitted.
    if danger == DangerLevel::Destructive && pattern.max_danger != Some(DangerLevel::Destructive) {
        return false;
    }

    // Ensure the trailing suffix after any matching prefix introduces no shell
    // chaining, redirection, or command substitution metacharacters.
    for prefix in prefixes {
        let p = prefix.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(suffix) = cmd.strip_prefix(p)
            && (suffix.starts_with(' ') || suffix.starts_with('\t'))
        {
            let has_injection = suffix.contains("&&")
                || suffix.contains("||")
                || suffix.contains(';')
                || suffix.contains('|')
                || suffix.contains('`')
                || suffix.contains("$(")
                || suffix.contains('\n')
                || suffix.contains('\r')
                || suffix.contains('>')
                || suffix.contains('<');
            if !has_injection {
                return true;
            }
        }
    }

    false
}

// ── Tests ───────────────────────────────────────────────────────────
