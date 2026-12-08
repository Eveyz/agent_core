# Agverse (`agent_core`) Harness 深度架构、性能、内存与旧消息管理评审

> **Date**: 2026-12-08  
> **Branch / Commit**: `doc-audit-to-code` (`HEAD 2ce9882`)  
> **Scope**: 架构分层与双执行内核 (`runtime/run` vs `subagent` / `agent_registry` / `channel`)、运行时性能与异步 I/O (`client`, `session`, `memory`, `providers`)、内存与磁盘生命周期管理 (`MemoryManager`, `Storage`, 快照与缓存淘汰)、以及旧消息管理与上下文工程 (`context`, `compressor`, `hygiene`, `compact`)。

---

## 一、 总体评价

经过近期 `Plan 01–05` 与 `2026-12-07` 三轮性能与稳定性攻坚后，**Agverse (`agent_core`) 当前的整体工程成熟度已经进入自研 Rust Agent Harness 的第一梯队（准生产级 / A- 水准）**。

### 核心做对了的设计（值得保持的优势）
1. **以 KV-Cache 为中心的上下文工程**：`ContextEngine` 将 `Stable` 冻结前缀与尾部 `<context_injection>` 动态注入彻底分离，配合 Anthropic / OpenRouter `cache_control` 自动断点与 OpenAI `prompt_cache_key`，多轮工具调用具备极高的前缀缓存命中率。
2. **双轨历史与可验证模型窗口检查点**：主会话严格分离 UI/SQLite 全量历史（`full_transcript`）与可压缩模型窗口（`context.messages`），并通过 `session_model_windows` + `source_prefix_sha256` 保证跨进程恢复不会把已压缩窗口重新膨胀，也不会误用回滚分支的脏检查点。
3. **四级渐进式上下文压缩 + 确定性 `FileLedger`**：`trim_to_fit` → LLM 结构化 JSON `TurnSummary`（兼容 Markdown Fence）+ `FileLedger` 确定性文件账本 → `chunked_drop_to_target` → 原子工具组安全的 `micro_compact`，兼顾了语义保留与兜底收敛。
4. **扎实的并发控制与进程清理**：`SteeringController` 区分单轮打断与整次取消、`ProcessSupervisor` 进程组级强杀、DAG 资源依赖调度器 `ToolScheduler`（只读并发、写冲突拓扑串行）、单邮箱定序 `EventLog`，以及四端复用的 `ChannelDriver` + 零轮询 `WorkspaceLeaseManager`。

### 当前阶段的真正瓶颈特征
表层的“功能缺失”和明显的“全表 JSON 反序列化 / 前端 60fps 重绘”已被清理干净；**当前剩余的高价值优化空间集中在深水区**：
1. **潜伏的生产级锁重入死锁与后台维护任务失效**；
2. **`Run` 与 `Subagent` 双执行引擎分裂导致自定义 Agent / Channel 丧失双轨历史与并行工具能力**；
3. **长会话下每步多次全量 `Vec<Message>` 深拷贝、全量 JSON/SHA-256 重算与每次新建 `reqwest::Client` 连接池**；
4. **旧消息缺少“按年龄分层衰减（Age-Tiered Observation Masking）”，以及 `Core Memory` / `dedup_compact` / `RollingSummary` 在长程多轮压缩下的缓存击穿与语义退化**。

---

## 二、 架构层面（Architecture）优化空间

### 1. 收敛 `Run` 与 `Subagent` 双执行循环（消除“一等/二等公民”分裂）
- **现状诊断**：
  - 顶层交互会话走 `Run`（`core/src/runtime/run/`），拥有双轨历史、`ToolScheduler` 并行工具、4 级 LLM 语义压缩、`FileLedger`、`RecoveryEngine`、`ExecutionState` 与非阻塞 `spawn_blocking` 快照。
  - 但**所有自定义保存的 Agent**（1v1 联系人对话、`AgentInboxDispatcher`、多智能体 `Channel` 发言人、`Swarm`、以及 `Workflow` 自定义节点）全部通过 `CustomAgentRunner::run`（`core/src/agent_registry/runner.rs:378-445`）委派给 `Subagent`（`core/src/subagent/mod.rs:488-795`），硬编码使用 `LoopPolicy::nested()`（`core/src/runtime/agent_loop.rs:47-55`）。
- **直接后果**：
  1. **持久会话发生破坏性历史覆写**：在 `CustomAgentContextMode::ResumeSession` 下（`runner.rs:233-245, 425-445`），`Subagent` 没有 `full_transcript`。一旦会话超过 80% 窗口，`apply_compact_with_output_budget` 原地丢弃 `subagent.context` 中的旧消息，随后 `session_manager.save()` 直接把被截断的窗口写回 `session_messages` 表，**永久删除用户 UI 可见的历史聊天记录**。
  2. **自定义 Agent 与 Channel 发言人工具被迫全串行**：`LoopPolicy::nested()` 强制 `ToolExecutionMode::Sequential`（`subagent/mod.rs:642`），多个并发 `read_file` / `grep` 无法走 DAG 并行。
  3. **能力重复维护**：错误处理、摘要压缩、异步落盘在 `Run` 修好后，`Subagent` 仍停留在旧逻辑。
- **改进建议**：
  - 将 `Run` 提炼为唯一通用 Turn 执行内核，通过 `RunProfile`（`Interactive` / `SavedAgentSession` / `ChannelTurn` / `EphemeralSubagent`）参数化策略；`Subagent` 退化为配置构建器与结果提取器。

### 2. 解耦单锁 `Storage`，收敛两套割裂的记忆子系统
- **现状诊断**：
  - `Storage`（`core/src/memory/storage.rs:10-12`）将单个 `rusqlite::Connection` 包在单把 `Arc<parking_lot::Mutex<Connection>>` 中。Session 快照、Channel 消息查询、Workflow 事件流、Memory 召回全部串行争抢同一把锁，未能利用 SQLite WAL 模式“一写多读并发”的特性。
  - 主 Agent 使用 `MemoryManager`（`recall_memory` + `archival_memory` + Tantivy BM25 + HNSW + RRF + Reflection），而自定义 Agent / Channel 使用完全独立的 `AgentMemoryStore`（`core/src/agent_registry/memory.rs`，无 HNSW/BM25 内存索引、无去重 Consolidation、无冷记忆淘汰 Lifecycle）。
- **改进建议**：
  - `Storage` 升级为 **1 Writer Connection (`Mutex<Connection>`) + N Reader Connections Pool（`PRAGMA query_only=ON`）**，彻底消除读查询与后台快照写入之间的锁竞争。
  - 将 `agent_memory` 与 `recall_memory` 统一到同一套带 `scope_key`（`session:<id>` / `agent:<id>` / `group:<key>`）的检索引擎与生命周期治理下。

### 3. 将进程级记忆维护任务从短命的 `Run::join_set` 迁移至 `Brain` 后台守护队列
- **现状诊断**：
  - `core/src/runtime/run/turn.rs:278-331` 在 `tool_calls.is_empty()`（即 **Run 的最终回复轮**）通过 `self.join_set.spawn(...)` 触发每 20 轮的 `consolidator.consolidate()` 和每 40 轮的 `guard.run_lifecycle()`（含 `Storage::maintain()`）。
  - 然而仅几行之后，`run_turn` 返回 `TurnOutcome::Final` → `run_loop` 返回 `Ok(text)` → `Run::run` 立即同步执行 `self.cleanup_on_exit()` → **`self.join_set.abort_all()`**（`core/src/runtime/run/lifecycle.rs:196`、`helpers.rs:114`）。
  - **两者之间没有任何 `.await` 调度点**！刚 spawn 的异步任务极大概率尚未被轮询进入 `spawn_blocking` 就被 `abort_all()` 直接取消，导致定期记忆去重、冷记忆归档以及 SQLite `PRAGMA optimize / incremental_vacuum / wal_checkpoint` 在实战中几乎不执行。
- **改进建议**：
  - 在 `Brain` 层持有长生命周期的 `MaintenanceWorker`（带 `AtomicBool` 防重入标志），`Run` 结束时仅发送非阻塞信号触发维护。

### 4. 尾部 `Role::System("<context_injection>")` 的跨 Provider 归一化
- **现状诊断**：`ContextEngine::messages()`（`core/src/context.rs:864-881`）在消息数组末尾追加一条 `Role::System`。`AnthropicMessages` 已将其安全并入末尾 `user` content block（`providers.rs:670-682`），但 `ChatCompletions`（`providers.rs:211-236`）原样发送末尾 `role: "system"`（尤其在工具轮紧跟在 `role: "tool"` 之后）。部分严格校验角色顺序的推理引擎（vLLM/SGLang 严格 Jinja chat template、Mistral、Gemini OpenAI-compat）会拒绝非首部 `system` 消息或导致生成模板错位。
- **改进建议**：在 `providers.rs` 中针对不支持 trailing system 的 `ChatCompletions` 端点，将 `<context_injection>` 安全折叠进最后一条 `user` / `tool` 消息末尾（不影响前序消息的 KV-Cache 前缀）。

---

## 三、 性能层面（Performance）优化空间

### 1. 复用全局 `reqwest::Client` 连接池与跨 Run `CircuitBreaker`
- **现状诊断**：
  - `Brain::build_client()`（`core/src/runtime/brain.rs:468-502`）注释认为新建 `OpenAIClient` 会共享连接池，但 `OpenAIClient::with_fallback`（`core/src/client/mod.rs:48-65, 81-94`）每次都调用 `reqwest::Client::builder()...build()`。
  - 在 `reqwest` 中，只有 `.clone()` 已有 `Client` 才共享连接池与 TLS 会话缓存；`ClientBuilder::build()` 每次都会初始化全新的 hyper 连接池、TLS 根证书存储和 DNS 状态。
  - 同时 `CircuitBreaker::new(...)` 也是每次新建，导致故障熔断状态无法跨 Run / 跨 Channel 发言人保留。
- **量化收益**：在 `Brain` 内共享单例 `reqwest::Client`（通过 `RequestBuilder::timeout(...)` 设置单模型超时）+ 按 `base_url|model_id` 缓存 `Arc<CircuitBreaker>`，每次新 Run / Subagent / Channel 并发波次可省去 **100–300ms 的 TCP + TLS 冷握手延迟**，并显著降低句柄与内存开销。

### 2. 消除每步 2 次全量快照深拷贝、全量 SHA-256 重序列化与全表读取比对
- **现状诊断**：
  - `run_turn` 每步工具调用触发 **2 次** `save_session_snapshot()`（`turn.rs:358, 604`）。
  - 每次调用在 Tokio 异步线程同步执行两次全量 `Vec<Message>` 深拷贝（`turn.rs:885-889`），随后在后台线程：
    1. 将 `full_transcript` 从头到尾全量 JSON 序列化写入临时快照文件；
    2. 在 `save_model_window_checkpoint`（`core/src/session.rs:454`）中将 `full_transcript` **再从头到尾 JSON 序列化一遍**喂给 `Sha256Writer`！
  - 此外，`SessionManager::save_full`（`core/src/session.rs:1138-1223`）虽然仅 `INSERT` 新增尾部行，但每次为了找 `first_diff` 仍执行 `SELECT ... content, tool_calls, metadata FROM session_messages` **把整张会话历史表所有大文本全部读入内存逐字段对比**。
- **优化方案**：
  - **增量链式哈希**：每条 `Message` 追加进 `full_transcript` 时增量更新滚动 `Sha256`（或记录单条 `msg_sha256`），使 `transcript_prefix_sha256` 变为 **$O(1)$**。
  - **真正的 $O(\Delta)$ 追加持久化**：对正常 append 路径维护 `persisted_msg_count` 水位线，直接 `INSERT` `msg_index >= persisted_msg_count` 的新增消息，仅在 rewind/truncate 时才走 diff 清理；同时把 `turn.rs:358`（工具执行前）的检查点降级为轻量级增量 `.jsonl` 追加或仅在跨审批阻塞前触发。

### 3. 消除 `Subagent` / `CustomAgentRunner` 在 Tokio Worker 线程上的同步阻塞
- **现状诊断**：
  - `runner.rs:234`（`session_manager.resume`）与 `runner.rs:435`（`session_manager.save`）在异步函数内直接同步查写 SQLite；
  - `subagent/mod.rs:446, 607`（`inject_memory` / `persist_memory`）直接在 Tokio 异步线程运行 **ONNX `embed_single`（10–50ms CPU 密集计算）** 与 SQLite 写入；
  - `subagent/mod.rs:726` 同步写 `tool_spills` 大文件；`subagent/transcript.rs:186` 同步调用 `serde_json::to_vec_pretty` + `file.sync_all()`。
- **优化方案**：在统一进 `Run` 内核前，将这些路径全部迁入 `tokio::task::spawn_blocking`，并移除成功路径上不必要的 `sync_all()`（或异步合并刷盘）。

### 4. 历史图片 Base64 缓存、锁外重建 HNSW 与检索投影瘦身
- **多模态图片缓存**：`providers.rs:434-443`（`image_base64_parts`）每轮请求和重试都在异步线程同步 `std::fs::read` 并重新 Base64 编码。应按 `ImageAttachment.sha256` 使用有界 LRU 缓存 `Arc<str>` data URL，并在请求构建前异步预热。
- **锁外构建 HNSW**：`core/src/memory/mod.rs:371-381` 在持有 `MemoryManager` 全局锁时拉取 10,000 条向量并重建 HNSW 图。应改为释放 `MemoryManager` 锁后在后台线程构建新 `HnswMap`，再通过内部 `RwLock` 原子替换（并补齐期间新增的少量 fallback 向量）。
- **SQL 按需列投影**：`core/src/memory/mod.rs:479, 553, 649` 在 BM25 / Hybrid 重排阶段 `SELECT` 了 `embedding` BLOB 并反序列化为 `Vec<f32>`，但后续 `hybrid_score` 完全不使用 `embedding`，且 150 条候选最终只取 `top_k = 3`。去掉 `embedding` 列可减少每次召回约 150–230KB 的 SQLite I/O 与堆分配。

---

## 四、 内存管理（RAM 堆内存 + 锁安全 + 磁盘/索引生命周期）

### 1. 【P0 阻断级 Bug】修复 `RecallMemory::promote_to_archival` 非可重入锁死锁
- **位置**：`core/src/memory/recall.rs:809-870` 与 `core/src/memory/archival.rs:89-106`。
- **根因**：`MemoryManager` 中的 `RecallMemory` 和 `ArchivalMemory` 共享同一个 `Storage`（同一把非可重入 `parking_lot::Mutex<Connection>`）。`promote_to_archival` 在第 815 行持有 `let db = self.storage.conn();` 的情况下，于第 857 行调用 `archival.insert_with_embedding(...)`，后者在第 98 行再次调用 `self.storage.conn()`！
- **影响**：一旦 `run_lifecycle()` 扫描到任意一条 `importance >= 0.85` 的记录，线程立即在同时持有 `MemoryManager` 锁和 `Storage` 锁的状态下**永久死锁**，导致全应用所有数据库读写挂死。
- **修复方式**：在单个 `db.transaction()` 内直接对 `archival_memory` 执行 `INSERT` 并对 `recall_memory` 执行 `DELETE`，不跨模块重入 `self.storage.conn()`，并补充覆盖 `importance >= 0.85` 的回归单测。

### 2. 用 `Arc<Message>` 消除长会话 6 倍消息堆内存驻留
- **现状诊断**：单次活跃 `Run` 同时在内存中持有 `full_transcript`、`context_snapshot`、后台快照任务中的 `transcript_clone`、`context.messages`、`model_window_snapshot` 以及 `build_messages()` 的 `base_messages`。由于 `Message` 含大段 `content`、`tool_calls.arguments` 和 `reasoning.encrypted_content`，长程编码会话（如多次读取 50KB–128KB 代码文件）单会话即可产生数十 MB 的重复字符串堆分配与频繁扩容抖动。
- **改进建议**：将不可变历史轨（`full_transcript`、`context_snapshot`、快照传递切片）全部改为 **`Vec<Arc<Message>>`**。追加消息时包一层 `Arc::new(msg)`，快照克隆从深拷贝数 MB 字符串降为原子引用计数递增（几微秒、零大块堆分配）。

### 3. 修复 `MemoryManager` 内存索引容量翻倍漏洞与“幽灵 ID”失步
- **启动未初始化淘汰队列**：`build_bm25_from` / `build_hnsw_from`（`core/src/memory/mod.rs:236-292`）启动加载最多 10,000 条历史记录进入 RAM，但 `set_bm25` / `set_hnsw` 未将这批 ID 写入 `self.insertion_order`（`mod.rs:113, 301-320`）。导致实际内存索引要涨到 **20,000 条**才开始淘汰，且 `hnsw.remove_fallback` 只删 fallback 池不删主图。
- **SQLite 删除与内存索引失步**：`MemoryConsolidator::consolidate`（`consolidation.rs:89-98`，且未包事务、遇到 `NULL` embedding 会报错中断）、`prune_cold_memories`、`promote_to_archival` 以及 `SessionManager::delete` 删除 SQLite 行后，均未从 `BM25Index` / `HNSWIndex` 删除对应 ID，留下长期驻留内存并占据 Top-K 候选槽位的幽灵文档。

### 4. 为无界内存 Map 与磁盘孤儿目录补齐生命周期回收
- **RAM 无界缓存**：
  - `SessionPlanStore::by_session`（`core/src/todo/mod.rs:478`）：缓存所有曾被查询过的会话 Plan 列表，无 LRU 上限，且 `SessionManager::delete` 未联动清理。
  - `Brain::workspace_skill_managers`（`core/src/runtime/brain.rs:58`）：按 workspace 路径永久缓存完整 `SkillManager`，临时 Swarm/Channel 目录销毁后仍常驻内存。
- **磁盘孤儿数据**：
  - `Subagent` 落盘超长工具输出时硬编码传 `None`（`tool_spill_path(None, &call.id)`，`subagent/mod.rs:725`），导致文件堆积在全局 `~/.agverse/tool_spills/` 且永不清理（应传入 `self.session_id.as_deref()` 并为全局目录增加 TTL 清扫）。
  - `~/.agverse/subagents/*.transcript.json` 无文件数/总大小上限淘汰；且 `paths.rs:46-55` 在 `project` 模式下将 `.transcripts/*.transcript.json` 直接写进用户业务代码仓库目录，污染用户 `git status`（应统一收敛至 `~/.agverse/channels/<id>/transcripts` 或 `~/.agverse/sessions/<id>/transcripts`）。
  - `SessionManager::purge_archived`（`core/src/session.rs:1810-1820`）直接 `DELETE FROM sessions WHERE archived = 1`，遗漏了子会话级联、`recall_memory` / `conversation_summaries` / `agent_history` 清理以及 `~/.agverse/sessions/<id>/` 磁盘目录删除（应改为查询 ID 列表后循环调用 `self.delete(id)`）。

---

## 五、 旧消息的管理和处理（Old Message Management & Compaction）优化空间

### 1. 隔离 `Core Memory` 动态写入，防止一次记忆更新击穿 100% 历史 KV-Cache
- **现状诊断**：`core/src/runtime/run/context.rs:93-100` 每轮读取最新的 SQLite `Core Memory` 并拼入 `project_instructions`（`Stability::Stable`，位于 `messages[0]`）。一旦 Agent 在第 15 轮调用 `core_memory_append` / `core_memory_replace` 记录一条用户偏好，第 16 轮 `messages[0]` 立即改变，导致后面 **15 轮（可能 80K+ tokens）的对话历史前缀缓存 100% 失效**。
- **改进方案**：
  - `Run` 启动时冻结一份 `baseline_core_memory` 放入 `project_instructions`；
  - 运行期间若 `Core Memory` 发生变更，仅将变化后的差量（或最新块）标记并注入尾部的 `<context_injection>`；
  - 直到触发下一次上下文 Compaction（本来就要重写消息前缀）时，再将最新 `Core Memory` 合并回冻结基线。

### 2. 实现真正的“年龄分层观测掩码（Age-Tiered Observation Masking / Stage 5）”
- **现状诊断**：
  - `Compressor` 文档声明了 `Stage 5: gradientCompact` 并定义了 `gradient_snip_range: 6`（`core/src/compressor.rs:9, 630`），但该字段**从未被使用**。
  - 当前 `Stage 1 (snip_compact)` 直接复用实时请求边界的 `hygiene::policy::truncate_content`：`read_file` 允许 **128,000 字符（~3.5 万 tokens）**、`subagent` 允许 **256,000 字符**，且 `write_file` / `edit` / `repl` 的超大入参永不折叠（`core/src/hygiene/policy.rs:42-65`）。
  - 这意味着：Agent 在前 10 步读了 5 个 30KB 的源文件、写了 2 个 20KB 的文件后，即便到了第 25 步这些旧消息早已过时，`snip_compact` 也**一字不裁**，直接逼迫运行时跨过无损裁剪进入高延迟、全缓存失效的 `Tier 2 (LLM summary)`。
- **改进方案（仅在达到 80% 压缩阈值时批量触发，保持平时 KV-Cache 稳定）**：
  - **Hot 窗口（最近 6 个原子工具组）**：保持完整 `ActivelyRead` 内容与完整工具入参；
  - **Warm 窗口（6–14 组之前）**：将 >4KB 的旧 `read_file` / `subagent` 输出折叠为结构化摘要存根（保留文件路径、行号范围、头尾各 15 行 + `[... aged read_file output (32,400 chars); call read_file again if exact lines are needed ...]`）；将已执行成功的旧 `write_file` / `edit` 的巨型代码体参数（>4KB）折叠为 `[wrote 412 lines to src/foo.rs]`；将非当前轮的旧多模态图片替换为 `[Image attachment sha256=... omitted from older turn]`；
  - **Cold 窗口（14 组更早）**：若经过 Warm 折叠后仍高于 `TRIM_ONLY_HEADROOM_RATIO (70%)`，再交由 `Tier 2` LLM `TurnSummary` + `FileLedger` 做语义合并。
  - **效果**：在编码长任务中可无损/低损回收 **50%–70% 的旧工具噪音**，减少一半以上的 LLM Compaction 调用。

### 3. 修复 `dedup_compact` 的悬空下标引用与大字符串双倍分配，谨慎使用 `chunk_compact`
- **`dedup_compact` 悬空引用与内存开销（`core/src/compressor.rs:721-763`）**：
  1. 当前用 `format!("{}::{}", tool_name, content)` 把整段可达 128KB 的工具结果克隆两次作为 `HashMap` Key，应改为对 `(tool_name, content)` 计算 `Sha256` / `u64` 哈希；
  2. 当前保留**最早**的第 `#first_idx` 条、把**最新**的重复读取替换成 `"[Same as #3 — ...]"`。一旦下一次 `apply_summary` 或 `chunked_drop` 把早期的 `#3` 裁掉，保留下来的近期消息就变成了**指向已消失消息 `#3` 的死引用**！应反过来：**保留最新一次读取完整内容，将较早的重复读取替换为 `"[Superseded by identical later read_file of <path>]"`**。
- **`chunk_compact` 的拓扑与多工具盲区（`core/src/compressor.rs:771-825`）**：
  - 仅匹配 `calls.len() == 1`（并行多工具调用完全跳过），且把 `Assistant(tool_calls) + Tool` 合并成纯文本 `Assistant` 后会产生**连续多条 `Role::Assistant` 消息**（`ChatCompletions` 未合并相邻 `Assistant` 消息），同时把结果硬砍到 500 字符。建议用上面的 **Warm 窗口工具结果/参数原地瘦身** 替代破坏 `Assistant ↔ Tool` 协议拓扑的 `chunk_compact`。

### 4. 升级 `RollingSummary` 多轮迭代合并策略与摘要输入信息密度
- **修复 `errors_open` 只增不减污染（`core/src/compressor.rs:406, 445-461`）**：
  - 目前 `merge_summary` 将旧 `RollingSummary.errors_open` 与新 delta `errors_open` 做简单去重追加（FIFO 满 8 条才挤出最老项）。已经解决的编译/测试报错会长期残留在 `[RollingSummary]` 的 `Open errors:` 中误导模型反复排查已修复问题。
  - **建议**：把旧 `RollingSummary` 一并传给 Summarizer LLM，让模型输出**合并更新后的完整 `TurnSummary`**（自动剔除已解决的 `errors_open` 和过时假设），Rust 侧仅对 `FileLedger` 做确定性接管兜底。
- **补齐摘要输入中的关键工具目标参数（`core/src/compressor.rs:1228-1232`）**：
  - 当前 `format_messages_for_summary` 对工具调用仅输出 `[Tool call: edit]`，丢失了 `path` / `command` / `pattern` 等核心参数；且 `cap_summary_input` 超 40,000 字符时直接腰斩中间记录。应在格式化工具调用时提取关键短参数（如 `[Tool call: edit(path="src/lib.rs")]`、`[Tool call: shell(cmd="cargo test")]`），大幅提升语义摘要准确度。

### 5. Channel 旧消息投影从“硬条数截断”升级为“Token 预算 + 角色合并”
- **现状诊断**：`core/src/channel/projection.rs:134-155, 320-326, 365-407` 固定按 `RECENT_ENTRY_LIMIT` 条数切分，更早记录仅用 16 行 × 140 字机械截断；且 `history_messages()` 将其他所有 Agent 的发言逐条映射为独立的 `Message::user(...)`，在 `ChatCompletions` 上形成大段连续 `user` 消息。
- **改进建议**：按模型的 `usable_input_budget` 动态窗口化近期 Channel entries，将相邻非本人的房间发言合并为结构化 `<room_transcript>` 用户块，并在历史超阈值时持久化增量 Channel Rolling Summary（结合已有的 `RoomBoard` 决策账本）。

---

## 六、 建议落地优先级路线图（Roadmap）

| 优先级 | 改动项 | 涉及核心文件 | 预期收益 |
| :--- | :--- | :--- | :--- |
| **P0** | 修复 `promote_to_archival` 锁重入永久死锁 + 将 Consolidation/Lifecycle 迁出 `Run::join_set` 到 `Brain` 后台 Worker | `core/src/memory/recall.rs`, `core/src/runtime/run/turn.rs`, `core/src/runtime/brain.rs` | 消除潜伏全库死锁，让自动去重、冷记忆归档与 SQLite `maintain()` 真正生效 |
| **P0** | 修复 `CustomAgentRunner` (`ResumeSession`) 无双轨历史导致压缩覆写删除 SQLite 聊天记录的问题 | `core/src/agent_registry/runner.rs`, `core/src/subagent/mod.rs` | 保护自定义 Agent / 联系人持久会话的完整 UI 历史不丢失 |
| **P1** | `Brain` 全局共享 `reqwest::Client` 连接池与按模型共享 `CircuitBreaker` | `core/src/client/mod.rs`, `core/src/runtime/brain.rs`, `gateway/src/state.rs` | 每次新 Run / Subagent / Channel 波次减少 100–300ms 冷连接握手，断路器跨请求生效 |
| **P1** | `Core Memory` 冻结基线 + 增量 `<context_injection>` 隔离；实现 Age-Tiered 旧工具结果/参数老化折叠；翻转 `dedup_compact` 为“保新折旧 + 哈希键” | `core/src/runtime/run/context.rs`, `core/src/compressor.rs`, `core/src/hygiene/policy.rs` | 避免更新记忆击穿 100% KV-Cache；回收 50%+ 旧 `read_file` 窗口占用，消除 `#idx` 悬空引用 |
| **P1** | `full_transcript` / 快照改为 `Vec<Arc<Message>>` + 增量滚动 SHA-256 + `SessionManager` 追加水位线写库 | `core/src/runtime/run/{mod,turn}.rs`, `core/src/session.rs` | 消除单步 4 次全量消息深拷贝、2 次全量 JSON 重序列化与全表 `SELECT` 比对 |
| **P1** | 修复 `MemoryManager` 启动 `insertion_order` 漏填、删库同步清理 BM25/HNSW、锁外重建 HNSW、检索去除冗余 `embedding` 列 | `core/src/memory/{mod,consolidation,recall}.rs`, `core/src/session.rs` | 内存索引严格受控在 10K 上限、无幽灵候选、无数百毫秒全局锁卡顿 |
| **P2** | 收敛 `Subagent` 到统一 `Run` 内核；`Storage` 读写连接池分离；补齐 `purge_archived`、`tool_spills`、`.transcripts` 与无界 Map 清理 | `core/src/runtime/`, `core/src/memory/storage.rs`, `core/src/todo/mod.rs`, `core/src/paths.rs` | 架构大幅简化，自定义 Agent 获得并行工具能力，长驻进程零内存/磁盘泄漏 |

---

## 七、 落地实施与实测验收报告（2026-12-08）

以上 P0 / P1 / P2 全部优化项均已落地完成，并通过全工作区编译（0 errors / 0 warnings）、单元测试、集成测试、Contract Eval 门禁及 `--release` 微基准实测。

### 1. 质量与回归验证
- **`cargo check --workspace --tests`**：`agent_core`、`agent-cli`、`agverse-gateway`、`app` 全部 **0 error, 0 warning**。
- **全工作区测试**：**1,094 passed, 0 failed**（`agent_core` 单测 1,023 + 集成测试 28、`agent-cli` 17、`agverse-gateway` 3、`app` 23）。
- **Contract Eval Gate (`./evals/run_contract.sh`)**：`pass@1=100% (10/10), harness_fail=0%`。

### 2. `--release` 实测性能数据（`cargo test --release -p agent_core --lib perf_benchmarks -- --ignored --nocapture`）

| 热点路径 | 优化前基准 | 优化后实测 | 提升幅度 |
| :--- | ---: | ---: | ---: |
| **长会话快照克隆**（500 msgs × 16KB，50 次） | `7.66–7.69 ms`（深拷贝） | `0.072–0.116 ms`（`Vec<Arc<Message>>`） | **66x–106x** |
| **滚动前缀 SHA-256**（200 步增长，12KB/msg） | `224.58–226.00 ms`（每步全量重算 $O(N^2)$） | `2.19–2.32 ms`（增量状态克隆 $O(N)$） | **97x–103x** |
| **SQLite 会话+检查点增量写入**（180+ msgs × 12KB，10 次追加） | `40.02–41.26 ms`（全表 `SELECT` + 双事务） | `1.47–1.56 ms`（`Weak<Message>` 前缀缓存 + 单事务 $O(\Delta)$） | **26x–28x** |
| **SQLite WAL 4 读池并发**（写锁占用 60ms 期间 400 次并发 `SELECT`） | `>= 60 ms`（被写锁完全阻塞） | `0.66–0.73 ms`（零写锁等待） | **~82x–91x** |
| **记忆去重 Consolidation**（2,000 × 384d 向量，200 重复项） | `953.71 ms`（旧全量 cosine + 逐条删库） | `144.38 ms`（48 维 Cauchy-Schwarz 精确剪枝 SIMD + 单事务） | **6.6x**（纯 CPU，含 SQLite 读+事务删；相比临时建 HNSW 的 `3,362 ms` 快 **23.3x**） |
| **多模态 2MB PNG 请求体构建**（40 轮复发） | `28.27 ms`（每轮同步读盘 + Base64） | `4.84 ms`（`Arc<str>` 有界 LRU 缓存） | **5.8x**（消除全部磁盘 I/O 与重复编码） |
| **旧消息分层老化折叠 `age_mask_compact`**（10×32KB 读 + 5×16KB 写） | `405,914 chars` | `5,610 chars`（耗时 `0.92 ms`） | **压缩率 98.6%**（零 LLM 调用，保持 `Assistant↔Tool` 拓扑合法） |
| **`OpenAIClient::new` 构造与连接池复用**（200 次） | `0.30 ms` + 每次冷 TCP/TLS 握手（100–300ms） | `0.128 ms` + 全局共享连接池与按端点共享 `CircuitBreaker` | 消除跨 Run / Subagent / Channel 冷握手开销 |

---

## 八、 SQLite 与 JSONL 持久化深度审计与二次加固（2026-12-08）

针对 SQLite 与事件 JSONL（`~/.agverse/runs/*.jsonl`）及旧 `messages.json` 快照机制进行了逐层二次审查与加固，消除了剩余的锁争用、写放大、崩溃截断与索引盲区。

### 1. 审计发现与根治措施
1. **SQLite PRAGMA 顺序、Schema v3 索引与 WAL 维护 (`core/src/memory/storage.rs`)**
   - 将 `PRAGMA busy_timeout=5000` 调整为建连后的**第一条**语句（早于 `PRAGMA journal_mode=WAL`），并显式配置 `PRAGMA wal_autocheckpoint=1000`。
   - 升级 Schema 至 **v3**（`migrate_v3_indexes`）：删除与 `UNIQUE(session_id, msg_index)` 重复的冗余索引 `idx_session_msgs`，新增 11 个热点查询/级联删除索引（`idx_sessions_list`、`idx_sessions_project_list`、`idx_recall_session_created`、`idx_archival_created`、`idx_agent_memory_key_created`、`idx_agent_history_session`、`idx_wf_runs_session`、`idx_cronjob_runs_session`、`idx_conv_summaries_session`、部分索引 `idx_prompts_running`、`idx_channel_entries_type`），并以 `EXPLAIN QUERY PLAN` 单测锁死覆盖。
   - `Storage::maintain()` 升级为 `PRAGMA wal_checkpoint(TRUNCATE)`（遇忙自动降级 `PASSIVE`），防止长驻进程 `-wal` 文件无限膨胀。
2. **读写连接池全覆盖 + 消除 WAL `BEGIN DEFERRED` 写升级死锁**
   - 将 `project.rs`、`channel/store.rs`、`todo/mod.rs` 的全部热路径只读查询迁至 `storage.read_conn()` + `prepare_cached`。
   - 将 `session.rs`、`channel/store.rs`、`memory/reflection.rs` 中先读后写的多语句写事务统一升级为 `TransactionBehavior::Immediate`，彻底避免跨进程 WAL 读锁升级写锁绕过 `busy_timeout` 触发即时 `SQLITE_BUSY`。
   - 修复 `ProjectManager::delete` 裸删 `sessions` 遗留子表与磁盘目录的隐患，改为委托 `SessionManager::delete` 执行完整级联清理。
   - 优化 `SessionManager::resume`（`prepare_cached` + 空 JSON 快速跳过 + 直接 `serde_json::from_str::<Vec<ToolCall>>`），2.4MB 会话恢复降至 **0.33ms**；`commit_snapshot` 对损坏的旧 `messages.json` 隔离为 `.corrupt`/`.invalid` 而不阻断恢复。
3. **彻底消除中轮 `messages.json` 全量写放大 (`core/src/runtime/run/turn.rs`)**
   - 当 `SessionManager` 挂载时，`Run::save_session_snapshot` 改为单事务 $O(\Delta)$ SQLite WAL 实时检查点（`save_live_model_window_checkpoint_arc`），不再于每步工具调用时整文件重写数 MB 的 `messages.json`，彻底消除数百 MB SSD 写放大与 APFS/ext4 `mtime` 竞态；仅在无 SQLite 会话行时回退文件快照。
4. **JSONL 事件日志（`EventLog` / `RunManager` / Tauri / `Reflector` / `TraceCollector`）全面加固**
   - **独立阻塞写线程 + 突发合并刷盘**：`RunManager` 将 `EventLog` 写入器从 `tokio::spawn` 迁移至 `tokio::task::spawn_blocking`，批量合并突发事件（最多 64 条/批），在非瞬态事件或批次末尾刷盘，且在终端状态直接完成 SQLite 落盘，零阻塞 Tokio 异步工作线程。
   - **零二次序列化热环形缓存 + 跨轮转冷回放**：`EventLog::append_returning_json` 单次序列化复用于磁盘写入与 512 条内存 `recent_events` 环形缓存；Tauri `replay_since` 微秒级查环后即释放 `run_manager` 锁，未命中时在 `spawn_blocking` 中以 `EventLog::replay_raw_lines_since` 流式跨轮转备份（`.jsonl.2 → .jsonl.1 → .jsonl`）+ `fast_extract_seq` 快速跳过 + `SeqIdProbe` 零 payload 反序列化回放。
   - **崩溃截断 EOF 容错**：`EventLog::load`、`replay_since`、`replay_raw_lines_since` 与 `Reflector::load_event_log` 均自动容忍掉电/强杀造成的末尾无 `\n` 截断残行，同时仍严格拦截文件中部损坏。
   - **`Reflector::load_event_log` 与 `TraceCollector`**：前者改为 `spawn_blocking` 流式读取并按 4 个生命周期事件标签预过滤（跳过 95%+ 流式 delta 的 JSON 解析）；后者升级为 32KB `BufWriter` + `Drop` 自动刷盘。

### 2. 二次加固验收与 `--release` 实测数据
- **全工作区测试**：**1,112 passed, 0 failed**（`agent_core` 单测 1,041 + 集成 28、`agent-cli` 17、`agverse-gateway` 3、`app` 23），新增 Schema v3 索引计划校验与崩溃截断/跨轮转回放测试。
- **Contract Eval Gate (`./evals/run_contract.sh`)**：`pass@1=100% (10/10), harness_fail=0%`。

| 持久化热点（`--release`） | 优化前 | 优化后实测 | 提升 |
| :--- | ---: | ---: | ---: |
| **中轮快照落盘**（200×12KB msgs，15 个工具步） | `10.88 ms`（整文件重写 **12.2 MB** `messages.json`） | `4.05 ms`（单事务 $O(\Delta)$ SQLite WAL 检查点） | **2.7x** + 消除全量文件写放大与 `mtime` 竞态 |
| **`SessionManager::resume`**（200×12KB，2.4MB 对话） | 重复 `prepare` + 二次 `Value` 解析 | **`0.33 ms / 次`**（`prepare_cached` + 直解析） | 亚毫秒级会话恢复 |
| **`EventLog` 补发回放**（5,000 行 / 1.9MB，补拉尾 49 条） | `3.65 ms`（整文件 `read_to_string` + 全量反序列化再重序列化，且持锁同步读盘） | 冷盘流式 `0.31 ms` / 热环缓存 **`1.86 µs`**（无锁异步） | 冷盘 **11.6x** / 热命中 **1,967x** |


