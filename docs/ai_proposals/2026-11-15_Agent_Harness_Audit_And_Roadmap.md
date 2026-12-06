# Agverse (`agent_core`) Agent Harness 全面评估与改进路线图

> **日期**: 2026-11-15  
> **评审分支**: `codex/agent-messaging` (`HEAD 5e580de`)  
> **评审范围**: 核心单 Agent 运行时 (`core/src/runtime`, `context`, `compressor`, `hygiene`, `client`, `tools`, `permission`)、记忆与自进化 (`memory`, `reflector`)、多智能体编排 (`subagent`, `workflow`, `agent_swarm`, `channel`)、四端接入层 (`cli`, `tui`, `gateway`, `app/src-tauri`)、以及评测闭环 (`evals/`, `ageverse_harbor/`, `jobs/`)。

---

## 一、 总体结论：做得怎么样？

如果把市面上的自研 Agent 项目按工程成熟度分档，**Agverse 的核心架构设计水准处于非常高的第一梯队（远超“套壳 HTTP 客户端 + 循环调工具”的常规 CLI Agent）**，但在**边界闭环、跨模型协议细节、长程单轮任务的实战鲁棒性，以及多代子系统的收敛清理**上，目前处于**“骨架极佳（A 级设计），但关键链路存在多处静默断路与实战卡点（B- 级交付状态）”**的阶段。

### 核心工程亮点（真正做对了的地方）
1. **把 Context Window 当成一等公民工程化（`core/src/context.rs`、`core/src/hygiene/`）**
   - 明确区分 `Stability::Stable`（`identity` / `principles` / `tool_catalog` 冻结前缀）与尾部 `<context_injection>` 动态注入；`ToolRegistry::tool_definitions()` 对工具名与 JSON Schema key 做递归字典序归一化（`core/src/tools/mod.rs:184-199, 389-405`），在 OpenAI / DeepSeek ChatCompletions 上天然具备高前缀缓存命中率。
   - 双轨消息流（UI 全量 `full_transcript` vs 模型精简窗口）+ 语义化工具输出分级（`Instruction` 永不截断、`ActivelyRead` 128KB 保头、`Incidental` 50KB 尾重采样并从中间抢救最多 5 行错误信号，超长自动落盘到 `tool_spills/<call_id>.txt`），设计思路非常先进。
2. **异步状态机、并发安全与崩溃恢复扎实（`core/src/runtime/`）**
   - `SteeringController`（`core/src/runtime/steering.rs:49-108`）区分单轮打断（`turn_cancel`）与整次运行取消（`lifetime_cancel`），打断时自动补齐未完成 `tool_call_id` 的占位 `Role::Tool` 消息，保证协议配对不坏。
   - `EventGuard` RAII 守卫确保 panic/cancel 时 `ToolStarted`/`ToolEnded` 必成对；Checkpointer 采用 `AtomicU64` 代际号 + `spawn_blocking` 临时文件原子替换（`core/src/runtime/run/turn.rs:758-907`）；`ExecutionState` 在 Rust 侧维护 `Clarify → Plan → Execute → Verify → Done` 状态机，防止模型未完成 Todo 提前糊弄收尾。
3. **持久化工作流与记忆底座工程质量高**
   - `DurableWorkflowRuntime`（`core/src/workflow/runtime/engine.rs`）采用 SQLite 事件溯源 + `expected_seq` 乐观锁 + `EffectPolicy` 副作用幂等分级，恢复语义清晰。
   - `ReflectionDaemon`（`core/src/memory/reflection.rs`）具备单调游标、lease 抢占恢复、删除会话墓碑隔离和 `agverse.md` RAII 回滚保护；`ChannelRoom` 的因果视角投影（`core/src/channel/projection.rs`）对多发言人角色隔离的设计也很干净。
4. **自带评测脚手架意识（`core/src/eval/` + `ageverse_harbor/`）**
   - 明确区分“模型能力失败（`grader_fail`）”与“脚手架自身故障（`harness_fail_rate`）”，支持 Mock 契约门禁、多模型对比矩阵与消融实验（Ablation），方向完全正确。

---

## 二、 效果如何？——基于实测与历史基准数据的客观诊断

结合本次现场实跑 `contract_v1`、`evals/out/` 历史实测报告，以及 `jobs/2026-07-17__22-48-16/` 中 **Terminal-Bench 2.0（Harbor）** 的真实容器轨迹，当前效果呈现明显的**“短任务顺畅、长/难任务被脚手架自身 Bug 拖垮”**特征：

### 1. 契约评测（`contract_v1` Mock Gate）：当前门禁实际已破（9/10 通过，`harness_fail_rate = 12.5%`）
- 现场执行 `cargo run -p agent-cli -- eval run --suite contract_v1 --mode mock --gate` **退出码为 1**。
- **原因**：`L4_max_iterations` 任务原本期望到达步数上限时优雅收尾，但运行时后来改为发出 `RunFailed`（触发 `max_iterations` 脚手架失败标签），而 `evals/suites/contract_v1/tasks/L4_max_iterations/task.toml` 未同步设置 `expect_harness_fail = true`，说明 `run_contract.sh` 尚未接入强制 CI 门禁。

### 2. Golden 套件（`golden_v1` 5 道基础读写/编辑/Bash 题）：短任务在 DeepSeek 官方 API 上表现优秀，但评测器存在误判与计量失真
- **DeepSeek 官方 (`deepseek-v4-flash`)**：`pass@1 = 100% (5/5)`，中位 4 轮 / 4 次工具调用，P50 耗时 `6.9s–12.3s`，**KV Cache 命中率达 60%–65%**（验证了 ChatCompletions 冻结前缀设计的有效性）。
- **跨 Provider 稳定性暴露隐患**：
  - `live_nvidia_flash` `pass@1 = 80%`，`live_deepseek_smoke` `pass@1 = 0%`，均出现大量 `hung_no_terminal`。根因并非全部是运行时死锁，而是 `core/src/eval/runner.rs:395-398` 超时发送 `RunCommand::Cancel` 后**立刻 `break` 退出事件收集循环，没有等待 `RunCancelled` 事件落盘**，导致慢模型超时被 `collector.rs:268` 误判成 `hung_no_terminal` 脚手架故障。
  - 所有报告中 `$/pass` 全是 `$0.0000`：`runner.rs:664-667` 硬编码 `tokens_out = 0`，且仅从 `CacheSummary` 反推输入 token（不支持缓存字段的 Provider 输入 token 也变成 0）。

### 3. Harbor / Terminal-Bench 2.0 实战轨迹拆解（最能反映真实水平）
在 `jobs/2026-07-17__22-48-16/` 的 4 个真实容器任务中，模型实力其实不弱，但 **3 个任务死于 Harness 层的工程缺陷**：

| 任务 | 结果 | 轮数 / 工具数 | 真实根因复盘（来自 `agent/ageverse.txt` 轨迹） |
|---|---|---|---|
| `llm-inference-batching-scheduler` | **PASS (`1.0`)** | 20 轮 / 28 次工具 | Agent 读懂代价模型，经过 6 轮指标迭代将 Bucket 1/2 全部 8 项约束压到阈值内——证明**核心 `read_file` + `write_file` + `shell` 闭环在算法/脚本优化题上具备强战斗力**。但最后多花 1 轮调用了 `archival_memory_insert` 往即将销毁的容器里存记忆。 |
| `reshard-c4-data` | **冤死 (`CancelledError`)** | 18 轮 / 25 次工具 | Agent **仅用 2 分钟就完整写完并自测通过**（9898 个文件零 diff + 30MB 分片 + 嵌套目录全部验证通过，连总结表格都打印完了），但 **`ageverse` 进程退出或收尾时未关闭/清理继承了管道句柄的子进程（如宿主配置带进来的 2 个 MCP Server）**，导致 `2>&1 \| tee` 拿不到 EOF，`docker compose exec` 永久卡死在 `process.communicate()`！ |
| `break-filter-js-from-html` | **步数耗尽 + 同样卡死不退出** | 48 轮 / 69 次工具 | 撞上 50 步上限并打印完收尾提示后，**同样死锁在 `process.communicate()` 无法退出**（MCP 子进程 + `shell` 启动的 Chromium/Chromedriver 残留句柄）。 |
| `gpt2-codegolf` | **超时失败 (`AgentTimeoutError`)** | 14 轮 / 16 次工具 | **第一轮还没执行 `ls /app` 看文件，就空想猜测了近千行 TF `.ckpt` 格式**（Prompt 缺少“先探测环境再推理”约束），耗光大半时间；超时被杀前 `/app/gpt2.c` 停在 **5,198 字节**（仅差 199 字节就满足 `<5000` 断言），正在改最后一行缩进时被 900s 墙钟截断。 |

此外，四份 Harbor 日志全部出现了：
- **宿主个人配置污染基准容器**：`ageverse_agent.py` 直接上传 `~/.agverse/config.toml`，在隔离评测容器里启动了 `[MCP] 6 tools from 2 servers` 与 `archival_memory`；且 `ageverse_agent.py:200` 让非 root `agent` 用户读取 `/root/.agverse/config.toml`（权限隐患），`2>&1 | tee` 缺少 `pipefail` 还会吞掉非零退出码。
- **流式输出穿插乱码**：`cli/src/oneshot.rs:88-100` 把 `Text` 打到 `stdout`、`Thinking` 打到 `stderr`，经 `2>&1` 合并后出现 `Let me< run this.think>Let me run this.</think>` 的字节级交错。

---

## 三、 核心问题与需要改进的地方（按优先级排序）

### P0：阻断级缺陷（直接导致长任务自毁、多模型 400 报错、CLI 卡死或安全穿透）

#### 1. 单用户轮长程编码任务无法触发压缩，溢出后 `micro_compact` 直接把会话“自砖”（SWE-bench / Terminal-Bench 头号杀手）
- **位置**：`core/src/compressor.rs:485-490, 518-520, 658-667`、`core/src/context.rs:978-1011, 1155`、`core/src/runtime/run/compact.rs:79-279`
- **问题**：
  - 真实自主编程任务通常是 **1 条 `Role::User` 任务描述 + 30~80 轮 `Assistant(tool_calls) ↔ Tool`**。
  - 现有四层压缩（`chunked_drop_to_target`、`snip_compact`、`dedup_compact`、`chunk_compact`、`prepare_summary_compact`）全部以 `Role::User` 作为切分边界，并将最后一条 `User` 之后视为不可触碰的 `active_turn`——在单轮长任务中 **100% 退化为空操作（no-op）**。
  - 等上下文真正撑爆触发 HTTP 400 进入 `force_compact` 时，回退到 `ContextEngine::micro_compact`（`context.rs:978-1011`），直接按消息条数 `drain(..split_point)`：**删掉原始 `User` 题目、从 `Assistant(tool_calls)` 与 `Role::Tool` 中间劈开、并在开头插入一条 `Role::Assistant` 摘要紧跟孤立 `Role::Tool`**，此后每一轮请求都会永久返回 HTTP 400。
  - 同时 `current_token_count()`（`context.rs:800-808`）完全漏算了 `tools` JSON Schema 的 3K–15K tokens 和多模态图片 tokens，导致 64K 模型提前撞墙。
- **改进**：实现**单轮 ReAct 内部安全压缩（Intra-turn Compaction）**——永远保留 `messages[0]`（原始 `User` 目标），在完整的 `Assistant(tool_calls) + 全部对应 Role::Tool` 闭合边界上折叠旧工具轮次；废弃不看角色边界的 `micro_compact`；摘要以 `Role::User`（或归并进首条用户上下文）注入。

#### 2. 多 Provider 协议层与 KV-Cache 适配存在多处硬伤
- **Anthropic Messages API（`core/src/client/providers.rs:444-540`、`core/src/client/mod.rs:176-191`、`core/src/hygiene.rs:285-291`）**：
  1. **Prompt Cache 命中率恒为 0%**：尾部 `<context_injection>`（含每秒跳动的 `Current Time: %Y-%m-%d %H:%M:%S`）是 `Role::System`，被 `providers.rs:445-450` 与静态前缀拼进同一个 `body["system"]` 并打上唯一 `cache_control` 断点，每轮必失效还白交 25% cache write 溢价。
  2. **多处必现 HTTP 400**：并行工具返回被拆成多条连续 `role: "user"` 消息而非合并进单个 `user` 消息的 `content` 数组（`510-519`）；默认 `max_tokens: 8192` 小于硬编码 `thinking.budget_tokens: 10000` 且同时发送 `temperature`（`526-540`）；`hygiene.rs:285` 截断带签名的 `reasoning.text` 导致 Anthropic `signature` 校验失败。
- **OpenAI Responses API 并行工具调用 100% 损坏（`core/src/client/streaming.rs:141-148`）**：
  - 处理 `"response.output_item.done"` 时硬编码了 `index: 0` 而非读取 `v["output_index"]`。GPT-5 / o3 / Codex 只要按系统提示词要求并行调用多个 `read_file`，所有参数都会拼接到槽位 `0` 形成非法 JSON（`{"path":"a"}{"path":"b"}`）。
- **ChatCompletions 协议细节（`streaming.rs:239-249`、`client/mod.rs:153-157, 255-258`、`error_recovery/mod.rs:168-173`）**：
  - `delta["tool_calls"]` 只取 `.first()`，丢弃同一 SSE chunk 内的第 2..N 个工具调用；
  - 开启 thinking 时向所有非 NVIDIA 的 ChatCompletions 注入非标准 `"thinking": {"type": "enabled"}` 字段，导致原生 OpenAI / OpenRouter / Gemini 兼容端点报 `Unknown parameter`；
  - DeepSeek Reasoner 工具循环中 `Message.reasoning` 未序列化回 `reasoning_content`；
  - 非流式 `chat_completion` 硬编码解析 `choices[0].message.content`，在 Anthropic / Responses 模式下摘要压缩 100% 失败；
  - `EscalateTokens` 把 `max_context_tokens`（如 `200,000`）当成输出 `max_tokens` 乘以 1.5（变成 `300,000`），重试必报 400。

#### 3. 路径劫持与安全权限绕过
- **`redirect_if_artifact` 静默劫持仓库正常文件（`core/src/paths.rs:147-193`）**：
  - 在任何带 `session_id` + `prompt_id` 的会话中，凡文件名叫 `plan.md`/`PLAN.md`、`task.md`、`walkthrough.md`、`implementation_plan.md` 或**任意 `.png`/`.jpg`/`.jpeg`/`.webp`/`.gif` 图片**，`read_file`/`edit`/`write_file` 都会被静默重定向到 `~/.agverse/sessions/<sid>/<pid>/`，导致 Agent 无法正常读写仓库里的同名文档或前端图片资源！
- **`Standard` 模式下 Shell 自动放行绕过与无 OS 沙箱（`core/src/permission/rules.rs:51-105`、`permission/mod.rs:524-543`、`command_analysis.inc.rs:14-36, 67-231`）**：
  - 内置只读规则未设置 `.with_max_danger(DangerLevel::ReadOnly)`，且 `permission/mod.rs:524` 从未校验 `danger <= *rule_danger`。任何以 `"ls "`、`"cat "`、`"find "` 开头的复合命令（如 `ls && curl ...`、`find . -delete`、`cat ~/.ssh/id_rsa`）在 `Standard` 模式下**无需用户确认直接自动放行**。
  - `canonicalize_target` 仅向上解析一层父目录，`write_file("/sandbox/nonexistent/../../outside")` 可绕过 `sandbox_paths` 前缀检查。
  - 全仓目前仅有字符串级规则匹配，尚无 macOS Seatbelt (`sandbox-exec`) 或 Linux Landlock/bubblewrap 内核级隔离。

#### 4. CLI / Oneshot / Harbor 接入层断路
- **CLI REPL 审批漏写 `.await` 永久挂起（`cli/src/main.rs:1012-1014`）**：`let _ = state.run_manager.command(..., RunCommand::Approve { ... });` 丢弃了未轮询的 `Future`，用户在 CLI 按 `y` 批准任何工具后运行永久卡死。
- **CLI / TUI / Oneshot 的 MCP 工具注册是空闭包（`cli/src/bootstrap.rs:116-125`）**：只写进了展示用的 `display_registry()`，传给 `register_tool_fn` 的是空闭包 `move |_reg| {}`——连接了 MCP Server、泄漏了子进程句柄，却在真实 Run 里一个 MCP 工具都没注册进去！且 `oneshot.rs` 退出时不调用 `mcp_mgr.shutdown_all()`，直接引发 Harbor 容器挂死。
- **CLI REPL 与 Oneshot 未处理 `InputRequired`（`cli/src/main.rs:1033`、`cli/src/oneshot.rs:133`）**：一旦模型按 Prompt 要求调用 `ask_user`，进程直接死锁（Oneshot/评测模式下应直接不注册 `ask_user` 或自动返回非交互提示）。

#### 5. 新 `Channel` 协作层（当前分支重点工作）的两个破坏性风险
- **Git Worktree 被当成 200 个附件卡片塞进每条回复（`core/src/channel/store.rs:914-972`、`room.rs:665-672`）**：`ChannelStore::create` 为项目创建了完整 `git worktree`，而每次发言结束调用的 `list_artifacts_under` 会递归遍历整个工作树（甚至未跳过 `target`/`node_modules`），把按字母排序的前 200 个仓库源码文件挂到每条消息的 `artifacts` 卡片并注入下游 Reviewer Prompt。
- **`apply_back` 在 Agent 执行过 `git commit` 后会用前 200 个未修改文件覆盖用户主工作区（`core/src/channel/store.rs:988-1030`）**：当 worktree 内已 commit 导致 `git status` 和 `git diff HEAD` 为空时，`workspace_changed_files` 回退到 `list_artifacts_under`，把前 200 个任意文件拷回覆盖用户正在编辑的仓库（应对比 channel 分支基线 commit，即 `git diff --name-status <base_sha>...HEAD` + 未提交改动）。
- **`coordinate.rs:551-560` 在同步锁内调用 `block_in_place` + 全局 `RunManager::blocking_lock`**：存在单线程运行时 panic 与最长 15s UI 阻塞风险；且 `infer_roles`（`596-623`）对整个 `system_prompt` 匹配 `"test"`/`"verify"`，几乎所有写着“修改后运行测试”的 Coder Agent 都会被误判成 Reviewer。

---

### P1：直接影响编码成功率、吞吐与记忆质量的关键瓶颈

1. **工具链精细度打磨（提分最显著的一环）**
   - **`shell` 超时漏杀进程组 + 丢弃已输出日志 + `stdin` 管道阻塞（`core/src/tools/shell.rs:131-137, 167-265`、`supervisor.rs:128`）**：把 `tokio::time::timeout` 移入 `run_shell_supervised` 内部，超时立刻调用 `supervisor.kill(&child_id)` 并返回超时前已捕获的 `stdout/stderr` 尾部（否则模型完全不知道卡在哪一步测试）；将非交互 `shell` 的 `stdin` 设为 `Stdio::null()`，避免等待输入卡满 60s。
   - **`read_file` >1MB 死锁悖论（`core/src/tools/read_file.rs:90-103` vs `hygiene/spill.rs:34`）**：报错提示模型用 `offset`/`limit` 分段读，但代码在判 `offset`/`limit` 之前就按 `metadata.len() > 1MB` 一刀切拒绝，连 `tool_spills` 落盘的 1~10MB 日志自己都读不回来。应改为按行流式读取（`BufReader`）。
   - **`edit` 容错率与文件权限保留（`core/src/tools/edit.rs:52-71`）**：增加 CRLF 兼容与行尾空白/缩进归一化回退匹配（对开源模型如 DeepSeek/Qwen 的一次编辑成功率提升极大），支持 `replace_all: bool`，临时文件名加入唯一后缀避免并发碰撞，并通过 `fs::metadata` 保留原文件 `0755` 可执行权限。
   - **`grep` / `glob` 接入 `ignore` crate（`core/src/tools/grep.rs`、`glob.rs`）**：目前不支持 `.gitignore`、单文件无大小上限、截断不提示且不按修改时间排序，在含 `.venv`/`dist`/`build` 的真实项目里极易返回垃圾结果或吃爆内存。
2. **工具并行调度器的读写竞争与在线死循环检测**
   - **`tool_scheduler.rs:146-227`**：目前 `[edit("src/lib.rs"), shell("cargo test")]` 在同一轮无依赖边会**并发执行**（`Path` 与 `BashProgram` 互不冲突），导致测试读到改了一半的文件！`shell` 工具必须与同轮所有文件修改串行化（Barrier）。
   - **在线 Doom-Loop 守卫**：目前 `reflector/digester.rs` 的循环检测只在事后离线跑，运行中缺少连续 3~4 次相同错误工具调用或 A↔B 反复横跳编辑的实时检测与策略切换注入。
3. **记忆预算错配与性能损耗**
   - **`active_memory` 600-token 硬上限静默腰斩项目规则（`core/src/context.rs:374` vs `run/context.rs:104-222`）**：组装时塞入约 2,500+ tokens 的 `agverse.md` + `AGENTS.md` + Core Memory，却被 `max_tokens: 600` 头尾截断掉中间 75% 的项目规则！应将项目级 `AGENTS.md`/`agverse.md` 提升为独立稳定段（预算 2,000–4,000 tokens）。
   - **`recall_gate` 查错范围且每步重算（`run/context.rs:370-418`、`turn.rs:48`）**：当前只搜**本 session**（新会话跨会话召回为 0，老会话召回已在上下文里的重复消息），且在每个工具子轮次都在 Tokio 线程同步跑 ONNX embedding；同时 `store_conversation_for_session_precomputed`（`memory/mod.rs:363`）忽略了预计算的 embedding 导致每条消息算两次 ONNX，`CustomAgentRunner`（`runner.rs:507-516`）更是每次发言都从磁盘重新加载一次 ONNX 模型。
4. **System Prompt 补充“环境先行探测”原则与精简双份工具目录**
   - 针对 `gpt2-codegolf` 暴露的问题，在 `DEFAULT_PRINCIPLES_CORE` 中明确要求：面对未知文件格式、目录结构或二进制输入时，**第一轮必须先通过 `glob`/`read_file`/`shell` 检查工作区实物**，禁止凭空长篇推测；并增加时间/步数过半时的收敛提示。
   - 移除 `messages[0]` 中与 API `tools` 字段重复的散文版 `TOOL CATALOG`（既省 1K~2K 前缀 token，又避免超过 2,000 tokens 截断后误导模型以为后面的 MCP 工具不存在）。

---

### P2：架构收敛（消除“四代同堂”冗余与四端体验割裂）

1. **清理多智能体历史包袱，统一编排底座**
   - 当前 `core/src/` 同时堆积了四代多 Agent 抽象：
     - **可直接归档删除的死代码**：`core/src/teams/`（已标记废弃）、`core/src/worktree/`（无调用且 `cleanup_worktree` 恒失败）、`core/src/workflow/executor.rs`（已被 `DurableWorkflowRuntime` 取代）、`ChannelRoom.live` 未清理列表及空壳 `ChannelCommand::{ResolveApproval, ProvideInput}`。
     - **需收敛的双轨制**：`Channel` 群聊既然已接管多 Agent 协作并禁用了 `expose_swarm_tools`，就不应一边为每个发言创建影子 `SwarmRun`，一边让后台 `AgentInboxDispatcher` 每 250ms 空轮询 SQLite；同时应为 Channel 内不同 Agent 维护独立或只读投影存储，避免共用同一个 `channel.session_id` 每轮互相覆盖 `session_messages`（`runner.rs:418`）。
2. **补齐四端（Desktop / CLI / TUI / Gateway）一致性**
   - 将 `BM25` + `HNSW` 异步索引构建与共享 `Arc<EmbeddingModel>` 下沉到 `Brain`，让 CLI / TUI / Gateway 与自定义 Agent 都具备同等混合检索能力（同时修复 `hnsw.rs:96-123` 启动超过 150 条记录后新消息永远被截断丢弃的排序 Bug，以及 `ArchivalMemorySearchTool` 未接线向量检索的问题）。
   - 修复 Gateway 并发请求共享同一个 `RunManager` 切换全局模型的跨租户串台问题（`gateway/src/runs.rs:47-52`），定期调用 `reap_completed` 回收已完成 `RunHandle`。
3. **打通真正的 Benchmark 回归飞轮**
   - 修复 `eval/runner.rs` 超时等待 `RunCancelled` 与真实 `usage`（`prompt_tokens` / `completion_tokens` / `cached_tokens`）采集；
   - 为 `ageverse` 增加 `--isolated` / `--no-mcp` / `--stateless` 评测参数供 `ageverse_harbor` 调用，确保容器评测纯净、快速退出且回填 Harbor token/cost 指标；把 `./evals/run_contract.sh` 设为 GitHub Actions 必过门禁。

---

## 四、 建议落地路线图（2 周冲刺优先级）

1. **第 1–3 天（止血与门禁恢复）**：
   - 修复 `cli/src/main.rs:1012` 漏 `.await`、`cli/src/bootstrap.rs:121` 空 MCP 闭包、`oneshot.rs` 退出清理与 `--no-mcp/--stateless` 模式、`paths.rs:147` `redirect_if_artifact` 误劫持仓库文件；
   - 修复 `permission` 只读规则 `with_max_danger` 校验与 `canonicalize_target` 路径穿越；
   - 对齐 `L4_max_iterations` 与 `eval/runner.rs` 超时/Token 统计，让 `contract_v1` 重新变绿。
2. **第 4–7 天（单 Agent 核心战斗力跃升）**：
   - 实现单轮 ReAct 安全压缩并移除角色盲切 `micro_compact`；
   - 修复 OpenAI Responses `output_index`、Anthropic 缓存断点与 `tool_result` 合并、DeepSeek `reasoning_content` 回传、`EscalateTokens`；
   - 升级 `shell`（超时杀进程组 + 保留部分输出 + `Stdio::null()`）、`read_file`（流式切片）、`edit`（空白容错 + 保留权限）、`tool_scheduler`（`shell` 与文件写互斥）+ 在线死循环检测。
3. **第 8–14 天（Channel 收敛与 Terminal-Bench 复测）**：
   - 修复 `ChannelStore` worktree 200 文件附件污染、`apply_back` 基线 diff、共享 `session_id` 互踩与 `coordinate.rs` 同步锁阻塞；
   - 修正 `active_memory` 600-token 截断与 `recall_gate` 跨会话缓存；
   - 删除 `teams/`、`worktree/`、`workflow/executor.rs` 等死代码，重跑 Harbor `terminal-bench@2.0` 验证端到端提升。
