# Model Provider 配置升级、模型能力自动发现与 Chat 思考等级切换方案

**Date:** 2026-12-08  
**Author:** AI Architecture & Product Proposal  
**Status:** Implemented (2026-12-08)

---

## 1. 目标与核心原则

针对当前 `Settings > Provider` 配置原始、模型能力靠手填、Chat 界面无法直接调整 Thinking Level 的问题，本次改造遵循 5 条核心原则：

1. **知名 Provider 开箱即用**：内置主流国际/国内/本地 Provider 预设目录，用户选定后只需粘贴 **API Key**（本地 Ollama/LM Studio 甚至免 Key）即可一键连接。
2. **可用模型与规格自动抓取 + 三层补全**：自动拉取该 Key 实际可调用的模型列表，并自动补齐 `context_tokens`、`max_output_tokens`、`supports_thinking`、`effort_levels`、`supports_images` 等参数，彻底告别手抄文档。
3. **Custom Provider 保留完整自由度**：内置目录之后提供标准 `Custom Provider`（自定义 Base URL / 协议 / 模型），同时仍支持尝试自动拉取 `/models` 或手动补充模型 ID。
4. **已配置数据 100% 零破坏兼容**：现有 `~/.agverse/config.toml` 中所有 `[providers.*]`（如 `nividia`、`volceengine`、`openrouter`、`deepseek`、`ollama`、`zhipu` 等）保持原样不动；不仅不改动既有键名与模型，还通过 `base_url` 自动识别其所属 Provider 能力，让旧配置也能直接享受「一键同步模型」与「Chat 切换思考等级」。
5. **Chat 界面一等公民 Thinking Level 切换**：在输入框工具栏模型选择器旁边增加直观的 Thinking Level 快捷控件，做到「一眼可见当前思考档位、一键切换、真正按 Provider 协议落到 API 请求体」。

---

## 2. 现状代码审视（已核实的痛点与隐藏 Bug）

在设计新方案前，逐文件排查发现当前实现除交互原始外，还存在 **7 个底层代码级 Bug / 断层**：

| # | 位置 | 问题描述 | 影响 |
|---|------|----------|------|
| 1 | `app/src/components/settings/ProviderTab.tsx:286` | 新建 Provider 默认写入 `max_context_tokens: 32768`，而后端 `resolve_context_tokens()` (`core/src/model_capabilities.rs:159`) 仅在值等于 `128_000` 时才触发注册表自动识别。 | 通过 UI 新建的任何 Provider，若不手填每行 Context，模型上下文会被静默锁死在 `32K`。 |
| 2 | `app/src/components/settings/ProviderTab.tsx:757` + `app/src/store.ts:107` | 点击 `Set default` 派发 `setDefaultModel`，但 `store.ts` 的 `isConfigPersistingAction` 未包含该 action，且未调用 `switch_model`。 | 在 Provider 设置页点 `Set default` 既不写入 `config.toml`，也不切换当前运行态模型。 |
| 3 | `app/src/features/settings/settingsSlice.ts:153-231` | `normalizeConfig` / `normalizeProviderModel` 丢失了 Rust `Config` / `ProviderModelEntry` 中已有的字段（`api_mode`、`prompt_cache_ttl`、`reflector_enabled`、`btw_model`、`learn_model`、`coordinator_model`、`max_run_tokens`）。 | 从设置页保存一次配置，可能把 `config.toml` 里手动配好的高级字段静默抹掉。 |
| 4 | `app/src-tauri/src/lib.rs:1550-1575` | `save_config` 每次调用都无条件重建并重连所有 MCP Server，即便 `config.mcp` 根本没变。 | 在 Chat 切模型或改 Thinking Level 时会触发全量 MCP 重连，造成明显卡顿甚至打断工具连接。 |
| 5 | `app/src/components/chat/ModelSelector.tsx:108-214` | Chat 输入栏没有可见的 Thinking Level 控件；仅有的 effort 选项藏在下拉列表的 **hover 飞出子菜单**里（120ms 延迟触发），且：1) 未命中前端硬编码表的模型（如 `nemotron-3.5-lightning-30b-a3b`）直接无正确档位或显示"无可调节选项"；2) `effort_levels` 里没有 `Off`，关闭 Thinking 开关时又**不清空 `reasoning_effort`**，导致底层 `if thinking_enabled \|\| reasoning_effort.is_some()` 仍然发送旧 effort！ | 用户在 Chat 界面看不见、改不了、关不掉思考等级。 |
| 6 | `core/src/client/providers.rs:859-994` | `build_anthropic_messages_body` 完全没有接收 `reasoning_effort`，把 `budget_tokens` 硬编码为 `10_000`。 | Anthropic 直连模型即使选了 Low / High / Max，实际发出的 thinking budget 完全不变。 |
| 7 | `core/src/config.rs:20-28` | `ApiMode::infer` 在判断 OpenRouter 等聚合网关前先判断 `model.contains("claude")`，导致在 OpenRouter 上调用 `anthropic/claude-*`（未显式设 `api_mode` 时）会被误判为 `AnthropicMessages` 而走错端点与鉴权头。 | 通过 OpenRouter 抓取并添加 Claude 模型会直接 404/401。 |

另外，能力表同时维护在 `core/src/model_capabilities.rs` 与 `app/src/utils/modelCapabilities.ts` 两份手工代码中，极易漂移且无法覆盖新发布模型。

---

## 3. 核心架构设计

### 3.1 内置知名 Provider 目录（Single Source of Truth：`core/src/provider_catalog.rs`）

所有知名 Provider 预设统一定义在 Rust `core/src/provider_catalog.rs`，通过 Tauri 命令 `list_provider_presets` 下发给前端，消除前后端双份维护。

#### 内置 Provider 分组与元数据

| 分组 | ID | 名称 | 默认 Base URL（支持地区切换） | 认证 / 协议 | 模型发现方式 | 思考参数线缆风格 (`ThinkingWireStyle`) |
|------|----|------|-------------------------------|-------------|--------------|----------------------------------------|
| **国际官方** | `openai` | OpenAI | `https://api.openai.com/v1` | Bearer / Auto (`Responses` / `Chat`) | `GET /models` | `OpenAiResponses` / `StandardReasoningEffort` |
| | `anthropic` | Anthropic | `https://api.anthropic.com` | `x-api-key` / `AnthropicMessages` | `GET /v1/models` | `AnthropicThinkingBudget`（按档位映射 budget / effort） |
| | `gemini` | Google Gemini | `https://generativelanguage.googleapis.com/v1beta/openai` | Bearer / `ChatCompletions` | 原生 `GET /v1beta/models`（含 token 上限与 `thinking`） | `GeminiOpenAiCompat` (`reasoning_effort`: `none`/`low`/`medium`/`high`) |
| | `xai` | xAI (Grok) | `https://api.x.ai/v1` | Bearer / `ChatCompletions` | `GET /models` | `StandardReasoningEffort` |
| **聚合与推理平台** | `openrouter` | OpenRouter | `https://openrouter.ai/api/v1` | Bearer / 强制 `ChatCompletions` | `GET /models`（完整返回 context / max_out / vision / reasoning！） | `OpenRouterReasoning` (`reasoning: { effort }` / `{ enabled: false }`) |
| | `nvidia` | NVIDIA NIM | `https://integrate.api.nvidia.com/v1` | Bearer / `ChatCompletions` | `GET /models` | `NvidiaChatTemplateKwargs` (`chat_template_kwargs`) |
| | `groq` | Groq | `https://api.groq.com/openai/v1` | Bearer / `ChatCompletions` | `GET /models` | `StandardReasoningEffort` |
| **国内主流云** | `deepseek` | DeepSeek | `https://api.deepseek.com/v1` | Bearer / `ChatCompletions` | `GET /models` | `DeepSeekThinking` (`thinking: { type: "enabled" \| "disabled" }`) |
| | `zhipu` | 智谱 GLM / Z.AI | CN: `https://open.bigmodel.cn/api/paas/v4`<br>Global: `https://api.z.ai/api/paas/v4` | Bearer / `ChatCompletions` | `GET /models` + 精选列表兜底 | `DeepSeekZhipuThinking` (`thinking: { type }`) |
| | `moonshot` | Moonshot / Kimi | CN: `https://api.moonshot.cn/v1`<br>Global: `https://api.moonshot.ai/v1` | Bearer / `ChatCompletions` | `GET /models` | `StandardReasoningEffort` |
| | `volcengine` | 火山方舟 Volcengine | `https://ark.cn-beijing.volces.com/api/v3` | Bearer / `ChatCompletions` | `GET /models` + 手动输入 `ep-...` | `VolcengineThinking` (`thinking: { type }` + `reasoning_effort`) |
| | `dashscope` | 阿里百炼 Qwen | CN: `https://dashscope.aliyuncs.com/compatible-mode/v1`<br>Intl: `https://dashscope-intl.aliyuncs.com/compatible-mode/v1` | Bearer / `ChatCompletions` | `GET /models` | `QwenEnableThinking` (`enable_thinking` + `thinking_budget`) |
| | `minimax` | MiniMax | Global: `https://api.minimax.io/v1`<br>CN: `https://api.minimaxi.com/v1` | Bearer / `ChatCompletions` | `GET /models` + 精选列表兜底 | `StandardReasoningEffort` |
| **本地推理** | `ollama` | Ollama (Local) | `http://localhost:11434/v1` | 免 Key（默认 `"ollama"`） | 原生 `GET /api/tags` + `POST /api/show`（精确读取 context / vision / thinking！） | `OllamaThinking` (`reasoning_effort` / `think`) |
| | `lmstudio` | LM Studio (Local) | `http://localhost:1234/v1` | 免 Key | 原生 `GET /api/v0/models` 回退 `/v1/models` | `StandardReasoningEffort` |
| **自定义** | `custom` | Custom Provider | 用户自定义 | 可选协议：`Auto` / `OpenAI Chat` / `OpenAI Responses` / `Anthropic Messages` | 尝试 `GET {base_url}/models`，失败允许手动添加 | 跟随协议 / 自动推断 |

> **兼容旧配置的关键机制**：`match_preset_for_provider(preset_id, base_url)` 优先按 `preset_id` 匹配，未填写时自动按 `base_url` 域名反推（例如用户现有的 `nividia` → `integrate.api.nvidia.com` 自动识别为 `nvidia`、`volceengine` / `volces` → `volcengine`），**无需修改或迁移原有 config.toml**。

---

### 3.2 三层混合模型发现与能力补全管线（`core/src/model_discovery.rs`）

现实中不同 Provider 的 `/models` 接口返回详细程度差异很大：
- **富信息接口**：OpenRouter、Google Gemini、Ollama `/api/show`、LM Studio、部分 vLLM/网关会直接返回 `context_length`、`max_output_tokens`、是否支持 `vision` / `thinking` / `reasoning`。
- **仅 ID 列表接口**：OpenAI、DeepSeek、NVIDIA NIM、Moonshot 等的 `/models` 接口能告诉你**当前 API Key 实际可用的最新模型 ID**，但往往**不返回**精确的 context 大小或支持的 effort 档位。

因此采用 **3 层优先级融合管线**（由 Rust 后端执行，完全离线兜底、不阻塞 UI）：

```
Layer 1: Provider 实时 API 返回字段（最高优先级，最准）
   ├─ OpenRouter: context_length, top_provider.max_completion_tokens,
   │              architecture.input_modalities, supported_parameters
   ├─ Gemini:     inputTokenLimit, outputTokenLimit, thinking
   ├─ Ollama:     /api/tags + /api/show (model_info.*.context_length, capabilities)
   ├─ Anthropic:  /v1/models (display_name, max_input_tokens, capabilities)
   └─ OpenAI-compat / vLLM: id + 机会性解析 context_length / context_window / max_model_len
        │ (缺省字段自动向下补齐)
        ▼
Layer 2: 公开模型规格目录本地缓存（~/.agverse/cache/model_catalog.json，24h TTL）
   ├─ 后台懒拉取并缓存公开规格表（如 models.dev/api.json + OpenRouter 公开 /api/v1/models）
   ├─ 短超时（4s）+ 失败静默降级，确保国内/离线环境零卡顿
   └─ 按标准化 model_id（同时兼容 `org/name` 与裸 `name`）精准补全：
      context_tokens / max_output_tokens / supports_thinking / effort_levels / supports_images
        │ (仍未命中时向下补齐)
        ▼
Layer 3: 内置 Rust 注册表（core/src/model_capabilities.rs）
   ├─ 零网络、毫秒级兜底，覆盖主流家族 exact + family 规则（补全 nemotron-3.5 等新模型）
   └─ 作为全应用唯一权威兜底源（前端不再重复维护过期的 modelCapabilities.ts 副本）
```

#### 智能过滤与排序
拉取 `/models` 后（例如 OpenAI / NVIDIA / OpenRouter 常返回几十上百个模型）：
- 自动将非对话模型（`embed`、`rerank`、`whisper`、`tts`、`dall-e`、`moderation`、`reward`、`guard`、`audio`）归类到可折叠的「其他模型」，默认只高亮展示 **Chat / Coding 模型**。
- 优先置顶 **已添加的模型** 与 **该 Provider 的推荐模型**，支持实时关键词搜索、按标签筛选（`全部` / `支持思考` / `支持视觉` / `已启用`）。

---

### 3.3 配置 Schema 扩展（100% 向后兼容 `config.toml`）

所有新增字段均带 `#[serde(default, skip_serializing_if = "Option::is_none")]`，老文件无需任何迁移，旧字段原封不动：

```rust
// core/src/config.rs

pub struct ProviderConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    // ── 新增可选字段（旧配置缺省为 None，完全兼容）──
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,        // e.g. "openai", "anthropic", "nvidia", "custom"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_mode: Option<ApiMode>,        // Provider 级默认协议，可被单个模型覆盖
    // ... 原有字段不变 (max_context_tokens 默认改为 128_000 而非前端硬编码 32768)
}

pub struct ProviderModelEntry {
    pub model_id: String,
    pub max_context_tokens: Option<usize>,
    pub max_tokens: Option<u32>,
    pub reasoning_effort: Option<String>, // 当前用户选择的思考档位: None | "low" | "medium" | "high" | "xhigh" | "max"
    pub thinking_enabled: bool,           // 当前用户是否开启思考
    pub supports_images: Option<bool>,
    pub api_mode: Option<ApiMode>,
    pub prompt_cache_ttl: Option<String>,
    // ── 新增可选能力快照字段（拉取模型时自动填入，避免前端猜测）──
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,  // 模型能力：是否支持思考（区分于 thinking_enabled 开关）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_levels: Option<Vec<String>>, // 模型支持的有效档位，如 ["low","medium","high","max"]
}
```

同时修复 `settingsSlice.ts`：
- 保留后端全部透传字段（用 `...raw` 保留未知/高级字段，不再白名单丢弃 `api_mode`、`prompt_cache_ttl`、`reflector_enabled`、`btw_model`、`learn_model`、`coordinator_model`、`max_run_tokens`）。
- 新增专用轻量 Tauri 命令 `patch_model_settings(model_key, patch)`，只更新指定模型参数、写盘并热更新 `Brain` —— **完全绕过 MCP 重连**，确保 Chat 里切换 Thinking Level 毫秒级生效；同时在 `save_config` 中仅当 `config.mcp != prev_mcp` 时才重连 MCP。

---

### 3.4 UI / UX 设计方案

#### A. `Settings > Provider` 界面改造

保留现有清晰的双栏 Studio 视觉语言，做「低摩擦快速接入 + 保留全部已有配置」升级：

```
┌──────────────────────────┬────────────────────────────────────────────────────────┐
│ Providers          [+Add]│  [NI] nvidia  [Default]       [↻ 同步模型] [测试] [Edit] │
│ [🔍 Filter providers...] │  integrate.api.nvidia.com · API key configured         │
│                          ├────────────────────────────────────────────────────────┤
│ CONFIGURED (9)           │  ▸ Connection & credentials   integrate.api.nvidia.com │
│  [VO] volceengine      5 │                                                        │
│  [OR] openrouter       3 │  MODELS (6)                         [+ 同步/选择模型]   │
│  [OL] ollama           1 │  ┌───────────────────────────────────────────────────┐ │
│  [DE] deepseek         2 │  │ glm-5.2              1M ctx · 128k out [✎] [★默认]│ │
│  [NI] nividia ★        6 │  │ z-ai/glm-5.2         Thinking · low/med/high/max  │ │
│  ...                     │  ├───────────────────────────────────────────────────┤ │
│                          │  │ nemotron-3.5-light…  1M ctx · 64k out  [✎] [★默认]│ │
│ ──────────────────────── │  │ nvidia/nemotron-3.5… Thinking · Off               │ │
│ ADD POPULAR              │  └───────────────────────────────────────────────────┘ │
│  + OpenAI                │                                                        │
│  + Anthropic             │  （点击"同步模型"后在右侧展开模型勾选面板：               │
│  + Google Gemini         │    🔍 搜索 | [全部] [仅思考] [仅视觉] | 勾选即添加，      │
│  + Moonshot / Kimi       │    自动带入 ctx / max_out / thinking / vision 标签）     │
│  + Qwen (DashScope)      │                                                        │
│  + xAI / MiniMax / ...   │                                                        │
│  + Custom Provider...    │                                                        │
└──────────────────────────┴────────────────────────────────────────────────────────┘
```

**用户操作流程（以接入 Anthropic / OpenAI / OpenRouter 为例）**：
1. 在左侧 `ADD POPULAR` 或点 `+ Add` 选择 **Anthropic**（或 **OpenAI** / **Gemini** / **DeepSeek** / **Moonshot** 等）。
2. 右侧弹出极简 **Quick Connect 视图**：
   - **唯一必填项**：`API Key`（支持粘贴明文或 `${ANTHROPIC_API_KEY}`，附直达官方 Key 页面小链接；如果是 Ollama/LM Studio 则免填 Key）。
   - 若该 Provider 有多区域（如智谱 CN/Global、Kimi CN/Global、阿里百炼 CN/Intl），提供一键分段切换，自动更新 Base URL。
   - `Base URL` / `Provider Key` / `API 协议` 折叠在 `▸ 高级设置` 里，95% 用户无需展开。
3. 点击 **「连接并拉取模型」**：
   - 实时校验连通性并拉取该 Key 的可用模型列表 + 三层补全规格（Context、Max Output、Thinking 档位、Vision）。
   - 直接列出推荐模型（默认勾选 2–4 个主力模型），用户可自由搜索勾选/取消，也可点击 **「手动输入模型 ID」** 补充未列出的私有端点。
   - 点 **「完成添加」** → 自动保存并可设为默认模型。
4. 底部始终提供 **「Custom Provider（自定义 OpenAI / Anthropic 兼容接口）」** 入口，满足自建 vLLM / One-API / New-API / 企业网关需求（并且同样支持点「尝试拉取模型」按钮）。
5. **已有配置零改动**：旧的 9 个 Provider 全部保留在 `CONFIGURED` 区域；点进任意旧 Provider（如 `nividia`），点右上角 **「同步模型」** 即可在线抓取新模型或一键补全已有模型的缺失规格（不会覆盖用户手工改过的值）。

---

#### B. Chat 输入栏：一等公民 Thinking Level 切换器

对比当前截图（只有 `Build v` 和 `model v`），改造后的 Chat 输入栏布局：

```
┌─────────────────────────────────────────────────────────────────────────┐
│ Ask the agent...  Type @ for files, / for commands                      │
│                                                                         │
│ [🔧 Build ▾]  [nemotron-3.5-lightning-30b-a3b ▾]  [🧠 High ▾]  [+] [⚡]  ◯  ➤ │
└─────────────────────────────────────────────────────────────────────────┘
```

**Thinking Level 选择器 (`ThinkingLevelSelector.tsx`) 交互细节**：

1. **可见性规则（核心原则：绝不把用户锁死在"改不了"）**：
   - **支持思考的模型**（来自 API 发现 / 规格目录 / 注册表，或用户在设置中配置过 `thinking_enabled` / `effort_levels`）：始终在模型名右侧显示 `[🧠 <当前档位> ▾]`，如 `Off`、`Low`、`Medium`、`High`、`XHigh`、`Max`（或二元开关型模型显示 `Off` / `On`）。
   - **未知 / 自定义模型**（目录未命中）：仍显示轻量级 `[🧠 Off ▾]`（淡色样式），展开后提供标准档位 `Off / Low / Medium / High / Max`，确保用户对任意私有部署或刚发布的新模型都能随时调节。
   - **明确不支持思考的纯非思考模型**（如 `gpt-4o-mini`、`deepseek-chat` 非思考版）：默认隐藏以保持输入栏清爽（若用户在 Provider 设置中手动勾选了 Thinking，则会立即显现）。
2. **下拉菜单内容**：
   - 顶部简洁说明当前模型的思考模式（如 `Thinking · 1M ctx`）。
   - 档位单选列表：
     - `Off`（关闭思考 — 明确同时设置 `thinking_enabled = false` 且 `reasoning_effort = null`）
     - 依据该模型的 `effort_levels` 动态呈现可用档位（例如 Claude 展示 `Low / Medium / High / X-High / Max`，OpenAI 展示 `Low / Medium / High / X-High`，Hunyuan Hy3 展示 `Low / High`，二元模型展示 `Off / On`）。
     - 若模型为强制思考型（如 `o1`、`deepseek-r1` 不支持真正关闭），标注 `Always on` 并只提供有效 effort 档位（或无档位时只读提示）。
3. **生效时机与作用域**：
   - 点击档位后立即乐观更新 UI，调用轻量 Tauri 命令 `patch_model_settings` 持久化到该模型配置并同步 `Brain` 运行态（**不触发 MCP 重连**），**下一轮对话 / 下一次发送立即生效**。
   - 切换回其他模型时，每个模型记住自己上次使用的 Thinking Level，互不干扰。
4. **`ModelSelector` 下拉列表同步优化**：
   - 每个模型条目仍显示清晰标签（如 `1M`、`High`、`Vision`），去掉脆弱的「纯 hover 延迟飞出子菜单」作为唯一入口；将「上下文窗口预设（如 128K / 256K / 1M）」保留为点击展开/齿轮二级项或移入右侧上下文用量弹窗（`ContextUsagePopover`）中快速调整，交互更稳定且支持键盘操作。

---

### 3.5 各 Provider Thinking Level 线缆层精准映射（`core/src/client/`）

确保用户在 Chat 里切换的每一个档位都能**真实、安全地传给不同厂商 API，而不报 HTTP 400**：

| Provider / 协议 | `Off` | `On`（无分级） | `Low / Medium / High / XHigh / Max` |
|-----------------|-------|---------------|--------------------------------------|
| **OpenAI Responses** (`o1`/`o3`/`o4`/`gpt-5`) | 不传 `reasoning`（可关闭模型传 `effort: "none"`） | `reasoning: { summary: "auto" }` | `reasoning: { effort: clamp(low..xhigh), summary: "auto" }` |
| **Anthropic Messages** (直连 Claude) | 不传 `thinking`（恢复 `temperature`） | `thinking: { type: "enabled", budget_tokens: 10240 }` | 按档位映射 `budget_tokens`：`low=4096`, `medium=10240`, `high=24576`, `xhigh=32768`, `max=48000`（自动确保 `max_tokens > budget_tokens + 2048`） |
| **OpenRouter** (`openrouter.ai`) | `reasoning: { enabled: false }`（仅对思考模型） | `reasoning: { enabled: true }` | `reasoning: { effort: level }`（OpenRouter 原生统一翻译给下游厂商）；并修复 `ApiMode::infer` 不把 `anthropic/claude-*` 误判为 `AnthropicMessages` |
| **NVIDIA NIM** (`nvidia.com`) | 对已知可关思考模型传 `chat_template_kwargs: { thinking: false }`，其余省略 | `chat_template_kwargs: { thinking: true }` | `chat_template_kwargs: { thinking: true, reasoning_effort: level }` |
| **DeepSeek / 智谱 GLM / 火山方舟** | `thinking: { type: "disabled" }`（仅支持显式关闭的模型） | `thinking: { type: "enabled" }` | `thinking: { type: "enabled" }` +（火山/智谱等支持时附带 `reasoning_effort`） |
| **阿里百炼 Qwen** (`dashscope`) | `enable_thinking: false` | `enable_thinking: true` | `enable_thinking: true` + `thinking_budget` 映射 |
| **Gemini OpenAI-compat** | `reasoning_effort: "none"`（支持关闭的 Flash 等）或省略 | `reasoning_effort: "medium"` | `reasoning_effort: clamp(low..high)` |
| **Ollama / LM Studio** | 省略 / `reasoning_effort: "none"` | `reasoning_effort: "medium"` | `reasoning_effort: level` |

---

## 4. 分阶段实施路线

### Phase 1 — 后端基础设施与现有 Bug 修复（Rust `core` + `src-tauri`）
1. 新增 `core/src/provider_catalog.rs`：内置 15 个知名 Provider 预设 + `Custom`，以及按 `preset_id` / `base_url` 自动识别逻辑。
2. 新增 `core/src/model_discovery.rs`：实现多协议模型抓取（OpenRouter / Gemini / Anthropic / Ollama / LM Studio / OpenAI-compat）+ 三层能力融合（Provider API → `~/.agverse/cache/model_catalog.json` → `model_capabilities.rs`）+ 连通性测试 `test_provider_connection`。
3. 扩展 `core/src/config.rs`（向后兼容可选字段）并修复 `ApiMode::infer`（OpenRouter 等聚合网关不再误判 Claude）。
4. 升级 `core/src/client/`：统一 `ThinkingWireStyle` 映射，补齐 Anthropic `reasoning_effort → budget_tokens`、OpenRouter `reasoning` 对象、`Off` 彻底关闭逻辑，并补充全量单元测试。
5. 扩展 `app/src-tauri/src/lib.rs`：
   - 暴露 `list_provider_presets`、`discover_provider_models`、`test_provider_connection`、`resolve_model_capabilities`、`patch_model_settings`。
   - 修复 `save_config`：仅当 `config.mcp` 发生变化时才重连 MCP。

### Phase 2 — Chat 界面 Thinking Level 选择器
1. 新增 `app/src/components/chat/ThinkingLevelSelector.tsx`，集成至 `ChatInput.tsx`（紧邻 `ModelSelector`）。
2. 修复 `settingsSlice.ts` 字段透传，接入 `patch_model_settings` 实现无卡顿即时切换与持久化。
3. 优化 `ModelSelector.tsx`（消费后端统一能力信息，修复 Off 状态不同步，简化交互）并补充中英文 i18n 文案。

### Phase 3 — `Settings > Provider` 全面重构
1. 左侧栏拆分为 `Configured`（原样保留所有已有 Provider）+ `Popular Providers` 快捷入口 + `Custom Provider`。
2. 右侧新增 **Quick Connect 向导**（选已知 Provider → 仅填 API Key → 一键拉取并勾选模型）与 **Sync Models 模型同步勾选面板**（搜索、按 Thinking/Vision 筛选、自动填入 Context/Output/Effort/Vision、支持单模型行内编辑与手动补录）。
3. 修复 `Set default` 持久化与运行态切换、修复新建 Provider `32768` 默认上下文 Bug。
4. 端到端测试（Rust `cargo test` + 前端 Vitest / TypeScript 类型检查）。

---

## 5. 待确认的 3 个关键设计点

在开始写代码前，希望确认以下几个细节偏好：

1. **模型规格外部目录源**：对于 `/models` 只返回模型 ID 的厂商（如 OpenAI、NVIDIA NIM、DeepSeek），是否同意采用 **「优先读 Provider API 返回字段 → 其次查本地缓存的公开规格表（如 `models.dev` / OpenRouter 公开目录，24h 缓存，离线自动降级）→ 最后兜底内置 Rust 表」**？还是希望**完全纯离线**（仅 Provider API + 内置表）？
2. **Chat 界面 Thinking Level 的作用域**：在 Chat 里修改思考等级时，你更倾向于：
   - **A（推荐）**：按模型记住并持久化到 `config.toml`（每个模型记住自己上次选的档位，和 Settings 保持完全同步，下次打开还在）；
   - **B**：仅当前会话临时覆盖，不修改 `config.toml` 里的模型默认设置。
3. **内置 Provider 清单**：上述 15 个内置 Provider（OpenAI、Anthropic、Google Gemini、OpenRouter、DeepSeek、NVIDIA NIM、智谱 GLM、Moonshot/Kimi、火山方舟、阿里百炼 Qwen、MiniMax、xAI、Groq、Ollama、LM Studio + Custom）是否覆盖了你的常用平台？有没有额外希望内置的（例如 SiliconFlow 硅基流动、TokenHub / 腾讯混元、Azure OpenAI、AWS Bedrock 等）？
