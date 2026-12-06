# Plan 05: Channel 多智能体工作区收敛、记忆检索修复与历史死代码清理

> **日期**: 2026-11-16  
> **状态**: Completed (2026-11-16)  
> **预计工作量**: 中大型（建议分 4 个独立 Commit 提交）  
> **并行安全边界（Owned Files）**:
> - `core/src/channel/*`
> - `core/src/agent_swarm/*`
> - `core/src/agent_messaging/*`
> - `core/src/agent_registry/runner.rs`
> - `core/src/workflow/runtime/engine.rs`
> - `core/src/workflow/runtime/workflow_mention.rs`
> - `core/src/memory/mod.rs`
> - `core/src/memory/recall.rs`
> - `core/src/memory/hnsw.rs`
> - `core/src/memory/bm25.rs`
> - `core/src/tools/archival_memory.rs`
> - `core/src/runtime/brain.rs`（仅 `BM25`/`HNSW` 与 `Arc<EmbeddingModel>` 初始化）
> - `gateway/src/*`
> - 待清理废弃模块：`core/src/teams/*`、`core/src/worktree/*`、`core/src/workflow/executor.rs`
>
> **禁止修改（避免与其他 Plan 冲突）**: `core/src/context.rs` / `compressor.rs`（Plan 01）、`core/src/runtime/event_log.rs` / `tool_scheduler.rs`（Plan 02）、`core/src/client/*`（Plan 03）、`core/src/tools/{shell,edit,read_file,grep,glob}.rs`（Plan 04）。

---

## 一、 背景与要解决的核心问题

当前多智能体层（尤其是正在推进的 `Channel` 协作模型）与记忆检索层存在多处数据污染、阻塞风险和四代架构叠加冗余：

1. **Channel Git Worktree 引发“每条回复挂 200 个源码附件” + `apply_back` 覆盖用户仓库（高危！）**：
   - `ChannelStore::create`（`channel/store.rs:559-626`）把 `~/.agverse/channels/<id>/workspace` 检出为完整 `git worktree`；
   - 每次发言结束调用 `record_speaker_post -> list_artifacts`（`room.rs:665-672`, `store.rs:914-972`）递归扫描整个 worktree（甚至未跳过 `target`/`node_modules`），将按字母排序的前 **200 个仓库源码文件** 当作附件卡片挂在每条消息上并注入后续 Reviewer Prompt！
   - 更危险的是 `workspace_changed_files`（`store.rs:988-1030`）：当 Agent 在 worktree 里执行过 `git commit`（导致 `git status` 和 `git diff HEAD` 均为空）时，代码回退调用 `list_artifacts_under`，导致用户点 `apply_back` 时用前 200 个未修改文件直接覆盖主工作区，且完全忽略重命名与删除文件、不做符号链接越界检查，删除 Channel 时也不执行 `git worktree remove` 清理分支。
2. **Channel 协调器阻塞锁、角色误判、共享 Session 互踩与内存泄漏**：
   - `coordinate.rs:551-560` 在同步 `post_message` 内调用 `tokio::task::block_in_place`（在单线程运行时直接 panic），且 Tauri 侧闭包调用 `run_manager.blocking_lock()` 造成最长 15s 全局阻塞；
   - `infer_roles`（`coordinate.rs:596-623`）对整段 `system_prompt` 做子串匹配 `"test"`/`"verify"`，把所有写着“修改后跑测试”的 Coder 误判为 `AgentRole::Review`；`speakers.rs:18-45` 对末尾状态词 `COMPLETED`/`VERIFIED` 无法容忍标点或 Markdown 加粗；
   - `CustomAgentRunner::run`（`agent_registry/runner.rs:418`）在 `Projected` 模式下每次发言都用当前发言人的投影视图覆盖同一个 `channel.session_id` 的 `session_messages`；
   - `ChannelRoom.live: Vec<LiveTurn>`（`room.rs:928-946`）只增不删永久泄漏；`ChannelCommand::{ResolveApproval, ProvideInput}`（`room.rs:473-478, 1245-1276`）丢弃审批结果与用户输入文本。
3. **记忆系统双算 Embedding、重复加载 ONNX、HNSW 丢新记忆与索引四端割裂**：
   - `MemoryManager::store_conversation_for_session_precomputed`（`memory/mod.rs:363`）调 `self.recall.store(..., None)` 忽略预计算向量，导致每条消息跑 **2 次** ONNX 推理；
   - `CustomAgentRunner::build_agent_memory_store`（`runner.rs:507-516`）在每次自定义 Agent 发言时都从磁盘重新加载一次 ONNX 模型；
   - `HNSWIndex::search`（`memory/hnsw.rs:96-123`）先把启动图搜满 `top_k=150` 再追加运行期 `fallback` 并直接 `truncate(150)`，导致历史记录 ≥150 条后**本次运行新写入的所有记忆 100% 搜不到**；
   - `ArchivalMemorySearchTool`（`tools/archival_memory.rs:116`）硬编码只走关键词搜索，完全没用上已存储的向量；`BM25` 和 `HNSW` 只在 Tauri 初始化，CLI/TUI/Gateway 永远为 `None`；`recall_gate` 只搜当前会话而非历史跨会话。
4. **后台空轮询、Gateway 跨请求串台与四代死代码堆积**：
   - `workflow/runtime` 100ms SQLite 全量事件重放轮询 + `AgentInboxDispatcher` 250ms 永久空轮询；
   - `gateway/src/runs.rs:47-52` 与 `agents.rs:51-62` 在并发请求间直接改写全局共享 `RunManager` 的模型/模式；
   - `core/src/teams/`、`core/src/worktree/`、`core/src/workflow/executor.rs` 已 100% 无生产调用。

---

## 二、 详细实施步骤（Step-by-Step）

### Step 1: 修复 `Channel` 工作区 Diff、`apply_back` 安全与生命周期（`core/src/channel/*`）

1. **记录基线 Commit 并精确计算变更文件（`channel/store.rs`）**：
   - 在 `channel_workspaces`（或 Channel 元数据 JSON / SQLite 列）中，创建 git worktree 时记录创建时刻的 `base_commit`（`git rev-parse HEAD`）。
   - 重写 `workspace_changed_files` / `list_artifacts`：
     - **对于 Git Worktree 型 Channel**：严禁递归遍历整个工作树把源码当附件！改为对比 `base_commit` 与当前工作树状态（合并 `git diff --name-status -z <base_commit>` 与未跟踪文件 `git ls-files --others --exclude-standard -z`），精确得到本次 Channel 真正新增（`A`/`?`）、修改（`M`）、重命名（`R`）、删除（`D`）的文件列表！若相对 `base_commit` 零改动，返回**空列表 `vec![]`**（绝不回退到 `list_artifacts_under` 扫出 200 个未修改源码文件！）。
     - **对于非 Git 纯 Scratch 目录型 Channel**：`collect_artifacts` 也必须跳过 `node_modules`、`target`、`dist`、`build`、`.venv` 等构建目录。
2. **修复 `apply_back` 与路径/符号链接安全（`channel/store.rs:342-383, 1032-1040`）**：
   - `apply_back` 同步处理删除（`D`）与重命名（`R`）：在 worktree 中被 Agent 删除的跟踪文件同步从目标仓库移除（先检查无未保存冲突）；`resolve_workspace_child` 检查 `symlink_metadata`，禁止跟随指向 worktree 外部的软链接读写或删除。
   - 删除 Channel（`ChannelStore::delete`）时：若为 git worktree，自动执行 `git worktree remove --force <workspace>` 与清理对应 `channel/<short_id>` 临时分支，防止残留孤儿 worktree 锁死分支。
3. **修复 `ChannelRoom` 与 `Coordinator` 状态 Bug（`room.rs`, `coordinate.rs`, `speakers.rs`, `runner.rs`）**：
   - **修复 `LiveTurn` 泄漏**：在发言结束（`record_speaker_post`）、Run 完成/取消/失败时，立即从 `self.live` 中移除对应 `(channel_id, run_id, agent_id)` 的 `LiveTurn`；
   - **修复 SQL `update_turn` 误伤排队轮次（`room.rs:1869-1886`）**：按具体 `turn_id`（或 `LIMIT 1` 最早活跃行）更新，避免把同一 Agent 后续 `queued` 的待执行轮次一并改掉；
   - **修复共享 `session_id` 互相覆盖（`agent_registry/runner.rs:405-428`）**：在 `CustomAgentContextMode::Projected` 模式下（Channel 发言），权威历史已在 `channel_posts` 表中，**禁止**调用 `session_manager.save(Some(&session_id), ...)` 反复覆写共享 `session_messages`；
   - **改进 `coordinate.rs` 与 `speakers.rs`**：将意图分类移到调用 `post_message` 之前的异步阶段（消除 `block_in_place` + `blocking_lock`）；`infer_roles` 仅匹配 `agent.name` 和 `agent.description`（不再扫描整篇 `system_prompt` 正文里的 `"test"`/`"verify"`）；`speakers.rs` 解析末行状态词时先 `trim` 掉首尾 `*`、`` ` ``、`.`、`!`、空白字符（使 `**VERIFIED**` 或 `COMPLETED.` 都能正确识别）。

---

### Step 2: 修复记忆检索精度、消除重复 Embedding 并下沉索引构建（`memory/*`, `brain.rs`, `runner.rs`, `tools/archival_memory.rs`）

1. **消除双倍 ONNX 计算与每轮模型重载**：
   - 在 `MemoryManager::store_conversation_for_session_precomputed`（`core/src/memory/mod.rs:355-386`）中，为 `RecallMemory::store` 增加 `precomputed_embedding: Option<&[f32]>` 参数并透传进去，彻底避免持锁期间再跑第 2 次 `embed_single`；
   - `BM25Index::insert` 避免每单条消息立刻调重型 `writer.commit()`（改为按批次或由后台守护线程定时 commit）；
   - 在 `CustomAgentRunner`（`core/src/agent_registry/runner.rs:507-516`）中直接复用 `self.brain.embedding_model()`（`Arc<EmbeddingModel>`），严禁每次 `run()` 从磁盘 `EmbeddingModel::new` 重新初始化 ONNX Session！
2. **修复 `HNSWIndex::search` 新记忆被截断 Bug（`core/src/memory/hnsw.rs:96-123`）**：
   - 将启动图搜索结果与 `self.fallback` 动态列表统一携带距离 `(id, distance)` 合并排序（按距离升序），去重后再 `truncate(top_k)`，保证运行期新插入的高相关记忆排在前面不被丢弃。
3. **修复 `recall_gate` 检索范围与缓存 + 激活 `ArchivalMemory` 混合检索**：
   - `recall_gate`（`RecallIntent::AutoInject`）：改为跨会话检索（**排除当前 `session_id` 已在上下文窗口内的消息**！），且对同一条 `last_user` 查询结果在当前 `Run` 内缓存复用，不在后续 20 个工具子轮次重复跑 ONNX + SQLite；
   - `ArchivalMemorySearchTool`（`core/src/tools/archival_memory.rs:116`）：当 `embedding_model` 可用时优先调用向量 + 关键词混合检索（RRF 合并 `archival.search` 与 `search_by_keyword`），不再只用 `LIKE` 关键词匹配；
   - 将异步后台构建 `BM25` + `HNSW` 的逻辑从 `app/src-tauri/src/lib.rs` 下沉到 `Brain::from_config`（当启用 `deep` 记忆且存在 Tokio runtime 时自动后台初始化），使 CLI / TUI / Gateway 也享有完整混合检索。

---

### Step 3: 事件驱动化（消灭后台轮询）与 Gateway 并发隔离（`workflow/runtime/*`, `agent_messaging/*`, `gateway/*`）

1. **用 `Notify` / `watch` 替换 100ms & 250ms SQLite 轮询**：
   - 在 `DurableWorkflowRuntime` 中维护状态变更 `tokio::sync::Notify`（或 per-workflow `watch::Sender`），子工作流状态推进时主动唤醒等待者，将 100ms 轮询降为兜底长间隔（如 5s）；
   - 在 `AgentInboxDispatcher` 中增加唤醒信号 `Notify`：投递新收件箱消息时主动 `notify_one()`，无活跃消息时挂起等待（兜底对账间隔从 `250ms` 放宽至 `10s`），且在纯 `Channel` 对话中不再创建无意义的影子 `SwarmRun`。
2. **修复 Gateway 并发模型/模式串台（`gateway/src/runs.rs`, `agents.rs`）**：
   - 为 `CreateRunRequest` 增加可选覆盖字段 `model_override: Option<String>` 与 `mode_override: Option<AgentMode>`，在创建单个 `Run` 时局部生效，**禁止**在 HTTP handler 里调用全局 `state.run_manager.switch_model(...)` / `set_mode(...)` 污染其他并发请求；并将 Gateway 的 Agent 存储对齐复用 `core::agent_registry`。

---

### Step 4: 清理已确认废弃的四代遗留死代码

核对无外部引用后彻底移除以下死代码模块及关联未使用告警：
1. 删除 `core/src/teams/`（已在注释标记 `DEPRECATED (PLAN-0009)`，全仓零调用）及 `core/src/lib.rs` 对应导出；
2. 删除 `core/src/worktree/` 及 `RunManager::cleanup_worktree`（全仓无创建调用且恒报错）；
3. 删除已被 `DurableWorkflowRuntime` 完全替代的旧版 `core/src/workflow/executor.rs` 及其死事件变体；
4. 修复 `WorkflowMentionCompiler`（`workflow_mention.rs:132`）硬编码 `EffectPolicy::ReadOnly` 问题，改为根据子工作流内部节点最高副作用推导 `EffectPolicy`。

---

## 三、 验收标准与必写测试（Verification）

1. **Channel Git Worktree 零污染 & `apply_back` 精确性单测**（`core/src/channel/room_tests.rs` / `tests.rs`）：
   - 在含 50 个文件的测试 Git 仓库上创建 Channel：Agent 仅纯文本回复未改文件时，`post.artifacts` 必须为空（不再挂出 50 个源码文件）；
   - Agent 修改 `a.txt`、删除 `b.txt` 并在 worktree 内执行 `git commit` 后，调用 `apply_back`：主仓库中 `a.txt` 更新、`b.txt` 删除，其余 48 个文件 `mtime` 与内容保持未动；删除 Channel 后 `git worktree list` 无残留。
2. **Coordinator 角色推断与状态词解析单测**：
   - `system_prompt` 含 `"Always run cargo test to verify your implementation"` 的 `"Rust Coder"` Agent 不会被误判为 `AgentRole::Review`；
   - 末行输出 `"**VERIFIED.**"` 与 `` "`COMPLETED`" `` 均能正确解析出对应状态信号。
3. **记忆 HNSW 合并排序与单次 Embedding 单测**：
   - 构造初始含 200 条向量的 `HNSWIndex`，运行期 `insert` 1 条与查询完全相同的向量，`search(..., 10)` 第 1 名必须命中该新插入记录；
   - 统计 `store_conversation_for_session_precomputed` 调用期间 `embed_single` 执行次数为 `0`（不重复计算）。
4. **全工作区编译零新增死代码警告**：
   - `cargo check --workspace` 与测试全绿。

### 执行验证命令
```bash
cargo test -p agent_core channel
cargo test -p agent_core memory
cargo test -p agent_core workflow
cargo test -p agverse-gateway
cargo check --workspace
```
