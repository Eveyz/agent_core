# Plan 03: 多模型协议层（OpenAI Responses / Anthropic / DeepSeek）修复与重试熔断收敛

> **日期**: 2026-11-16  
> **状态**: Completed (2026-11-16)  
> **预计工作量**: 中型（建议分 4 个独立 Commit 提交）  
> **并行安全边界（Owned Files）**:
> - `core/src/client/mod.rs`
> - `core/src/client/providers.rs`
> - `core/src/client/streaming.rs`
> - `core/src/client/resilience.rs`
> - `core/src/error_recovery/mod.rs`
> - `core/src/runtime/run/mod.rs`（仅 `RecoveryContext` 初始化处）
> - `core/src/runtime/run/recovery.rs`
> - `core/src/types.rs`（如需补充 `Usage` / `reasoning` 序列化辅助字段）
>
> **禁止修改（避免与其他 Plan 冲突）**: `core/src/compressor.rs`（Plan 01）、`core/src/runtime/tool_*`（Plan 02）、`core/src/tools/*`（Plan 04）。

---

## 一、 背景与要解决的核心问题

当前 LLM 客户端层在单一 DeepSeek ChatCompletions 路径之外存在多处严重协议 Bug，直接导致切换 Claude、GPT-5/Codex（Responses API）或开启 Reasoning 模式时必现工具损坏、0% 缓存命中或 HTTP 400：

1. **OpenAI Responses API 并行工具调用 100% 损坏（`client/streaming.rs:141-148`）**：解析 `"response.output_item.done"` 时硬编码 `index: 0`，未读取 `v["output_index"]`，导致同轮多个工具调用互相覆盖 ID/名称并将 JSON 参数拼成非法字符串。
2. **ChatCompletions 丢弃多工具 Chunk 与非标字段报错**：
   - `streaming.rs:239-249` 只取 `tool_calls.first()`，丢弃同一 SSE chunk 中的第 2..N 个工具增量；
   - `client/mod.rs:153-157` 向所有非 NVIDIA 的 ChatCompletions 端点注入非标准 `"thinking": {"type": "enabled"}`，导致原生 OpenAI / OpenRouter / Gemini OpenAI 兼容接口直接返回 400 `Unknown parameter: 'thinking'`；
   - DeepSeek Reasoner（`deepseek-reasoner` / thinking 模式）在活跃工具循环中要求回传 `reasoning_content` 字段，而当前把 `<think>` 塞进 `content` 且 `Message.reasoning` 被跳过序列化；
   - `streaming.rs:44, 69, 83` 对错误/SSE 文本直接做 `&text[..200]` 字节切片，遇到中文等多字节 UTF-8 字符边界直接 panic。
3. **Anthropic Messages API 缓存 0% 命中 + 4 处必现 HTTP 400（`client/providers.rs:444-555`, `client/mod.rs:176-209`）**：
   - 把首条冻结 `System` 和尾部每轮变化的 `<context_injection>`（`Role::System`）全部拼进顶层 `body["system"]`，且只打 1 个缓存断点，导致每轮系统前缀缓存 100% 失效；
   - 并行 `Role::Tool` 被映射成多条连续 `{"role": "user", "content": [tool_result]}` 消息而非合并进单条 `user` 消息的 `content` 数组（Anthropic 400）；
   - 默认 `max_tokens: 8192` 小于硬编码 `thinking.budget_tokens: 10000` 且同时携带非 `1.0` 的 `temperature`（Anthropic 400）；
   - 当 `msg.reasoning` 为空时从 `content` 提取 `<think>` 构造了无 `signature` 的 `{"type": "thinking"}` 块（Anthropic 400）。
4. **非流式 `chat_completion`、Fallback 客户端与 `EscalateTokens` 损坏**：
   - `client/mod.rs:255-258` 硬编码读取 `json["choices"][0]["message"]["content"]`，在 `AnthropicMessages` 与 `Responses` 模式下永远失败；
   - `fallback_client` 直接复用主模型的 `body`（含错误的 `model_id` 与 `ApiMode` 格式）；
   - `runtime/run/mod.rs:401` 用 `max_context_tokens`（如 `200,000`）初始化 `RecoveryContext.max_tokens`，触发 `FinishReason::Length` 时 `EscalateTokens` 发送 `max_tokens = 300,000` 直接触发 400；
   - `send_with_retry`（10 次）每轮累加阈值仅 5 的 `CircuitBreaker`，一次网络抖动在第 5 次自熔断，叠加外层重试形成无意义的退避风暴。

---

## 二、 详细实施步骤（Step-by-Step）

### Step 1: 修复 SSE 流解析、完整 Token Usage 采集与 UTF-8 安全切片（`streaming.rs`, `types.rs`）

1. **修复 OpenAI Responses API 工具下标（`core/src/client/streaming.rs:141-148`）**：
   - 读取 `let index = v["output_index"].as_u64().unwrap_or(0) as usize;`（若支持流式参数增量 `response.function_call_arguments.delta`，同样按 `output_index` 累加，避免在 `done` 时与增量重复累加）。
2. **修复 ChatCompletions 多工具数组遍历（`streaming.rs:239-249`）**：
   - 将 `if let Some(tc) = tool_calls.first()` 改为 `for (fallback_idx, tc) in tool_calls.iter().enumerate()`，使用 `tc["index"].as_u64().map(|i| i as usize).unwrap_or(fallback_idx)` 推送全部 `StreamEvent::ToolCallDelta`。
3. **补齐完整输入/输出 Token Usage（`types.rs` + `streaming.rs`）**：
   - 在 `CacheUsage`（或 `TokenUsage`）中补充 `input_tokens: u64` 与 `output_tokens: u64` 字段（保持向后兼容默认 `0`）：
     - OpenAI ChatCompletions：解析 `usage.prompt_tokens`、`usage.completion_tokens`、`usage.prompt_tokens_details.cached_tokens`（以及 DeepSeek 的 `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`）；
     - OpenAI Responses：解析 `response.usage.input_tokens`、`output_tokens`、`input_tokens_details.cached_tokens`；
     - Anthropic Messages：`message_start` 解析 `message.usage.{input_tokens, cache_read_input_tokens, cache_creation_input_tokens}`，`message_delta` 解析 `usage.output_tokens`。
   - 这样既能让 Eval/Harbor 拿到精确的输入输出 Token 与真实成本，又能供 ContextEngine 校准上下文预算。
4. **消除全部裸字节切片（`streaming.rs:44, 69, 83` 及同文件其余位置）**：
   - 全部替换为 `crate::util::floor_char_boundary(s, max_bytes)`，严禁出现 `&s[..N]`。

---

### Step 2: 修复 Anthropic Messages API 协议与多层缓存断点（`providers.rs`, `client/mod.rs`）

1. **分离冻结 `System` 与尾部动态 `<context_injection>`（`core/src/client/providers.rs:430-555`）**：
   - 仅将 `messages` 开头的连续 `Role::System` 消息放入顶层 `body["system"]`（数组形态 `[{"type": "text", "text": ..., "cache_control": {"type": "ephemeral"}}]`）；
   - 对于出现在对话中间或末尾的 `Role::System`（如尾部的 `<context_injection>`）：**决不拼入顶层 `body["system"]`**！而是将其作为文本块 `{"type": "text", "text": content}` 追加到最后一条 `role: "user"` 消息的 `content` 数组末尾（若当前最后一条消息是 `assistant`，则追加一条新的 `role: "user"` 消息承载该动态上下文）。
2. **合并连续 `Role::Tool` 与同角色相邻消息（`providers.rs:510-521`）**：
   - 遍历构建 `api_messages` 时，如果上一条 `api_messages.last_mut()` 已经是 `"role": "user"`（例如前一个并行工具的 `tool_result`），直接把新的 `tool_result` 块 `push` 进上一条 `user` 消息的 `"content"` 数组，确保同批 N 个并行工具结果合并为 **1 条 `role: "user"` 消息**。
   - 同样确保不会出现连续两条 `"role": "assistant"` 或首条消息为 `"assistant"` 的情况（若 `api_messages.first()` 为 `"assistant"`，在最前补一条最小化 `"role": "user"` 引导块）。
3. **添加 Anthropic 3 点式缓存断点（`client/mod.rs` / `providers.rs`）**：
   - 断点 1：`body["tools"]` 最后一个工具定义加上 `"cache_control": {"type": "ephemeral"}`；
   - 断点 2：`body["system"]` 最后一个静态块加上 `"cache_control": {"type": "ephemeral"}`；
   - 断点 3：在历史对话最后一条稳定消息（即不含尾部动态 `<context_injection>` 的倒数第 1～2 条消息内容块）上打第 3 个 `"cache_control": {"type": "ephemeral"}`（严格不超过 Anthropic 最多 4 个断点的限制）。
4. **修复 Anthropic Thinking 参数冲突与无签名块（`providers.rs:462-481, 526-540`）**：
   - 删除 `473-481` 行无 `signature` 时从 `<think>` 硬造 `"type": "thinking"` 块的逻辑（无签名时直接剥离 `<think>`，避免触发 Anthropic 签名缺失 400）；
   - 当 `thinking_enabled == true` 时：
     - 设 `budget_tokens` 为 `min(configured_thinking_budget, max_output_tokens * 3 / 4)`，且若 `max_tokens <= budget_tokens`，自动将请求 `max_tokens` 提升至 `budget_tokens + 4096`（保证 `max_tokens > budget_tokens` 恒成立）；
     - **移除 `body["temperature"]`**（或仅在 `temperature == Some(1.0)` 时发送），符合 Anthropic Extended Thinking 规范。

---

### Step 3: 修复 DeepSeek / OpenAI ChatCompletions Thinking 兼容与非流式解析（`providers.rs`, `client/mod.rs`）

1. **按 Provider 精确门控 Thinking 请求字段（`client/mod.rs:145-165`）**：
   - 不要对所有 ChatCompletions 盲发 `"thinking": {"type": "enabled"}`！根据 `base_url` / `model_id` 精确路由：
     - DeepSeek 官方 / 兼容 V3.2+（`deepseek.com` 或显式配置支持该字段）：发送 `"thinking": {"type": "enabled"}`（若 `model_id == "deepseek-reasoner"` 则无需额外非标字段）；
     - OpenAI ChatCompletions `o1`/`o3`/`o4`/`gpt-5`：使用标准 `"reasoning_effort"` 参数，不发 `"thinking"` 对象；
     - 未知第三方 OpenAI-compat 端点：默认不注入未知顶层字段，避免 400。
2. **回传 `reasoning_content` 支持 DeepSeek Reasoner 工具循环（`providers.rs`）**：
   - 构建 ChatCompletions 历史消息时，对于活跃工具轮（最后一个 `Role::User` 之后）的 `Role::Assistant` 消息：若 `msg.reasoning.text` 存在（或 `content` 含 `<think>`），提取纯思考文本放入 JSON 的 `"reasoning_content"` 字段，并将 `"content"` 中的 `<think>...</think>` 剥离干净，满足 DeepSeek Reasoner 多步工具调用协议。
3. **补齐非流式 `LlmClient::chat_completion` 多协议响应解析（`client/mod.rs:235-263`）**：
   - 根据 `self.api_mode` 分支提取文本：
     - `ApiMode::ChatCompletions` -> `json["choices"][0]["message"]["content"]`
     - `ApiMode::AnthropicMessages` -> 拼接 `json["content"]` 数组中 `"type" == "text"` 的 `"text"`
     - `ApiMode::Responses` -> 优先 `json["output_text"]`，否则遍历 `json["output"]` 中 `"type" == "message"` 的 `"content"[*]["text"]`。

---

### Step 4: 修复 `EscalateTokens`、`fallback_client` 与收敛重试熔断（`error_recovery/mod.rs`, `run/mod.rs`, `client/mod.rs`, `resilience.rs`）

1. **修正 `EscalateTokens`（`runtime/run/mod.rs:401`, `error_recovery/mod.rs:168-173`）**：
   - `RecoveryContext.max_tokens` 必须用模型配置的**输出上限** `model_config.max_tokens.unwrap_or(8_192)` 初始化，绝不能传入 `max_context_tokens`；并给升级后的 `max_tokens` 加上模型输出硬上限 `cap`（例如 `model_capabilities::max_output_tokens(model_id)` 或 `32_768`）。
2. **修复 `fallback_client` 请求体重建（`client/mod.rs:296-330`）**：
   - 当主客户端失败切换 `fallback_client` 时，必须用 `fallback_client` 自身的 `model_id`、`api_mode` 与能力配置重新构建请求 `body` 和 URL/Headers，禁止把主模型的 JSON body 原封不动发给备用模型。
3. **收敛重试层数与修正熔断器计数（`client/mod.rs`, `agent_loop.rs`）**：
   - 将底层 `send_with_retry` 最大尝试次数从 `10` 收敛为 **`3`**（仅重试网络建连错误、`408`、`429` 遵从 `Retry-After`、`502/503/504`；对 `400/401/403/404/422` 立即返回绝不重试）；
   - **仅在整次 `send_with_retry` 最终耗尽失败时**调用 **1 次** `circuit_breaker.record_failure()`（而不是每次内部重试都记 1 次导致自己把自己熔断）；
   - 为非流式 `chat_completion` 内的退避 `sleep` 同样支持传入可选 `CancellationToken`（或在 `compact.rs` 外层用 `tokio::select!` 包裹取消令牌），确保点击 Cancel 时立即退出不卡 60s。

---

## 三、 验收标准与必写测试（Verification）

1. **Responses API 并行工具调用单测**（`streaming.rs`）：
   - 输入含 `output_index: 0` 和 `output_index: 1` 的两个 `"response.output_item.done"` 事件，验证 `ToolCallAccumulator` 产出 2 个独立 `ToolCall`，各自 `id`/`name`/`arguments` 完整合法。
2. **ChatCompletions 单 Chunk 多工具 & UTF-8 截断单测**（`streaming.rs`）：
   - 单条 SSE `delta.tool_calls` 含 2 个元素时，2 个均被解析；含中文的 500 字节 400 错误报文不会触发 UTF-8 切片 panic。
3. **Anthropic 请求体结构与缓存断点单测**（`providers.rs`）：
   - 给定 `[System(frozen), User("task"), Assistant(2 tool_calls), Tool(1), Tool(2), System("<context_injection>...")]`：
     - 断言 `body["system"]` **不包含** `<context_injection>`；
     - 断言两条 `Tool` 被合并进同一条 `"role": "user"` 消息的 `content` 数组，且 `<context_injection>` 位于最后一条 `"user"` 消息中；
     - 断言开启 `thinking` 且默认 `max_tokens=8192` 时，生成的 `body["max_tokens"] > body["thinking"]["budget_tokens"]` 且不含冲突的 `temperature`。
4. **`EscalateTokens` 与熔断器单测**：
   - 验证 `FinishReason::Length` 升级后 `max_tokens` 为 `8192 -> 12288`（而非 `300,000`）；验证单次请求内部重试不会提前自锁熔断器。

### 执行验证命令
```bash
cargo test -p agent_core client
cargo test -p agent_core streaming
cargo test -p agent_core providers
cargo test -p agent_core error_recovery
```
