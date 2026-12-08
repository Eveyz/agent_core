# Workflow UI & Execution 全面审视与 Google ADK 风格重构方案

**Date:** 2026-12-08  
**Author:** AI Architecture & Product Review  
**Status:** Proposal (Pending User Confirmation)  

---

## 1. 一句话结论

当前 Workflow 功能之所以体验非常糟糕，**不是因为少了几个按钮或样式不好看，而是经历了半途切换架构后形成的“三层断裂”**：

1. **产品与数据模型双轨分裂**：老的 Canvas DAG (`workflows` 表) 与后来引入的 Durable Runtime Library (`workflow_authoring_*` 表) 硬拼在同一个侧边栏里，互相不能编辑、发布必生重复副本、且前端没有任何删除入口。
2. **UI 配置与后端执行严重脱节**：画布右侧面板 90% 的配置项（`input_template`、`model_override`、`max_iterations_override`、`output_constraint`/`response_schema`、`router`、边 `data_mapping`）在编译器 `LegacyWorkflowCompiler` 中**完全未被读取**；打开已保存工作流还会因未拉取节点详情而**清空画布**；`HumanApproval` 无前端信号通道必然永久卡死；所有默认 Agent 共享一把全局排他锁导致**伪并行**。
3. **交互范式偏离 Google ADK 初心**：原本希望模仿 Google ADK Visual Agent Builder 实现“拖拽快捷搭建 Agent Workflow”，现在既保留了 n8n/Dify 式的底层胶水节点（`Input`/`Transform`/`Output`/边字段映射）又没把它们做通，同时缺失 ADK 最核心的**组合编排原语（Sequential / Parallel / Loop / Router）**、**Inline Agent 快捷创建**、**共享 State (`output_key`)** 与**内嵌试运行沙盒（Live Test Chat + 实时流式 Trace）**。

---

## 2. 代码级问题清单（已逐文件核实）

### 2.1 致命 Bug 与数据/执行断层（P0）

| # | 严重度 | 问题描述 | 代码位置 |
|---|--------|----------|----------|
| 1 | **致命 / 数据丢失** | **切换已保存的 Canvas Workflow 会显示空画布并可能清空原数据**：`list_workflows` 故意返回空的 `nodes: [], edges: []`，但点击侧边栏项时 `selectWorkflow(wf)` 直接 `dispatch(setActiveWorkflow(wf))`，根本没有调用已写好的 `getWorkflow(wf.id)`。一旦触发保存或输入框失焦，数据库原有节点与边会被空数组覆盖。 | `core/src/workflow/definition.rs:310-335`<br>`app/src/components/workflow/WorkflowEditor.tsx:271-274`<br>`app/src/features/workflow/workflowSlice.ts:28-31` |
| 2 | **致命 / 垃圾堆积** | **每次 Publish 都克隆出一个同名新 Workflow，且 UI 无删除按钮**：`publish_legacy_workflow_for_chat` 用 `legacy.updated_at` 拼 `request_id`，而 `publish_imported_program` 每次无条件 `Uuid::new_v4()` 创建新 `workflow_id`（并且写进 `steps: []` 空草稿，导致 `Continue in chat` 编辑时无步骤）。后端已有 `delete_workflow` 和 `delete_workflow_library_entry`，但前端完全未接入。这就是界面里出现 9 个 `"My Workflow"` / `"New Workflow"` 的直接原因。 | `app/src-tauri/src/lib.rs:2919-2970,3097`<br>`core/src/workflow/runtime/authoring.rs:1380-1394`<br>`app/src/components/workflow/WorkflowSidebar.tsx` |
| 3 | **致命 / 配置全失效** | **UI 节点和边配置 90% 是假配置**：<br>• UI 写入 `config.input_template`，但编译器读 `config.instruction`，找不到就拿 `node.label`（如 `"Writer"`）直接当任务指令发给 Agent；<br>• `model_override`、`max_iterations_override`、`output_constraint`、`response_schema`（带伪造提示文案）全部被编译器忽略；<br>• `EdgeConfigPanel` 配置的 `label` 和 `data_mapping` 全部被忽略，所有入边硬编码为 `upstream` / `upstream_0`；<br>• `RouterEditor` 写入的 `config.router` 在整个 `runtime/` 引擎里零引用（`core/src/workflow/context.rs` 已成死代码）。 | `app/src/components/workflow/NodePropertiesPanel.tsx:84-175`<br>`app/src/components/workflow/EdgeConfigPanel.tsx`<br>`core/src/workflow/runtime/legacy.rs:38-169` |
| 4 | **致命 / 交互卡死** | **点击任意节点弹出全屏遮罩把属性栏盖死**：`handleNodeClick` 同时设置了 `selectedNodeId` 和 `inspectedNodeId`，导致 `NodeInspectorDrawer` 以 `position: absolute; inset: 0; z-index: 100` 全屏遮罩盖住整个编辑器与右侧 `NodePropertiesPanel`。用户每次点节点想改配置，都必须先关掉一个写着 `"Waiting for execution data..."` 的大抽屉。 | `app/src/components/workflow/WorkflowEditor.tsx:315-319,408-441`<br>`app/src/components/workflow/NodeInspectorDrawer.css:1-8` |
| 5 | **严重 / 执行失效** | **运行输入写死 + 工作目录永远为空**：点 `Run Workflow` 传的是硬编码 `{ task: "Run workflow" }` 且不传 `sessionId`；后端 `run_workflow` 生成随机 UUID 去 `session_manager.resume` 查不到，导致 `workspace = ""`，Agent 根本不在当前项目目录中运行；`permission_ceiling` 与 `project_id` 也未注入 `RunScope`。 | `app/src/components/workflow/WorkflowEditor.tsx:252`<br>`app/src-tauri/src/lib.rs:3133-3164` |
| 6 | **严重 / 永久死锁** | **`HumanApproval` 节点必然永久卡死**：编译为 `NodeKind::WaitSignal { name: "approval:{id}" }`，但 `app/src-tauri/src/lib.rs` 未暴露 `Signal` / `Pause` / `Resume` 命令，前端也无任何审批 UI。 | `core/src/workflow/runtime/legacy.rs:102-109`<br>`app/src-tauri/src/lib.rs:3171-3204` |
| 7 | **严重 / 静默失败** | **工具审批自动拒绝 + 失败误判成功**：`CustomAgentActivityAdapter` 写死 `ApprovalResolver::auto_deny()`，默认权限下需要确认的工具被静默拒绝；即使 `CustomAgentRunner` 返回 `result.success == false`，adapter 仍返回 `ActivityOutcome::Completed`，节点仍标绿。 | `core/src/workflow/runtime/custom_agent.rs:96,112-129` |
| 8 | **严重 / 假并行** | **默认 Agent 并行分支被全局锁强制串行**：默认 `tools: []`（继承全部工具）的 Agent 会被 `classify_agent_effect` 判为 `WorkspaceWrite`，从而附加全局同名排他锁 `ResourceClaim { resource: "workspace", exclusive: true }`。画布并行分支全部串行，且跨项目互相阻塞。 | `core/src/workflow/runtime/legacy.rs:133-140,214-240`<br>`core/src/workflow/runtime/authoring.rs:1709-1716`<br>`core/src/workflow/runtime/engine.rs:326-347` |
| 9 | **严重 / 能力缺失** | **无条件分支、无循环、无 Transform**：<br>• `NodeKind::Choice` 不做路由，只调 `apply_transform`（且它试图删 `"value"` 键但上游键叫 `"upstream"`），下游所有节点仍全量执行；<br>• `ForEach` 直接报 `not enabled in V1`；<br>• `reducer::validate_spec` 禁止有环，引擎没有任何 `Loop` 原语。 | `core/src/workflow/runtime/engine.rs:548-584,927-940`<br>`core/src/workflow/runtime/reducer.rs:79-81,237-258` |
| 10 | **严重 / 黑盒执行** | **零实时流式日志 + 200ms 全量轮询抹掉指标**：`custom_agent.rs:98` 传 `event_tx: None` 导致无任何流式事件；前端 `runWorkflow` 每 200ms 轮询 `observe_workflow_run(afterSequence: null)` 全量重拉，且 `workflowRunObserved` 每次覆盖 `activeNodeResults`，清掉 `live_logs` 并硬编码 `token_input/output/cost/latency = 0`。 | `core/src/workflow/runtime/custom_agent.rs:98`<br>`app/src/features/workflow/workflowSlice.ts:92-113,321-344` |

### 2.2 突出的 UI / UX 问题

1. **窄侧边栏职责混杂**：240px 栏同时塞入 Scope Filter + `PUBLISHED` + `DRAFTS` + `CANVAS WORKFLOWS` + `BASIC NODES` + `MY AGENTS`。未选中任何 workflow 时，节点拖拽面板和顶部一排灰色禁用按钮仍占满界面。
2. **双视图割裂**：Library 里的 workflow 点开是不可编辑的只读详情页 (`RuntimeWorkflowDetail.tsx`)，且点 `Run` 传 `input: {}` 后只显示一行 `"Run started: <uuid>"`，看不到节点进度和结果；Canvas 里的 workflow 又和 Library 脱节。
3. **节点信息严重截断**：`nodes.css:67` 把 `.node-name` 限制为 `max-width: 80px`（仅够 4~6 个字符），节点上看不出模型、工具、提示词摘要或输出变量名；`Input`/`Transform`/`Approval`/`Output` 四个基础节点在属性栏里连配置表单都没有。
4. **反人类的变量引用**：新节点 ID 为 `agent-1796725508551`，属性栏却提示手写 `{node_id.output}`，没有可读 key，也没有变量联想或点击插入。
5. **幽灵 Dirty 状态**：ReactFlow 挂载触发 `dimensions` / `select` 事件走 `handleNodesChange` → `setNodes`，导致只打开或点选节点就亮起 `● Unsaved Changes`。

---

## 3. 回归初心：Google ADK Visual Agent Builder 的核心设计哲学

Google ADK（Agent Development Kit）Visual Agent Builder 之所以能让开发者在几分钟内搭出可用的 Multi-Agent Workflow，核心在于 **4 个与 n8n/Dify 截然不同的设计选择**：

| 维度 | 当前实现（残缺的 n8n 仿制品） | Google ADK Visual Builder 范式 | 我们重构后的目标 |
|------|-------------------------------|-------------------------------|------------------|
| **基本积木** | `Input` / `Transform` / `Output` 胶水节点 + 只能引用外部已建 Agent | **Agent-First 组合原语**：`LLM Agent`（可内联直接写）+ `Sequential` / `Parallel` / `Loop` 编排原语 + `Router` / `Approval` | 保留极简清晰的 6 种核心积木：`LLM Agent`、`Sequential`、`Parallel`、`Loop`、`Router`、`Approval`（输入/输出成为 Workflow 自身契约，不再强制拖 `Input`/`Output` 胶水节点） |
| **数据传递** | 手动配每条边的 `data_mapping` 或手打 `{agent-1796725508551.output}` | **共享 Session State + `output_key`**：每个 Agent 声明 `output_key`（如 `research_notes`），下游指令里直接写 `{{research_notes}}` | 为每个节点提供可读 `key` / `output_key` + 共享 `state` 黑板 + Prompt 编辑器内置 `{{变量}}` 芯片选择器 |
| **画布操作** | 纯手动从窄边栏拖拽 + 手动连线 + 手动摆位置 | **层次化结构画布 + `+` 号快插 + 自动排版** | 支持拖拽 **且** 在节点/容器上直接点 `+` 插入下一步/并行分支，一键 Auto-Layout，双栏/三栏清晰布局 |
| **调试与运行** | 点 Run 发送死字符串 `{ task: "Run workflow" }`，等几十秒黑盒结束 | **内嵌 Live Test Sandbox（右侧试运行聊天/输入面板 + 实时事件流 + State 检查器）** | 右侧直接输入真实任务试跑，画布节点实时高亮 + 流式展示思考/工具调用/状态变化 + 原位人工审批卡片 |
| **AI 辅助** | `/workflow` 在聊天 Tab 里单独生成，与画布割裂成两套界面 | **内嵌 AI Assistant**：一句话生成/修改当前画布，与手动拖拽无缝双向同步 | 将现有 `workflow_authoring_tool` 接入 Workflow Studio，一句话出图，拖拽微调，双向同步 |

---

## 4. 全面重构设计方案

### 4.1 统一数据模型与生命周期（消灭双轨分裂）

**核心原则：全系统只有一套 Workflow 实体（Single Source of Truth）。**

1. **统一定义结构 `WorkflowGraphSpec`（取代旧 `WorkflowDef` 与受限 `WorkflowDraftSpec` 的割裂）**：
   - **唯一稳定 ID**：每个 workflow 拥有唯一的 `workflow_id`，彻底废弃 `workflows`/`workflow_nodes`/`workflow_edges` 旧表（启动时自动把旧表数据迁移到统一存储，迁移幂等不丢数据）。
   - **单一列表、状态徽章化**：一个 workflow 在侧边栏只出现一次，附带徽章：
     - 生命周期：`Draft` / `Published r2` / `Draft (unpublished changes)`
     - 作用域：`Project` / `Personal`
     - 元信息：节点数、更新时间、右键/悬停菜单（**重命名 / 复制 / 删除**）
   - **正确的发布语义**：`Publish` 永远在**当前 `workflow_id`** 上创建新 `revision (r1, r2, ...)`，同时更新 `.agverse/workflows/<slug>/`（若为 Project 作用域），**绝不新建重复 workflow**！发布后 `@workflow:<name>` 立即可在 Chat 中调用，且同一个 workflow 仍可随时在画布中继续编辑并发布下一版。
   - **结构与视图分离但同源**：
     - 语义层（可编译、可版本控制、可由 AI 读写）：`nodes`（带可读 `key`、类型、配置、子节点/边）+ `edges`（依赖/分支条件）+ `input_schema` + `policy`（`trust_mode` / `max_concurrency` / `on_failure`）。
     - 视图层（可选）：`ui_layout`（节点坐标/折叠态）；若由 AI 生成且无坐标，前端自动用层次化布局算法（Dagre / 分层树排布）算好位置。

### 4.2 ADK 风格执行引擎重构（基于现有 `DurableWorkflowRuntime` 演进）

复用 `core/src/workflow/runtime/` 中已经非常扎实的事件溯源、SQLite 持久化与崩溃恢复内核，重点改造以下 **6 个核心模块**：

#### (1) 升级 `NodeKind` 与一等编排原语
- **`Agent`（支持 Saved Agent 引用 + Inline Agent 蓝图）**：
  - 真正读取并执行：`instruction`（支持安全模板插值 `{{input}}` / `{{input.field}}` / `{{state.<key>}}` / `{{nodes.<key>.output}}`）、`output_key`（自动写入共享运行态 State）、`model_override`、`max_iterations_override`、`tools` / `skills` 覆盖、`output_schema`（JSON Schema 约束 + 解析校验 + 失败自动修复重试 1 次）。
  - **不再硬依赖先去 Agents 页面建 Agent**：画布拖出 `LLM Agent` 即可直接编辑角色指令并运行，也可一键关联已有 `AgentDef` 或“保存为我的 Agent”。
- **`Parallel`（并发扇出 + 汇聚）**：
  - 修复假并发：移除对默认工具 Agent 一刀切的全局 `"workspace"` 排他锁。改为：
    - 资源锁键包含真实 workspace 路径（如 `workspace:<canonical_path>`），避免跨项目阻塞；
    - 仅当节点显式开启 `exclusive_workspace: true` 或策略要求串行写盘时才抢占排他锁；默认只读/研究/API/分析 Agent 真正全速并发！
- **`Loop`（ADK `LoopAgent` 迭代优化原语）**：
  - 引擎新增结构化 `NodeKind::Loop { body: WorkflowSpec, max_iterations: u32, exit_condition: Option<ConditionExpr>, allow_exit_tool: bool }`。
  - 在循环子图运行时，自动向子 Agent 注入内置轻量工具 `exit_loop(reason, final_output)`（与 Google ADK 一致），并记录每轮迭代事件（`LoopIterationStarted` / `LoopIterationCompleted`）。
  - 外层 DAG 仍保持严格无环和事件溯源可回放，同时完美支持 **Research → Evaluate → Refine**、**Code → Test → Fix** 等最核心的 Agent 闭环！
- **`Router`（真正生效的条件/意图分支）**：
  - 升级 `NodeKind::Choice` / `Router` 支持两种模式：
    1. **规则路由**：基于共享 State / 上游输出字段的比较表达式（`==`, `!=`, `>`, `<`, `contains`, `regex`, `json_pointer`）。
    2. **LLM 路由**（轻量分类调用）：根据自然语言描述把输入分流到不同下游分支。
  - 引擎新增 `NodeSkipped` 事件：未命中分支的可达独占下游自动标记为 `NodeStatus::Skipped`；汇聚节点（Join）在所有前置节点均为 `Succeeded` 或 `Skipped`（且至少有一条活跃路径）时正常触发，彻底杜绝汇聚死锁。
- **`Approval`（真正可用的 HITL 人工确认）**：
  - 节点支持配置审批标题、说明模板（可展示上游产物摘要）及动作（`Approve` / `Reject` / `Approve with Feedback`）。
  - 暴露 Tauri 命令：`send_workflow_signal(run_id, signal_name, payload)`、`pause_workflow_run(run_id)`、`resume_workflow_run(run_id)`。
  - 审批结果写入该节点 output 与共享 State，下游可读取人工反馈（甚至配合 `Router` 或 `Loop` 在 Reject 时打回重做！）。

#### (2) 共享 Session State（黑板模型）
- 在 `RunSnapshot` 中增加 `state: Map<String, Value>`：
  - Run 启动时将用户输入写入 `input`（及扁平化入参字段）。
  - 任何节点声明了 `output_key`（例如 `market_report`），完成后由 reducer 自动写入 `snapshot.state["market_report"]`（存入 `NodeCompleted` 事件，完全可重放）。
  - 彻底替代晦涩的 `upstream_0` / 边 `data_mapping`。

#### (3) 修复运行时上下文、权限与失败判定
- `run_workflow` 必须接收并传递真实的 `project_id`、`workspace`（当前活跃项目路径，支持用户在运行面板覆写）、`session_id` 和 `permission_ceiling`。
- `CustomAgentActivityAdapter`：
  - 当 `result.success == false` 时，返回 `ActivityOutcome::Failed { error: ..., retryable: false }`，禁止假绿。
  - 记录真实可观测指标：`token_input`、`token_output`、`latency_ms`、`iterations_used`、`model_used`（扩展 `CustomAgentRunResult` 透出 token 统计并写入 `NodeCompleted` 事件）。
  - 权限与审批策略可配置：支持 `TrustMode`（`Inherit` / `Readonly` / `AutoApproveWorkspace`），并且在桌面端交互试跑（Test Run）时，允许通过事件将工具审批请求透传给 Workflow 运行面板让用户点击批准，而不是一律 `auto_deny()`。

#### (4) 事件推送取代 200ms 轮询（实时流式可观测）
- 在 `CustomAgentActivityAdapter` 中桥接 `event_tx`，将单个 Agent 节点内的 `Thinking`、`ToolCall`、`ToolResult`、`TextDelta` 附带 `(run_id, node_key, attempt)` 通过 Tauri Event `workflow-stream-event` 推送到前端。
- `DurableWorkflowRuntime` 在 `append_events` 时同步发布 `workflow-state-event`（携带增量 `WorkflowEvent` 和最新节点状态）。
- 前端彻底移除 `while (true)` + `setTimeout(200)` 轮询，改用类 `useAgentEventListener.ts` 的单监听器 + `requestAnimationFrame` 批量合帧更新 Redux，流式日志和节点指标实时丝滑刷新且不覆盖历史。

---

### 4.3 UI / UX 重构设计（Google ADK Visual Builder 体验）

#### (1) 清晰的界面空间布局（彻底解决拥挤与遮罩打架）
1. **未打开工作流时 → Workflow Hub（工作流首页）**：
   - 顶部简洁搜索 + Scope 过滤（All / Project / Personal）+ `+ New Workflow` 主按钮。
   - **Quick-Start Templates（ADK 经典模板）**：
     - *Sequential Pipeline*（Researcher → Writer → Reviewer）
     - *Parallel Analysis*（Multi-Angle Analysts → Synthesizer）
     - *Iterative Loop*（Drafter ↔ Critic with `exit_loop`）
     - *HITL Code Workflow*（Planner → Human Approval → Coder）
   - 下方是卡片/列表形式的已有工作流（清晰展示名称、状态徽章、节点数、最近运行状态、更新时间，以及**重命名 / 复制 / 删除**操作）。
   - 不再出现空白画布 + 满屏禁用按钮 + 无意义的左下角节点拖拽栏。

2. **进入编辑器后 → 三栏 Studio 布局**：
   - **顶部极简工具栏 (48px)**：
     - 左侧：`← Workflows` 返回列表 | 可内联编辑的工作流名称 | 状态徽章（`Saved` / `Unsaved` / `Published r2`）
     - 中间：视图/布局工具（`Auto Layout`、`Validate`）
     - 右侧：`Workflow Settings`（并发/权限/失败策略弹窗）| `Publish`（版本发布，供 `@workflow` 使用）| 主按钮 **`▶ Test Run`**（或运行时变为 **`■ Stop`**）
   - **左侧可折叠面板 (240px) — 专注“构建积木”**：
     - **Workflow Primitives**：`LLM Agent`（直接拖出内联 Agent）、`Sequential`、`Parallel`、`Loop`、`Router`、`Human Approval`
     - **My Saved Agents**：可搜索的已有 Agent 列表（拖出自动预绑定该 Agent）
     - （可选 Tab：`Workflows` 快速切换器，带删除按钮，不再与积木栏上下互挤）
   - **中间主画布（ReactFlow 增强）**：
     - **高可读性节点卡片 (230~260px 宽)**：彻底去掉 `max-width: 80px` 截断。卡片展示：
       - 顶部色条 + 类型图标 + 完整名称 + 状态指示灯
       - 摘要行：绑定的 Agent/模型名、工具数徽章、`→ {{output_key}}` 输出芯片
       - 运行时实时显示：当前正在调用的工具名（如 `Running grep...`）或完成耗时/Token 徽章（如 `4.2s · 1.8k tok`）
     - **Click-to-Add 快捷构建**：悬停节点下方或连线中点出现 `+` 按钮，点击即可插入下一个 Agent / Parallel 分支 / Loop / Approval，自动连线并微调布局——**单手点几下就能搭好一条流水线**。
     - **清晰的可视化容器**：`Loop` 和 `Parallel` 可作为分组容器（ReactFlow Group/Subflow 或折叠区块）直观展示循环体与并发分支。
     - **修复 Dirty 状态**：仅在真正的结构变更（位置拖拽结束、节点增删、边增删、属性修改）时置 `dirty = true`，挂载测量和单纯点击选中绝不触发 dirty。
   - **右侧统一 Inspector 面板 (360~420px，常驻/可收起，彻底删除全屏遮罩 `NodeInspectorDrawer`)**：
     - 三个清晰 Tab，互不打架：
       1. **`Config`（配置）**：选中节点显示该类型的完整真实表单（Agent 选 Inline/Saved、Model、Tools/Skills、Prompt 编辑器 + `{{变量}}` 芯片点击插入、`output_key`、JSON Schema、Retry/Timeout；Router 配置条件规则或 LLM 路由；Loop 配置 `max_iterations` 与退出条件；Approval 配置审批文案）；未选节点时显示 Workflow 级设置（Input Schema、Workspace、Trust Mode、Concurrency）。
       2. **`Test & Run`（ADK 风格试运行沙盒）**：
          - 顶部**真实任务输入框**（支持自由文本或按 `input_schema` 自动生成的表单 + 选择目标 Project/Workspace + 一键 Run / Re-run）。
          - 中部**实时执行时间线（Execution Trace）**：点击画布上任意节点即可聚焦该节点的流式 Thought / ToolCall / ToolResult / Final Output / Error。
          - 若触发 `Approval` 或工具审批，**原位渲染高亮审批卡片**（Approve / Reject + 反馈意见输入框），点击即恢复执行。
          - 底部展示**Shared State（黑板变量实时视图）**与聚合 Token / 耗时指标。
       3. **`History`（运行历史与发布版本）**：查看历史 Runs（点击可把历史结果回放到画布上逐节点查看）和不可变 Revisions 列表。

#### (2) AI Co-Builder 联动（Phase 3）
- 在画布底部增加一个可折叠的 **AI Builder 指令条**（类似 Google ADK Visual Builder 的 AI Assistant）：
  - 输入 `"帮我搭一个研究财报的工作流：先并行查新闻和财报数据，再让分析师写报告，最后人工审批"`
  - 直接复用后端 `WorkflowAuthoringService` 生成结构并实时渲染到画布上，用户可继续用拖拽/点击微调每个节点，形成 **"AI 生成骨架 + 可视化精修 + 原地沙盒试跑"** 的完整闭环。

---

## 5. 分阶段落地路线图

为了控制风险、每一步都立刻可用且可回归验证，建议分 **4 个阶段** 推进：

### Phase 0：止血与清理（1~2 天，立刻消除最恶劣的 Bug）
- 修复 `selectWorkflow` 未调用 `getWorkflow` 导致清空画布的致命 Bug。
- 前端侧边栏接入 `delete_workflow` 与 `delete_workflow_library_entry`（含清理已有重复垃圾项），修复 `publish_legacy_workflow_for_chat` 重复生成 UUID 问题。
- 修复点击节点弹出全屏遮罩 `NodeInspectorDrawer` 盖死 `NodePropertiesPanel` 的交互 Bug。
- 修复 `run_workflow` 传入真实 `workspace` / `project_id` / `permission_ceiling`，并在点击 Run 前提供输入弹窗/输入框（干掉硬编码 `{ task: "Run workflow" }`）。
- 修复 `nodes.css` 80px 截断与 `handleNodesChange` 幽灵 dirty 状态。

### Phase 1：统一模型与打通真实执行层（3~5 天）
- 统一 Workflow 数据模型（单一 `workflow_id`、单轨 Draft/Revision 生命周期、自动迁移旧表数据）。
- 升级 `WorkflowSpec` 编译器与执行器：
  - 真正打通 Agent 的 `instruction` 模板插值（`{{input}}` / `{{state.key}}`）、`output_key` 共享 State、`model_override`、`max_iterations_override`、`output_schema` 与 **Inline Agent**。
  - 修复 `CustomAgentActivityAdapter`：失败正确传播、透出真实 Token/耗时指标、打通 `event_tx` 实时流式推送（Tauri Events 取代 200ms 轮询）。
  - 修复假并发：按 workspace 细化资源锁，释放只读/分析 Agent 的真实并行能力。
  - 真正实现 `Router` 条件分支（含 `NodeSkipped` 与 Join 逻辑）和 `HumanApproval` 信号命令（`send_workflow_signal` / `pause` / `resume`）。

### Phase 2：ADK 风格 Visual Builder UI & Live Test Sandbox（4~6 天）
- 实现 Workflow Hub 首页（模板一键创建 + 统一列表管理）。
- 升级三栏 Studio：高信息密度节点卡片、`+` 号 Click-to-Add、自动布局、可读节点 Key + `{{变量}}` 芯片选择器。
- 实现右侧统一 Inspector（`Config` / `Test & Run` 实时流式沙盒 + 原位审批卡片 + Shared State 面板 / `History`），废弃 `RuntimeWorkflowDetail` 割裂只读页和 `NodeInspectorDrawer` 遮罩。

### Phase 3：ADK `Loop` 原语与画布内嵌 AI Co-Builder（3~5 天）
- 引擎与画布原生支持 `Loop` 容器（`max_iterations` + 内置 `exit_loop` 工具 + 迭代回放轨迹）。
- 画布底部接入 AI Co-Builder，打通自然语言生成/修改与可视化画布的双向同步。

---

## 6. 需要确认的关键决策点

1. **架构合并方向**：是否同意**彻底合并** Legacy Canvas 和 Runtime Library 为唯一一套 Workflow（取消只读 `RuntimeWorkflowDetail` 视图，所有聊天创建的和画布创建的都在统一 Studio 里编辑和发布）？
2. **数据传递模式**：是否采用 ADK 风格的 **共享 State + `output_key` + `{{变量}}` 选择器**，淡化/移除繁琐的 `Input`/`Output`/`Transform`/边字段映射胶水节点？
3. **推进节奏**：是先直接落地 **Phase 0 + Phase 1（修完所有致命 Bug + 打通统一执行引擎和实时事件流）**，还是希望直接按 **Phase 1 + Phase 2 一次性重做整个 Workflow Studio**？
