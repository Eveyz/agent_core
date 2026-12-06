# Plan 01: Context Engine、单轮长任务压缩与 KV-Cache 体系重构

> **日期**: 2026-11-16  
> **状态**: Completed (2026-11-16)  
> **预计工作量**: 中大型（建议分 4 个独立 Commit 提交）  
> **并行安全边界（Owned Files）**:
> - `core/src/context.rs`
> - `core/src/compressor.rs`
> - `core/src/hygiene.rs`
> - `core/src/hygiene/policy.rs`
> - `core/src/runtime/run/compact.rs`
> - `core/src/runtime/run/context.rs`
>
> **禁止修改（避免与其他 Plan 冲突）**: `core/src/client/*`（由 Plan 03 负责协议侧断点）、`core/src/tools/*`（由 Plan 04 负责）、`core/src/channel/*`（由 Plan 05 负责）。

---

## 一、 背景与要解决的核心问题

当前 `ContextEngine` + `Compressor` + `hygiene` 在短对话中表现良好，但在真实长程编码任务（1 条 `Role::User` + 30～80 轮工具调用）下存在以下阻断性缺陷：

1. **单轮长 ReAct 任务压缩 100% 空转**：`chunked_drop_to_target`（`context.rs:1155`）、`snip_compact` / `dedup_compact` / `chunk_compact`（`compressor.rs:485-590`）以及 `prepare_summary_compact`（`compressor.rs:658`）全部依赖多条 `Role::User` 边界，并把最后一条 `User` 之后划为不可压缩禁区。只有 1 条 `User` 时全部退化为空操作。
2. **消息数与用户轮数单位混淆**：`runtime/run/compact.rs:169, 229` 将 `self.context.len()`（包含 `Assistant`/`Tool` 的总消息数）乘比例后传给按 `Role::User` 计数的 `prepare_summary(num_turns)`，导致多轮带工具会话中 `turn_boundaries.len() <= num_turns` 恒成立，LLM 摘要压缩永远返回 `None`。
3. **兜底 `micro_compact` 自毁会话协议**：`context.rs:978-1011` 不看角色直接 `drain(..split_point)`，删掉首条原始 `User` 指令、切断 `Assistant(tool_calls) → Role::Tool` 配对留下孤儿 `Tool`，并在 `messages[0]` 插入 `Role::Assistant`（`apply_summary` 在 `compressor.rs:759, 783` 同样在下标 `0` 插 `Role::Assistant`），导致后续所有请求永久返回 HTTP 400。
4. **分段预算错配腰斩项目规则**：`runtime/run/context.rs:90-226` 将 ~2,500 tokens 的全局 `agverse.md` + 当前仓库 `AGENTS.md`/`agverse.md` + `.agverse/rules` + Core Memory 塞进 `active_memory`，但 `context.rs:374` 硬编码 `max_tokens: 600` 头尾截断，导致夹在中间的当前仓库规范每轮被静默截掉 ~75%，且静态项目规则放尾部无法命中前缀缓存。
5. **Token 漏算、重复注入与缓存破坏**：
   - `current_token_count()`（`context.rs:800-808`）漏算 `tools: &[ToolDefinition]` Schema（4K–15K tokens）及 `msg.images`；
   - `messages[0]` 内的散文 `TOOL CATALOG` 与 API `tools` JSON 重复，`skill_load` 返回值与 `loaded_skills` 动态段重复；
   - `environment` 段包含秒级时间戳 `%H:%M:%S`（`context.rs:1214`）；
   - `hygiene.rs:80-130` 跨用户轮剥离旧 `<think>` 击穿已缓存历史前缀；`hygiene.rs:285-291` 截断活跃轮 `reasoning.text` 破坏签名；`policy.rs:42` 漏了 `"repl"` 导致 >4KB REPL 代码被抹掉；
   - `prefix_to_token_budget` / `suffix_to_token_budget`（`context.rs:1344-1384`）字符二分重复执行 ~25 次全量 BPE 编码。

---

## 二、 详细实施步骤（Step-by-Step）

### Step 1: 修正 Token 账本与高性能 BPE 截断（`core/src/context.rs`, `core/src/hygiene/policy.rs`）

1. **计入工具 Schema 与多模态图片开销（`core/src/context.rs`）**：
   - 在 `ContextEngine` 中新增字段 `tool_definitions_tokens: usize` 和 `token_calibration_ratio: f64`（默认 `1.0`，范围 clamp 在 `0.7..=1.8`）。
   - 提供 `pub fn set_tool_definitions_tokens(&mut self, tools: &[crate::types::ToolDefinition])`：对 `serde_json::to_string(tools)` 计算一次 `rough_token_count` 并缓存（仅在工具变更时重算）。
   - 提供 `pub fn calibrate_from_provider_usage(&mut self, actual_prompt_tokens: u64)`：当 `actual_prompt_tokens > 0` 且当前估算值 `est > 256` 时，使用指数平滑更新 `token_calibration_ratio = (0.7 * self.token_calibration_ratio + 0.3 * (actual as f64 / est as f64)).clamp(0.8, 1.6)`。
   - 在 `message_token_count(msg: &Message)`（`context.rs:1271`）中累加 `msg.images`：每张图片按固定估算（例如 `1_000` tokens，或根据字节长度估算 `768..1600` tokens）计入，禁止计为 `0`。
   - `current_token_count(&self)` 返回 `((system_tokens + injection_tokens + self.tool_definitions_tokens + messages_tokens) as f64 * self.token_calibration_ratio).ceil() as usize`。
2. **将字符二分截断改为单次 Token 切片解码（`core/src/context.rs:1344-1384`）**：
   - 重写 `prefix_to_token_budget` 与 `suffix_to_token_budget`：直接使用 `BPE` `encode_with_special_tokens(text)` 得到 `Vec<usize>`（或 tiktoken rank slice），若 `tokens.len() <= max_tokens` 原样返回；否则取 `&tokens[..max_tokens]` / `&tokens[tokens.len() - max_tokens..]` 调用 `bpe.decode(...)`（处理可能的 UTF-8 边界截断回退 1~3 个 token），将复杂度从 $O(N \log N)$ 降为 $O(N)$。
3. **豁免 `repl` 参数截断（`core/src/hygiene/policy.rs:42`）**：
   - 将 `CONTENT_BEARING_ARG_TOOLS` 更新为 `&["write_file", "edit", "repl"]`，防止有状态 REPL 执行的长代码在下一轮被替换成摘要。

---

### Step 2: 重划上下文分段、消除双倍注入与修正时间戳粒度（`core/src/context.rs`, `core/src/runtime/run/context.rs`）

1. **拆分静态项目指令与动态记忆**：
   - 在 `ContextEngine::init_segments`（`context.rs:318`）新增第 9 个标准段 `"project_instructions"`：
     - `Stability::Stable`（放入冻结前缀以命中 KV Cache！）
     - `priority`: 紧随 `"principles"` 之后
     - `max_tokens`: `3_500`
   - 在 `Run::refresh_context_segments`（`runtime/run/context.rs:90-226`）中：
     - 将会话启动时确定的 `{cwd}/agverse.md`、`{cwd}/AGENTS.md`、`{cwd}/agverse.local.md` 以及全局/默认 `.agverse/rules` 放入 `context.set_project_instructions(...)`（仅在内容变化时更新，正常会话内完全不变）；
     - 动态 `active_memory` 段只保留：Memory Mode 提示 + Core Memory blocks + 全局跨项目精简目录 + 路径动态匹配的规则 + `recall_gate` 结果，并将其 `max_tokens` 从 `600` 提升至 `1_800`。
2. **移除重复注入**：
   - 在 `ContextEngine::init_segments` 中默认禁用散文版 `"tool_catalog"` 段（或仅当模型不支持原生 `tools` 参数时启用），并在 `core/src/prompt.rs` 中将 `"Only call tools that appear in your available tool list / tool catalog"` 改为以原生可用工具列表为准，省下每轮 ~1,500 tokens 并避免 >2,000 tokens 截断误导。
   - 当某个 Skill 已处于激活状态并注入 `loaded_skills` 段时，在历史消息压缩/清理或 `skill_load` 返回值策略上避免同一份 `SKILL.md` 全文重复占用双倍预算（例如：若该 `call_id` 对应的 skill 当前仍在 `active_skills` 集合中，`hygiene` 可将该历史 `Role::Tool` 消息折叠为 `"[Skill '<name>' is active — full instructions are in <context_injection> Loaded Skills]"`）。
3. **降低环境时间粒度（`context.rs:1211-1215`）**：
   - `build_environment_string` 将 `now.format("%Y-%m-%d %H:%M:%S %Z")` 改为仅输出日期 `"Current Date: %Y-%m-%d (%Z)"`，消除每秒跳动的缓存噪声。
4. **修复 `hygiene` 对缓存和签名的破坏（`core/src/hygiene.rs`）**：
   - **禁止**在普通 `hygiene::sanitize` 中调用 `strip_historical_thinking`（否则用户发第 2 轮消息时会改写第 1 轮已缓存前缀）；仅保留在发生 Compaction 边界（`strip_thinking_after_compact`）时剥离历史 `<think>`。
   - 在 `truncate_assistant_thinking`（`hygiene.rs:285-291`）中：如果 `reasoning.signature.is_some() || reasoning.encrypted_content.is_some()`，**严禁截断 `reasoning.text`**，确保 Anthropic/OpenAI 签名校验绝不因截断报 400。

---

### Step 3: 实现“单轮 ReAct 内部闭合组压缩”并彻底修复消息拓扑（`core/src/compressor.rs`, `core/src/context.rs`, `core/src/runtime/run/compact.rs`）

1. **定义原子消息组（Atomic Turn/Step Group）**：
   - 在 `compressor.rs` 中实现辅助函数 `partition_atomic_groups(messages: &[Message]) -> Vec< Range<usize> >`：
     - 规则 A：`Role::User` 单独成组（特殊标记 `is_user_prompt = true`）；
     - 规则 B：`Role::Assistant` 若带 `tool_calls`（非空），必须与紧随其后的所有 `Role::Tool` 消息捆绑为**同一个不可分割原子组**；
     - 规则 C：纯文本 `Role::Assistant` 单独成组。
   - 任何丢弃、截断、摘要切分点 `split_idx` **必须严格落在原子组边界上**，并在切分后做二次断言（`assert_valid_message_topology`）：
     1. 绝不出现没有前置对应 `Assistant(tool_calls)` 的孤儿 `Role::Tool`；
     2. 绝不出现带 `tool_calls` 但缺少对应 `tool_call_id` 结果的残缺 `Role::Assistant`；
     3. 首条非 System 消息（`messages[0]`）**必须是 `Role::User`**（兼容 Anthropic / Gemini / OpenAI 全平台）。
2. **修正 `[RollingSummary]` 的角色载体（`compressor.rs:734-786`, `context.rs:1056-1165`）**：
   - 将 `[RollingSummary]` 从 `Message::assistant(...)` 改为 **`Message::user("[RollingSummary]\n...")`**（或当 `messages[0]` 是原始 `User` 任务且处于单轮模式时，插入在原始 `messages[0]` **之后**，即 `messages[0] = 原始 User 任务`，`messages[1] = Assistant("Understood, working on the task.")` 或合并为结构化 `User` 摘要块，确保不会出现首条 `Assistant`）。
   - 更简洁稳妥的统一拓扑：
     - **单用户轮模式**（整个 `messages` 只有 1 条真实 `Role::User` 在开头）：**永远保留原始首条 `Role::User` 任务描述不丢弃**！将第 1 个原子工具组到倒数第 `K`（例如保留最近 `6` 个原子工具组）之间的所有旧工具组，折叠替换为：
       - 一条 `Message::assistant("[Working history compacted — see summary below]")` + 一条 `Message::user("[RollingSummary]\n...")`（这样 `User -> Assistant -> User(RollingSummary) -> Assistant(tool_calls) -> Tool ...` 在 OpenAI、Anthropic、Gemini 上 100% 角色合法交替，且原始任务一字不丢！）。
     - **多用户轮模式**（存在 ≥2 条真实 `Role::User`）：当丢弃旧 `User` 轮次时，将 `[RollingSummary]` 作为 `Message::user` 放在 `messages[0]`，若紧随其后的原消息也是 `Role::User`，在输出或合并时保持清晰分隔。
3. **解锁单轮长任务的 Stage 1–3 与 Chunked Drop**：
   - 在 `chunked_drop_to_target`（`context.rs:1118`）中：若找不到第二个 `Role::User` 边界（单轮长 ReAct），自动启用**单轮内部原子工具组丢弃**——保留首条原始 `Role::User`，结合 `FileLedger` 更新 `[RollingSummary]`，直接整块丢弃早期闭合工具组直到接近 `target_tokens`（保留至少最近 `min_keep_recent` 个原子工具组）。
   - 在 `snip_compact` / `dedup_compact` 中：即使在当前活跃 `User` 轮内部，也允许对**距今超过 `gradient_keep_recent`（例如 6 步）以前的旧 `Role::Tool` 输出**执行去重与瘦身。
4. **修复 `compact.rs` 单位混淆与彻底移除危险 `micro_compact`**：
   - 在 `runtime/run/compact.rs:169, 229` 中：不要把 `self.context.len()`（总消息数）传给 `prepare_summary`！改为传入目标移除比例 `remove_fraction: f64`（如 `0.5`），由 `Compressor::prepare_summary_by_budget` 按**原子组粒度**（支持多用户轮和单用户轮内部工具组）选出前 40%~60% token 的旧原子组生成 `SummarizeRequest`。
   - 构造摘要 LLM 请求时（`compact.rs:178, 239`），改为 `[Message::system("You are a precise context summarizer. Output valid JSON only."), Message::user(&request.prompt)]`，确保包含 `Role::User`。
   - **彻底重写 `fallback_micro_compact` / `ContextEngine::micro_compact`**：严禁盲切下标！兜底时调用确定性的“按原子工具组边界丢弃 + `FileLedger` 注入 `[RollingSummary]`”，并运行 `debug_assert!(is_valid_topology(&self.messages))`。

---

## 三、 验收标准与必写测试（Verification）

Agent 完成修改后必须补充并通过以下测试：

1. **单轮 50 步 ReAct 自动压缩测试**（写在 `core/src/compressor.rs` 与 `core/src/runtime/run/compact.rs`）：
   - 构造 `1 条 Role::User("Implement feature X") + 40 组 (Assistant[tool_calls] + Tool[20KB output])`，触发 `maybe_compact` 与 `force_compact`：
   - 断言压缩后 token 数显著下降至阈值以下；
   - 断言原始 `"Implement feature X"` 仍完整保留在 `messages[0]`；
   - 断言无任何孤儿 `Role::Tool`、无残缺 `tool_calls`、`messages[0].role == Role::User`；
   - 断言 `full_transcript` 长度与内容一字未改。
2. **多轮带工具会话 `prepare_summary` 回归测试**：
   - 构造 3 条 `Role::User`，每轮各带 10 组工具调用（共 63 条消息），验证 `prepare_summary` 能正确选中前 1~2 轮而不返回 `None`。
3. **项目指令不被 600-token 截断测试**：
   - 构造 2,000 字符全局 `agverse.md` + 2,500 字符项目 `AGENTS.md`，验证 `project_instructions` 段完整保留在 `assemble_system_prompt()`（冻结前缀）中，无 `middle truncated`。
4. **签名保护与 `repl` 参数保留测试**：
   - 带 `signature` 的 10KB `reasoning.text` 经 `hygiene::sanitize` 后一字未改；`repl` 6KB `"code"` 参数经 `hygiene::sanitize` 后完整保留。

### 执行验证命令
```bash
cargo test -p agent_core context
cargo test -p agent_core compressor
cargo test -p agent_core hygiene
cargo test -p agent_core compact
```
