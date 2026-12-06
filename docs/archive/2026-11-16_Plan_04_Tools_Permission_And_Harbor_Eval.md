# Plan 04: 编码工具链打磨、权限防穿透与 CLI / Harbor 评测闭环修复

> **日期**: 2026-11-16  
> **状态**: Completed (2026-11-16)  
> **预计工作量**: 中大型（建议分 5 个独立 Commit 提交）  
> **并行安全边界（Owned Files）**:
> - `core/src/tools/shell.rs`
> - `core/src/tools/read_file.rs`
> - `core/src/tools/edit.rs`
> - `core/src/tools/grep.rs`
> - `core/src/tools/glob.rs`
> - `core/src/tools/repl.rs`
> - `core/src/runtime/supervisor.rs`
> - `core/src/paths.rs`
> - `core/src/prompt.rs`
> - `core/src/permission/mod.rs`
> - `core/src/permission/rules.rs`
> - `core/src/permission/command_analysis.inc.rs`
> - `core/src/permission/whitelist.rs`
> - `cli/src/main.rs`
> - `cli/src/bootstrap.rs`
> - `cli/src/oneshot.rs`
> - `core/src/eval/runner.rs`
> - `evals/suites/contract_v1/tasks/L4_max_iterations/task.toml`
> - `ageverse_harbor/ageverse_agent.py`
>
> **禁止修改（避免与其他 Plan 冲突）**: `core/src/permission/audit.rs`（Plan 02）、`core/src/context.rs` / `compressor.rs`（Plan 01）、`core/src/client/*`（Plan 03）、`core/src/channel/*`（Plan 05）。

---

## 一、 背景与要解决的核心问题

结合 Terminal-Bench 2.0（Harbor）真实容器失败轨迹与代码审计，当前工具层、权限层、CLI 入口与评测闭环存在以下直接拉低实战通过率与安全性的缺陷：

1. **Harbor / Oneshot 跑完任务后进程卡死不退出**：
   - `cli/src/bootstrap.rs:121-124` 给 `register_tool_fn` 传了空闭包 `move |_reg| {}`（连接了 MCP 子进程却未注册进 Run），且 `cli/src/oneshot.rs` 退出时未调用 `mcp_mgr.lock().await.shutdown_all().await`；`core/src/mcp/transport.rs:34` 子进程继承 `stderr` 句柄导致 Harbor `2>&1 | tee` 永久收不到 EOF；
   - `ageverse_harbor/ageverse_agent.py` 直接上传宿主 `~/.agverse/config.toml`，在评测容器内拉起个人 MCP Server 与 `archival_memory`，且 `exec_as_agent` 读取 `/root/.agverse/config.toml` 有权限隐患、`2>&1 | tee` 缺少 `pipefail`、`oneshot.rs` 将 `Thinking` 打到 `stderr` 与 `Text` 在 `2>&1` 下字节级穿插。
2. **CLI REPL 严重交互 Bug**：
   - `cli/src/main.rs:1012-1014` 调用异步 `state.run_manager.command(..., RunCommand::Approve { ... })` **漏写了 `.await`**，用户按 `y` 批准后工具永远挂死；
   - `cli/src/main.rs` 与 `cli/src/oneshot.rs` 均未处理 `RunEvent::InputRequired`（调 `ask_user` 即死锁），且先 `Start` 后 `subscribe` 存在丢首包竞态。
3. **编码工具硬伤**：
   - `tools/shell.rs:131-137, 239-265`：外层 `tokio::time::timeout` 超时丢弃 `run_shell_supervised` Future，跳过 `supervisor.kill(&child_id)` 导致超时子进程树在后台永久泄漏，且丢弃超时前已产生的报错输出；`supervisor.rs:128` 将 `stdin` 设为 `Stdio::piped()` 却不关闭导致读 `stdin` 命令卡满 60s；结束等待采用 `50ms` sleep 轮询；
   - `tools/read_file.rs:90-96`：在看 `offset`/`limit` 之前一刀切拒绝 `>1MB` 文件，导致连 `hygiene/spill.rs` 落盘的 1~10MB 日志都无法回读；
   - `tools/edit.rs:52-71`：无 CRLF 兼容与空白容错匹配、无 `replace_all`、并发改同名前缀文件（`mod.rs` vs `mod.py`）共用 `mod.tmp.edit` 互相覆盖、且 `rename` 新建临时文件会丢失原脚本 `0755` 可执行权限；
   - `paths.rs:147-193`：`redirect_if_artifact` 按文件名劫持所有 `plan.md`/`PLAN.md`、`task.md` 及任意 `.png/.jpg/.webp/.gif` 到 `~/.agverse/sessions/...`，导致无法正常读写仓库内同名文档与图片；
   - `tools/grep.rs` / `glob.rs`：不遵循 `.gitignore`、单文件无大小上限、满额截断无提示。
4. **`Standard` 模式权限绕过**：
   - `permission/rules.rs:52-105` 与 `permission/mod.rs:524-542` 未校验 `danger <= *rule_danger`，导致 `ls && <任意非 rm 命令>`、`find . -delete`、`cat ~/.ssh/id_rsa` 在 `Standard` 模式免确认自动放行；
   - `command_analysis.inc.rs:14-36` 的 `canonicalize_target` 只解析一层父目录，`write_file("/sandbox/new/../../outside")` 可逃逸 `sandbox_paths`；`whitelist.rs:48-51` 按工具名覆盖旧会话白名单。
5. **契约评测 `contract_v1` 门禁破损与 Prompt 首轮空想**：
   - `L4_max_iterations` 未对齐 `RunFailed` 语义；`eval/runner.rs:395` 超时 `Cancel` 后不等 `RunCancelled` 误报 `hung_no_terminal`，且 `tokens_out` 恒为 `0`；`prompt.rs` 缺少“先探测磁盘文件再推理”的强约束。

---

## 二、 详细实施步骤（Step-by-Step）

### Step 1: 修复 `ShellTool` 超时泄漏、Stdin 阻塞与 50ms 轮询（`shell.rs`, `supervisor.rs`）

1. **关闭非交互 Shell 的 `stdin`（`core/src/runtime/supervisor.rs:128` & `shell.rs:286`）**：
   - 将 `spawn_shell`（及 `run_shell_legacy`）的 `.stdin(...)` 统一改为 `std::process::Stdio::null()`（除非显式需要交互输入），让误触发交互提示的命令立即收到 `EOF` 快速报错而非卡死 60s。
2. **将超时收进 `run_shell_supervised` 内部并保留部分输出（`core/src/tools/shell.rs:130-277`）**：
   - 用共享缓冲区（或按块读取）实时收集 `stdout` 与 `stderr`；
   - 当达到 `timeout_secs` 时：**必须先显式调用 `sup.lock().kill(&child_id)` 杀死整个进程组**，然后返回包含已捕获尾部输出的结构化错误消息：`"[Command timed out after {timeout_secs}s — process group killed]\n--- partial stdout ---\n...\n--- partial stderr ---\n..."`，让模型清楚看到卡在哪一步。
3. **移除 50ms Sleep 轮询**：
   - 为 `SupervisedChild` 提供异步等待机制（例如取出或包装 `tokio::process::Child::wait()`，或在独立监控任务完成时通过 `tokio::sync::oneshot` / `Notify` 通知退出码），消除快命令上的 50ms 轮询尾延迟。

---

### Step 2: 修复 `paths.rs` 文件劫持与升级 `read_file` / `edit` / `grep` / `glob` / `repl`

1. **移除仓库文件误劫持（`core/src/paths.rs:147-193`）**：
   - **仅在 `AgentMode::Plan`**（或显式指定 `~/.agverse/` artifact 协议前缀时）才将相对路径的 `plan.md` / `implementation_plan.md` / `walkthrough.md` / `task.md` 重定向到 session prompt 目录；
   - 在常规 `Build` 模式下，凡指向工作区内的路径（尤其是 `docs/.../PLAN.md` 以及所有 `.png`/`.jpg`/`.jpeg`/`.webp`/`.gif`），**一律解析到真实工作区路径，严禁静默改写到 `~/.agverse/sessions/`**！
2. **`read_file` 支持大文件流式按行切片（`core/src/tools/read_file.rs:90-140`）**：
   - 当文件 `> 1MB`（上限可放宽至 `50MB`）时，不再直接报错退出：使用 `tokio::io::BufReader` 按行流式跳过前 `offset` 行，只读取 `limit`（默认 2,000 行，且单次总返回字节数控制在 `128KB` 以内），并在文件头尾标注总字节数与当前行区间，彻底打通 `tool_spills` 大日志回读。
3. **增强 `edit` 容错、支持 `replace_all` 并保留文件权限（`core/src/tools/edit.rs`）**：
   - Schema 新增可选参数 `"replace_all": {"type": "boolean", "description": "Replace all occurrences instead of requiring a unique match (default: false)"}`；
   - 匹配策略分级：① 精确字节匹配；② 若失败且文件为 `\r\n`（CRLF），将 `old_string` / `new_string` 转为 `\r\n` 后匹配并保持原文件换行符风格；③ 若仍失败，做**行尾空白忽略匹配（trim_end per line）**，唯一命中时自动应用替换；④ 若 `old_string` 每行开头带有类似 `"    12\t"` 的行号前缀，在报错信息中明确提示模型去掉行号前缀；
   - 临时文件名改为 `format!("{}.{}.tmp.edit", resolved_path_str, uuid::Uuid::new_v4().simple())`（不覆盖原扩展名，杜绝并发碰撞）；写入临时文件后读取原文件 `std::fs::metadata(&resolved_path)` 的 `permissions()` 应用到临时文件再 `rename`，完整保留 `0755` 可执行位！
4. **基于 `ignore` crate 重写 `grep` 与 `glob`（`core/src/tools/grep.rs`, `glob.rs`, `core/Cargo.toml`）**：
   - 引入轻量标准的 `ignore` crate（若 `Cargo.toml` 尚未引入则添加 `ignore = "0.4"`）：默认遵守 `.gitignore`（自动跳过 `target/`、`node_modules/`、`.venv/`、`.git/`，但保留 `.github/` 等受版本控制目录）；
   - `grep` 跳过 `> 2MB` 的大体积/二进制文件，单行展示上限 `500` 字符，支持可选 `case_insensitive: bool`，达到上限时明确附加 `"[... truncated at N matches; narrow your pattern or path]"`；
   - `glob` 按文件 `mtime` 降序排列结果，满 `100` 条时附加明确截断提示。
5. **`repl.rs` 移除热路径同步探测（`core/src/tools/repl.rs:374`）**：
   - 若对应语言的持久会话已在运行，直接复用现有会话，跳过 `resolve_interpreter`；首次启动探测放入 `spawn_blocking`。

---

### Step 3: 堵住 `Permission` 自动放行绕过与路径逃逸（`permission/*`）

1. **强制校验 `danger <= rule_danger`（`permission/rules.rs:52`, `permission/mod.rs:524-542`）**：
   - 在 `rules.rs:52` 的内置只读 `shell` 规则上加上 `.with_max_danger(DangerLevel::ReadOnly)`；
   - 在 `permission/mod.rs:524` 匹配 `builtin_rules` 时，增加硬判断：`if danger > *rule_danger { continue; }`！确保任何含 `&&`、`;`、`|`、`>`、`~` 或非只读参数的复合命令（已被判定为 `System` / `ReadWrite` / `Destructive`）绝不会被只读前缀规则放行。
2. **加固命令危险度分析（`permission/command_analysis.inc.rs:67-231`）**：
   - 提取命令名时先剥离路径前缀与引号/反斜杠转义（`/bin/rm`、`"rm"`、`\rm` 统一识别为 `rm`）；`effective_program_index` 跳过 `env`/`nice`/`nohup`/`xargs`/`sudo` 自身的 flag 参数（如 `env -i`、`xargs -0`）；
   - 将 `git reset --hard`、`git clean -f*`、`sh -c` / `bash -c`（递归检查内层命令）纳入高危/需确认范围；
   - 在 `is_readonly_command` 中：若 `find` 含 `-delete` / `-exec` / `-execdir` / `-ok` / `-fprint*`，或 `sed` 含 `-i`，或 `awk` 含 `system(`，或 `rg` 含 `--pre`，一律返回 `false`（非只读）。
3. **修复多级不存在目录的沙箱路径逃逸（`command_analysis.inc.rs:14-36`）**：
   - 重写 `canonicalize_target`：先向上循环找到**第一个真实存在的祖先目录**执行 `std::fs::canonicalize`，再将剩余未创建子路径逐段拼回，过程中做严格词法归一化（遇到 `Component::ParentDir` 弹出栈顶，若试图弹出已 canonicalize 的根或沙箱边界外则保留真实父目录），彻底封死 `/sandbox/nonexistent/../../outside` 穿越；同时在 `invocation_paths` 中纳入 `repl` 的 `"interpreter"` 字段。
4. **修复会话白名单互相覆盖（`permission/whitelist.rs:46-53`）**：
   - `WhitelistManager::add` 去重条件改为比较完整 `(entry.pattern, entry.scope)` 相等（而非仅比较 `tool_pattern`），避免批准 `cargo test` 时把刚批准的 `cargo check` 顶掉。

---

### Step 4: 修复 CLI / Oneshot / Harbor 评测闭环与探索 Prompt（`cli/*`, `eval/*`, `ageverse_harbor/*`, `prompt.rs`）

1. **修复 CLI 三处断路（`cli/src/main.rs`, `bootstrap.rs`, `oneshot.rs`）**：
   - `cli/src/main.rs:1012-1014`：补上 `.await`（更好的是直接调用 `state.run_manager.resolve_approval(Some(&run_id), &prompt_id, choice).await`）；
   - `cli/src/main.rs` 与 `oneshot.rs`：先 `subscribe(&run_id).await` 再发 `RunCommand::Start`；补齐 `RunEvent::InputRequired` 分支（REPL 交互读取用户输入并调 `resolve_input`；Oneshot 模式自动返回非交互说明或默认在 Oneshot 下不注册 `ask_user` 工具）；
   - `cli/src/bootstrap.rs:115-128`：修复空闭包，用快照方式将已连接的 MCP 工具真正注册进每次新建 Run 的 `ToolRegistry`；并在 `oneshot.rs` 结束返回前显式调用 `state.mcp_mgr.lock().await.shutdown_all().await`（同时将 `core/src/mcp/transport.rs:34` 的子进程 `stderr` 改为 `Stdio::null()` 或独立日志管道，禁止继承阻塞外层 `tee`）。
2. **新增 `--isolated` 纯净基准模式并修复 Harbor 适配器**：
   - 在 `cli`（特别是 `oneshot`）新增 `--isolated` 开关：开启后跳过挂载个人 MCP servers、强制 `memory.mode = Stateless`（不注册 `archival_memory_*` / `core_memory_*`）、不注册交互式 `ask_user`、不在 `stderr` 混打裸 `Thinking` 碎片（或提供 `--quiet-thinking` 整块输出避免与 `stdout` 穿插）；
   - 在 `ageverse_harbor/ageverse_agent.py` 中：
     - `_list_config_model_keys` 同时兼容顶层 `[models.<k>]` 与 `[providers.<p>.models.<m>]`；
     - `REMOTE_CONFIG` 改为 `agent` 用户可读路径（如 `/tmp/agverse-config.toml` `chmod 644` 或 `$HOME/.agverse/config.toml`）；
     - 执行命令加上 `--isolated` 与 `bash -o pipefail -c "ageverse ... 2>&1 | tee /logs/agent/ageverse.txt"`；
     - 在 Oneshot 结束时输出一行结构化 usage JSON 摘要，由 `populate_context_post_run` 解析回填 `context.n_input_tokens` / `n_output_tokens` / `n_cache_tokens`。
3. **修复 `eval/runner.rs` 与 `L4_max_iterations`**：
   - `evals/suites/contract_v1/tasks/L4_max_iterations/task.toml` 补上 `expect_harness_fail = true`（对齐 `RunFailed` 终止语义）；
   - `core/src/eval/runner.rs:395-398` 超时发送 `RunCommand::Cancel` 后，给最多 `3s` 宽限期继续接收直到拿到 `RunCancelled` 再 `break`，并用 `RunCompleted`/`RunFailed` 旁新增或扩展的真实 `TokenUsage` 统计 `tokens_in` / `tokens_out` / `cost_usd`；
   - 在 `core/src/prompt.rs` 的 `DEFAULT_PRINCIPLES_CORE` 增加一条明确编码守则：
     > **Inspect before speculating:** When a task references existing files, binaries, data formats, scripts, or test suites in the workspace, inspect them with `read_file` / `glob` / `shell` on Turn 1 BEFORE writing long design analyses or guessing formats. Never spend a turn speculating about file layouts you can check directly.

---

## 三、 验收标准与必写测试（Verification）

1. **`Permission` 安全回归单测**：
   - `Standard` 模式下 `shell("ls && whoami")`、`shell("find . -delete")`、`shell("cat ~/.ssh/id_rsa")`、`/bin/rm -rf /tmp/x` 绝不能返回 `PermissionDecision::Allow`；
   - `sandbox_paths = ["/tmp/sbx"]` 时，`write_file("/tmp/sbx/missing_dir/../../escape.txt")` 必须返回 `PermissionDecision::Deny`。
2. **工具链单测**：
   - `ShellTool` 执行 `sleep 30`（`timeout_secs: 1`）在 1.5s 内返回超时错误、包含超时前已打印的 `partial stdout`，且子进程 PID 已不存在；
   - `ReadFileTool` 对 2MB 文本文件传 `offset: 100, limit: 50` 成功返回第 100–150 行；
   - `EditTool` 编辑 CRLF 文件与 `0755` 脚本文件后，换行符与 `0755` 权限保持不变；
   - `Build` 模式下 `resolve_tool_path("docs/PLAN.md", Some("s1"), Some("p1"), Some("/repo"))` 等于 `"/repo/docs/PLAN.md"`（不再被劫持到 `~/.agverse/sessions`）。
3. **契约评测集全绿门禁**：
   - 运行 `./evals/run_contract.sh` 必须退出码 `0`（`10/10 pass`，`harness_fail_rate == 0%`）！

### 执行验证命令
```bash
cargo test -p agent_core permission
cargo test -p agent_core tools
cargo test -p agent-cli --bin ageverse
./evals/run_contract.sh
```
