# Plan 02: Runtime 性能治理、异步无阻塞改造与主/子 Loop 统一

> **日期**: 2026-11-16  
> **状态**: Completed (2026-11-16)  
> **预计工作量**: 中大型（建议分 5 个独立 Commit 提交）  
> **并行安全边界（Owned Files）**:
> - `core/src/runtime/event_log.rs`
> - `core/src/runtime/manager.rs`
> - `core/src/runtime/agent_loop.rs`
> - `core/src/runtime/tool_orchestrator.rs`
> - `core/src/runtime/tool_scheduler.rs`
> - `core/src/runtime/guard.rs`
> - `core/src/runtime/run/turn.rs`
> - `core/src/permission/audit.rs`
> - `core/src/subagent/mod.rs`
>
> **禁止修改（避免与其他 Plan 冲突）**: `core/src/compressor.rs`（Plan 01）、`core/src/client/*`（Plan 03）、`core/src/tools/*`（Plan 04）、`core/src/channel/*`（Plan 05）。

---

## 一、 背景与要解决的核心问题

当前 `core/src/runtime` 控制面状态机设计清晰，但在数据面 I/O、异步线程纪律、内存回收和主/子循环统一上存在显著性能与可靠性短板：

1. **`EventLog::append` 每个 16ms 流式分片做 4 次同步系统调用 + 内存双存**：`manager.rs:603-689` 在普通 `tokio::spawn` 上串行调用 `event_log.append()` 后才广播事件；而 `event_log.rs:65-127` 每次调用都执行 `self.entries.push(env.clone())`（内存无限堆积）、`std::fs::metadata`（忽略已有 `bytes_written`）、`OpenOptions::open` + `writeln!` + `flush` + `close`。
2. **`AuditLog::record` 每次调工具做 $O(N)$ 全文件读/解析/重写**：`permission/audit.rs:68-135` 在 Tokio 线程同步调用 `trim_if_needed() -> read_all()`，读取并反序列化全部 `10,000` 行 `audit.jsonl`；满额后每次调工具都把 10,000 行重新序列化覆盖写盘。
3. **热路径阻塞 Tokio Worker 与无谓全盘扫描**：
   - `manager.rs:715-723` 即使在 `reflector_enabled = false` 时也在每次 `create_run_from` 同步 `read_dir` 扫描 `~/.agverse/runs/`，且用 UUID 字典序 `.last()` 错误代替最近一次运行；
   - `turn.rs:199-211` 在异步线程同步执行 ONNX embedding 与 Tantivy `commit()`。
4. **`RunManager::runs` 永不回收 + 快照三连 `clone()`**：`reap_completed`（`manager.rs:1023`）全仓零调用，已完成 `RunHandle`（含全量未压缩 `context_snapshot` 与图片）在 Desktop/Gateway 永久驻留内存；`save_session_snapshot` 每轮克隆 3 次 `full_transcript`；`agent_loop.rs:175` 首轮无重试也深拷贝 `call.messages`。
5. **`ToolScheduler` 资源冲突漏判与串行 Preflight 阻塞**：
   - `tool_scheduler.rs:146-173` 中 `edit`（`Path`）与 `shell`（`BashProgram`）互不冲突，导致同轮改代码与跑测试并发抢跑；`grep`/`glob` 目录键 `"/"` 只做字符串相等比较而非前缀匹配；相对路径未结合 `working_dir` 归一化；
   - `tool_orchestrator.rs:121-402` 预检严格串行，后续待审批工具会卡住前面已自动放行的只读工具。
6. **`Subagent` 循环缺少超时与保护 + 运行中无 Doom-Loop 检测**：
   - `LoopPolicy::nested()`（`agent_loop.rs:47-63`）因 `recovery: false` 导致 `stream_idle_timeout()` 为 `None`，SSE 半开断流会永久挂死子 Agent / Workflow / Channel；且 `subagent/mod.rs` 未接入 `prepare_tool_result_for_storage`（spill）、`hygiene::sanitize` 与 `cache_hint`；
   - `runtime` 缺少在线连续重复错误/死循环工具调用检测。

---

## 二、 详细实施步骤（Step-by-Step）

### Step 1: 重构 `EventLog` 与事件写出管线（`event_log.rs`, `manager.rs`）

1. **长持 `BufWriter<File>` 并移除内存全量 `entries`（`core/src/runtime/event_log.rs`）**：
   - 将 `EventLog` 内部改为持有 `writer: Option<std::io::BufWriter<std::fs::File>>`，首次写入或轮转后打开一次文件句柄并复用。
   - 删除生产无用的 `entries: Vec<Envelope>`（仅保留 `event_count: usize` 计数器；测试需读取时直接调 `EventLog::load(log.path())`）。
   - `rotate_if_needed()` 直接用 `self.bytes_written >= self.max_file_size` 判断（仅在启动首次打开已有文件时调一次 `file.metadata().len()` 初始化 `bytes_written`），彻底消灭每次 `append` 的 `stat()` + `open()` + `close()`。
2. **流式高频事件免落盘或异步批刷，解除对 UI 广播的阻塞（`core/src/runtime/manager.rs:603-693`）**：
   - 对于高频瞬态事件 `RunEvent::ModelStreaming { .. }`、`RunEvent::ToolStreaming { .. }`、`RunEvent::ToolPreparing { .. }`：直接赋 `seq` 并 `writer_broadcast.send(env)`，**无需逐帧写进 `.jsonl` 并 `flush`**（因为完整内容已由 `ModelCallEnded` / `ToolEnded` 持久化，回放与审计完全不依赖 16ms 中间碎片；若需保留 trace 兼容，可对瞬态事件仅写入 `BufWriter` 不调 `flush()`，只在关键生命周期事件 `Turn*` / `Tool*` / `ModelCall*` / `Approval*` / `Steer*` / `Run*` 时 `flush()`）。
   - 将文件 I/O 放入专用阻塞写入线程或 `tokio::fs` / `spawn_blocking` 批处理，确保磁盘抖动绝不卡住 Tokio worker。

---

### Step 2: 消除 `AuditLog` $O(N)$ 重写与热路径同步阻塞（`audit.rs`, `manager.rs`, `turn.rs`）

1. **`AuditLog` 改为常数开销追加 + 滚动轮转（`core/src/permission/audit.rs`）**：
   - 在 `AuditLog` 内部用 `Mutex<AuditWriterState>` 持有 `BufWriter<File>` 和 `approx_lines: usize`（初始化时若文件存在，仅统计一次换行符数量或按字节大小阈值轮转，如 `max_bytes = max_entries * 512`，默认 ~5MB）。
   - `record()` 只做单行序列化 + `BufWriter` 写入；当达到容量上限时，直接像 `EventLog` 一样重命名 `audit.jsonl -> audit.jsonl.1`（保留最近 2 个轮转文件），`O(1)` 完成裁剪，**彻底删除每次调工具都全文件读取反序列化的 `trim_if_needed()`**（`read_all()` 合并 `.1` + 当前文件按 `max_entries` 尾部截取即可供 UI 面板查询）。
2. **清理 `create_run_from` 与 `turn.rs` 的同步阻塞**：
   - 在 `manager.rs:715`：必须先判断 `if self.brain.config().reflector_enabled`（或 `self.brain.reflector.is_some()`）；且用 `RunManager` 内存记录的 `last_completed_run_id: Mutex<Option<RunId>>` 代替全目录 `EventLog::list_runs()` 字典序扫描，放入后台任务执行。
   - 在 `turn.rs:195-225`：将回合结束后的 `store_conversation_for_session`（含 ONNX embedding 与 BM25/SQLite 写入）全部移入 `tokio::task::spawn_blocking`，不在异步主循环上同步执行。

---

### Step 3: 修复 `RunManager` 内存泄漏与降低快照克隆放大（`manager.rs`, `agent_loop.rs`, `turn.rs`）

1. **自动回收已完成 `RunHandle`（`core/src/runtime/manager.rs`）**：
   - 为 `RunHandle` 增加 `completed_at: Arc<RwLock<Option<Instant>>>`（在收到终止事件时记录时间）。
   - 在 `create_run_from` 入口自动执行轻量级清理：保留所有非终态 Run + 每个 `session_id` 最近 1 个已完成 Run（供 `context_usage_for_session` 读取）或完成未超过 5 分钟、总数不超过 32 个的已完成句柄，其余全部移出 `self.runs` 释放内存。
2. **消除无谓深拷贝**：
   - 在 `agent_loop.rs:175`：`attempt == 0` 且 `retry_checkpoint` 为空时直接借用 `&call.messages` 发起流请求，仅在 `attempt > 0` 需要注入 `stream_retry_hint` 时才 `clone()`。
   - 在 `turn.rs:758-837`：用 `Arc<Vec<Message>>`（或单次 clone 共享给 JSON 快照和 SQLite model_window checkpoint 任务），把每次快照的 3 次全量 `Vec<Message>` 深拷贝降为 1 次。

---

### Step 4: 修复 `ToolScheduler` 并发竞争与在线死循环守卫（`tool_scheduler.rs`, `tool_orchestrator.rs`, `guard.rs`）

1. **修复 DAG 资源冲突判定（`core/src/runtime/tool_scheduler.rs`）**：
   - 传入 `working_dir: Option<&str>` 给 `classify_resources`，将所有相对路径统一基于 `working_dir` 归一化后再生成 `ResourceKey::Path`；
   - **修复 `shell` 与文件读写的并发竞争**：新增 `ResourceKey::WorkspaceBarrier`（或让 `ResourceKey::BashProgram(_)` 与所有 `ResourceKey::Path(_)` 互斥），保证同轮 `[edit("src/lib.rs"), shell("cargo test")]` 严格按模型声明顺序串行执行，而纯 `[read_file("a.rs"), read_file("b.rs"), grep(...)]` 依然 100% 并行；
   - **修复目录前缀冲突**：将 `grep`/`glob` 产生的目录键改为 `ResourceKey::DirPrefix(String)`，在 `shares_mutable_resource` 中检查 `path.starts_with(dir_prefix)`；
   - **修复复合 Shell 命令首词提取**：`leading_program("cd foo && cargo test")` 若包含 `;`、`&&`、`||`、`|`，保守归类为互斥 `BashProgram("(compound)")`。
   - 同时检查 `core/src/tools/mod.rs` 中 `resolve_execution_mode` / `call_one`，统一通过 `self.get(name)` 查找以兼容 `api_name_to_internal` 映射。
2. **新增在线 Doom-Loop 检测器（`core/src/runtime/guard.rs` + `turn.rs`）**：
   - 实现轻量级 `LoopGuard`：记录最近窗口内每次工具调用的 `(tool_name, canonical_args_hash, is_error)`：
     - 若连续 **3 次** 完全相同的 `(tool_name, args_hash)` 调用均返回错误（或输出完全相同），自动向下一轮注入一条运行时警告提示（*"Loop detected: you called `<tool>` with identical arguments 3 times in a row with the same result/error. Stop repeating it and try a different approach or inspect the underlying state."*）；
     - 若连续 **6 次** 仍重复同一无效调用，提前中止当前工具死循环以节省步数和 Token。

---

### Step 5: 统一 `Subagent` 与 `Run` 的核心运行保护（`agent_loop.rs`, `subagent/mod.rs`）

1. **补齐嵌套循环流空闲超时（`core/src/runtime/agent_loop.rs:60-63`）**：
   - 将 `LoopPolicy::stream_idle_timeout(&self)` 改为无论 `interactive` 还是 `nested` **统一默认 `Some(Duration::from_secs(90))`**，彻底杜绝子 Agent / Workflow / Channel 因上游半开连接永久挂死。
2. **为 `Subagent` 接入 Spill、Hygiene 与 CacheHint（`core/src/subagent/mod.rs`）**：
   - 在 `subagent/mod.rs:703` 工具结果入队前，调用 `crate::hygiene::prepare_tool_result_for_storage` 落盘超大偶然输出；
   - 在 `subagent/mod.rs:502` 构建 `base_messages` 后调用 `crate::hygiene::sanitize(&mut base_messages)`；
   - 从 `self.context.cache_hint()` 构造 `Some(ClientCacheHint { ... })` 传给 `run_model_phase`（替代原先的 `cache_hint: None`），并调用 `self.context.set_tool_definitions_tokens(&tools)`。

---

## 三、 验收标准与必写测试（Verification）

1. **`EventLog` 与 `AuditLog` 性能/行为单测**：
   - 写入 5,000 条 `EventLog` 事件验证轮转正常、`load` 与 `replay_since` 序号严格递增；
   - 向 `AuditLog`（`max_entries = 100`）连续写入 500 条记录，验证耗时为毫秒级常数开销且轮转后 `read_all()` 正常返回最新记录。
2. **`ToolScheduler` 竞争回归单测**：
   - `[edit("src/lib.rs"), shell("cargo test")]` 必须生成依赖边 `0 -> 1`（`indegree == [0, 1]`）；
   - `[write_file("src/a.rs"), grep(path="src")]` 必须生成依赖边 `0 -> 1`；
   - 相对路径 `"./a.rs"` 与绝对路径 `"{working_dir}/a.rs"` 必须识别为同一资源。
3. **`RunManager` 自动回收与 `LoopGuard` 单测**：
   - 连续创建并完成 50 个 `Run` 后，验证 `RunManager` 内部驻留句柄数被自动收敛在上限以内；
   - 模拟连续 3 次相同失败工具调用，验证 `LoopGuard` 触发策略切换提示。
4. **`Subagent` 超时与 Spill 单测**：
   - 验证 `LoopPolicy::nested().stream_idle_timeout().is_some()`；验证子 Agent 工具返回 200KB 输出时被截断并落盘 spill。

### 执行验证命令
```bash
cargo test -p agent_core event_log
cargo test -p agent_core audit
cargo test -p agent_core tool_scheduler
cargo test -p agent_core subagent
cargo test -p agent_core manager
```
