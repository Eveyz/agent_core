# Agverse React 前端全面架构、状态管理与性能深度审计报告

- **日期**: 2026-12-13
- **状态**: **已全部落地完成（Phases 0–4 Complete · 2026-12-13）**
- **审计范围**: `app/src/` 全部源码（260+ 文件，83,447 LOC，含 7 个 Redux slices、15+ 自定义 hooks、全部布局/Chat/Agents/Workflow/Schedules/Settings/Onboarding/Preview 组件与 21 个 CSS 文件）+ 对应 Rust Tauri 事件发射端（`app/src-tauri/src/`）+ Vite 生产构建产物实测
- **当前基线**: Vitest `53 passed / 338 tests passed`；Vite 生产构建首屏同步加载约 **`1.06 MB`**（`index.js` 563.8 KB + `react-vendor` 195.4 KB + `state-vendor` 31.3 KB + `markdown-vendor` 41.3 KB + `index.css` 244 KB）
- **核心原则**: **克制、实证、高 ROI**——不为了拆分而拆分，不盲目堆砌 `memo`/`useMemo`/`useCallback`，保留并巩固现有已经做得很好的设计，集中消除真正拖垮帧率、导致崩溃/Bug、制造重复状态与事件风暴的结构性问题。

---

## 一、总体诊断：哪些已经做到一流，哪些拖累了“开源示范级”目标

### 1.1 已经做得非常出色的部分（务必保留，切勿过度重构）
- **主 Chat 流式隔离引擎**（`features/chat/liveStreamStore.ts` + `streamBookkeeping.ts` + `hooks/useAgentEventListener.ts` + Rust `agent-event-batch` 16ms 批处理）：已将主聊天的高频文本增量从 Redux/Immer 中剥离，40 KB 混合 Markdown 流式实测 p95 = `1.62 ms`。
- **内存与滚动基础设施**：`ByteLruCache`、`memoryPressure.ts`、`LazyEntry` 共享 `IntersectionObserver` 池、`scrollPin.ts`、`prependScrollAnchor.ts`、`useResizableSidebar` 直接操作 DOM 样式零 React 重渲染。
- **重型依赖按需加载**：`katex`、`leaflet`、`shiki` 语法包以及 `WorkflowEditor`、`AgentsPage`、`SchedulesPage`、`SettingsModal`、`OnboardingView`、`RightSidebar` 均已 `React.lazy` 懒加载。
- **CSS 变量主题系统**：`index.html` 首屏防闪烁内联脚本 + `theme.css` 四套主题预设非常干净。

### 1.2 距离“开源社区性能最佳示范 React App”的 6 大核心差距
1. **严重的不对称优化（主 Chat 做到 95 分，其余页面停留在 40–60 分）**：
   - **Agents/Channels** 存在全应用最猛烈的事件风暴（Rust 逐 token 无批处理推送 + `useAutoScroll` 60Hz 销毁重建 `ResizeObserver` 和 6 个 DOM 监听器 + 1.5s 全量历史轮询）。
   - **Schedules** 页面根节点挂着无条件 `1s setInterval`，每秒重渲染整个页面（包含 1,012 行且根本不用时钟的 `ScheduleEditor`）+ 每秒分配 ~35 个 `Intl.DateTimeFormat`。
   - **Workflow Studio** 将 30Hz 流式文本和 60Hz 节点拖拽坐标全部打入全局 Redux，且隐藏的 Inspector Tab 保持挂载并持续做全图转换与 `JSON.stringify`。
2. **8 个真实存在的运行时崩溃/逻辑/安全 Bug**（包括 `UserRow` 违反 Rules of Hooks 进入编辑即崩溃、`AppHeader` 重开 Preview 点击后瞬开瞬关、`Escape` 在弹窗打开时误中断 Agent 且丢流式文本、切换会话时误改错标题、`ClarificationOverlay` 连续提问锁死、`ScheduleDetail` 切任务残留删除确认态、`StepConfigPanel` Schema 串台、`McpTab` 明文暴露 Token）。
3. **全局 Redux 存在 3 处“每次 dispatch 全应用误触发”选择器炸弹 + 10 个完全死亡的 State 字段**：
   - `useSkills` 每次 Redux dispatch 都 `Object.values(sessions).flat().find(...)`；`PreviewPanel` 和 `AddContextMenu` 的 `?? []` 在每次 dispatch 都返回新数组引用；`chatSlice` 每次事件批处理都在 Immer 里白白克隆从未被读取的 `isDirty` / `contentRevision` / `persistedRevision`。
4. **双轨事件总线混乱**：在 Redux 之外还混用 `window.dispatchEvent('open-right-sidebar')`（含 `__replayed` rAF 补丁）与 `window.dispatchEvent('agent-conversations-changed')`（9 处广播，触发打开频道时 3 次重复 `list_channels` IPC）。
5. **严重的两极分化与代码重复**：10 个超过 1,000 行的巨型文件（`ProviderTab.tsx` 高达 **2,695 行**），同时存在多处整块复制粘贴（`ProviderTab` vs `OnboardingView`、`NewAgentModal` vs `AgentConfigTab`、4 套独立手写的模型搜索下拉框、7 处复制 400+ 行下拉框键盘/外部点击逻辑、6 处剪贴板复制逻辑）与少量过度切碎的 20–35 行空壳包装文件。
6. **首屏 CSS 与死代码包袱**：`settings.css`（3,410 行 / 64 KB）和 `.onboarding-*`（564 行）在首屏同步加载，占了 `index.css`（244 KB）的 **33%**；另有 7 个彻底无引用的源码文件、153 行死 `FileTree` 组件、2 个零引用 npm 包、以及处于默认关闭状态却往 `dist/` 打包了 **478 KB** 的 `streamdown` / `mermaid` 产物。

---

## 二、全局审计（对应需求 1–5）

### 全局 1：整体架构与 Best Practice 检查

| 架构维度 | 现状问题（含精确位置） | 改进原则（克制方案） |
| :--- | :--- | :--- |
| **Root 组件爆炸** | `App.tsx`（997 行）承担了路由视图、30 个 `useSelector`、全局 `useAutoScroll`（含 `isAtBottom` 状态）、4 个主题同步、2 个 Cron IPC 监听、300 行斜杠命令与发消息逻辑、审批/澄清浮层与 Toast。任何滚动跨阈值/主题切换/配置变动/后台 Cron 完成都会重渲染整个根组件。 | 抽出 `useSendMessage`（纯命令与发送逻辑），把 `<ThemeSync />`、`<CronToast />`、`<ComposerOverlays />` 下沉为独立叶子节点，将 `useAutoScroll` 收回到 `ChatArea`（或把 `isAtBottom` 放入轻量外部订阅只重渲染回到底部按钮）。 |
| **双轨事件总线** | ① `open-right-sidebar` 自定义 DOM 事件在 `App.tsx:210`、`RightSidebar.tsx:353-403`（rAF `__replayed` 重放）、`OverviewTab.tsx:209`、`ReviewTab.tsx:419`、`AppHeader.tsx:41` 之间互相监听/重放，直接引发了“点击 Reopen Preview 瞬开瞬关”Bug 与 `ReviewTab` 双重执行。<br>② `agent-conversations-changed` DOM 事件在 9 处广播，打开一个频道触发 3 次重复 `list_channels` IPC。 | ① 右侧栏打开/定位请求收归 Redux UI 状态（或直接作为 `RightSidebar` 的受控 `request` prop），彻底删除 `window` 事件和 `__replayed`。<br>② 频道列表变更统一由 Rust 推送事件 + 轻量状态同步替代 DOM 事件与 8s 轮询。 |
| **核心 UI 模式大量复制粘贴** | ① `ProviderTab.tsx`（2,695L）与 `OnboardingView.tsx`（1,014L）复制了 `uniqueProviderKey`、`discoveredModelToEntry`、模型发现与默认配置构造，且已出现**行为漂移 Bug**（本地 provider `api_key`、`api_mode`、`supports_images`、文档链接不可点击、无搜索截断前 24 个）。<br>② `NewAgentModal.tsx`（502L）与 `AgentConfigTab.tsx`（468L）几乎整页复制粘贴。<br>③ 搜索式模型下拉框被手写了 **4 份**（`ModelSelector`、`NewAgentModal`、`AgentConfigTab`、`MemoryTab` 的 `ReflectionModelSelector`）。<br>④ 下拉菜单外部点击 + `focusin` + 方向键 roving focus 在 **7 个组件**中重复了 **400+ 行**。<br>⑤ 剪贴板复制提示重复 **6 次**，`openExternalUrl` 重复 **4 次**，`escapeHtml` 重复 **3 次**，文件扩展名图标映射重复 **3 次**。 | 按“仅在 3+ 处重复或已产生逻辑漂移时抽取”的克制原则，抽取：`providerUtils.ts` + 共享 `DiscoveredModelPicker`、`AgentFormFields`、通用 `ModelPickerPopover`、`useDropdownMenu`、`useCopyFeedback`、`openExternalUrl`、`utils/fileIcons.tsx`。 |
| **全局工具目录重复请求** | `get_skills` 与 `list_available_tools` 在 `StepConfigPanel`（永不过期模块缓存）、`AgentConfigTab`（无缓存无取消）、`NewAgentModal`（无缓存）、`ScheduleEditor`（每次打开重拉）各自为政。 | 统一通过 Redux 或单一可失效的 catalog helper 获取，消除重复 IPC 与新装 skill 不可见的问题。 |
| **首屏 CSS 架构** | `App.css` 同步 `@import` 了 11 个样式表，使 `index.css` 达 **244 KB**。其中 `settings.css`（64 KB，3,410 行，仅 12 个通用类被外部引用）和 `empty-state.css:267-830` 的 `.onboarding-*`（564 行）对应的是 `React.lazy()` 懒加载页面！`skill-selector.css`（160 行）12/15 个类已死。 | 将约 10 个通用基础控件类（`.btn-primary`/`.btn-secondary`/`.settings-input`/`.field-error` 等）提到 `widgets.css` 或 `controls.css`；`settings.css` 移入 `SettingsModal.tsx` 懒加载；`.onboarding-*` 移入 `OnboardingView.css` 懒加载；删除 `skill-selector.css`。首屏 CSS 直接缩减 **~80 KB（-33%）**。 |

---

### 全局 2：State Management 极致化与 Redux 合理性审查

#### 2.1 Redux 职责边界诊断（什么该放 Redux，什么绝不该放）
- **适合放 Redux**：跨页面/跨面板共享的低频领域状态（`project`、`settings`、`agents` 列表、`schedules` 快照、`chat` 结构化 turn/tool/approval/subagent 树、右侧栏打开状态）。
- **不该放 Redux（正在造成性能风暴）**：
  1. **`workflowSlice.nodeStreams`**（`workflowSlice.ts:266, 597-654`）：30Hz 流式文本打入全局 Redux，每次触发全应用所有 `useSelector`（含 React Flow 每个节点 8 个 selector）。**应复用主 Chat 的 `useSyncExternalStore` 模式，迁至外部 `workflowStreamStore.ts`**。
  2. **Workflow 节点拖拽中的每帧坐标**（`WorkflowEditor.tsx:416-431`）：`onNodesChange` 每帧 pointermove（60Hz）dispatch `applyCanvasNodes` 进 Redux。**拖拽过程应保留在 `WorkflowCanvas` 本地状态，仅在 `dragging === false` 时提交一次 Redux**。
  3. **`/btw` 侧边流式增量**（`useAgentEventListener.ts:254` → `chatSlice.btwDelta`）：每帧打 Redux 重渲染 `ChatArea`（进而波及所有 `LazyEntry`）。即使留 Redux，也必须将 `btwEntries` 订阅下沉到独立 `<BtwEntriesList />` 子组件，彻底隔绝 `ChatArea`。
  4. **`previewSlice.logs`**（`previewSlice.ts:116-125`）：每条 dev server stdout/stderr 日志同步 dispatch 进 Redux，且 `stopPreview.fulfilled` 时从未 `delete state.logs[id]`（内存泄漏）。建议在 `usePreviewEvents.ts` 做 rAF/100ms 批处理，并清理停止后的日志。

#### 2.2 3 个 P0 级 `useSelector` 反模式（每次 Redux action 全应用误伤）
1. **`app/src/hooks/useSkills.ts:15` + `app/src/features/chat/skillScope.ts:18-22`**（**P0**）：
   - `ChatInput` 常驻挂载，每次应用内任意 Redux dispatch 都会执行 `resolveSkillScope(state.project)`，内部调用 `Object.values(project?.sessions ?? {}).flat().find(...)`——**每次 dispatch 都把所有项目的所有 session 展平分配一个新数组并线性扫描**！
   - **修复**：用 `createSelector` 缓存，并优先查 `sessions[activeProjectId]`，彻底消除 `.flat()` 分配。
2. **`app/src/components/preview/PreviewPanel.tsx:20-22`**（**P0**）：
   - `descriptor ? state.preview.logs[descriptor.id] ?? [] : []`：没有日志时每次 dispatch 都返回新 `[]` 引用，导致 `PreviewPanel` + `PreviewBrowserChrome` + `NativePreviewSurface` 在全应用任意 Redux action 时疯狂重渲染；有日志时即使 `status === 'ready'`（不展示日志）也随每行日志重渲染。
   - **修复**：用模块级 `EMPTY_LOGS`，并将启动日志订阅抽成仅在 `!isReady` 时挂载的 `<PreviewStartupLogs />`。
3. **`app/src/components/chat/AddContextMenu.tsx:32`**（**P0**）：
   - `state.settings.config?.mcp?.servers ?? []`：配置加载前或 `mcp.servers` 为空时每次 dispatch 返回新 `[]`。直接用原始值 selector 返回 `enabledCount: number` 即可。

#### 2.3 重复 State、错位 State 与隐藏副作用
- **`store.ts:108-126` 误把 `setAppearance` 列入 `isConfigPersistingAction`**：`appearance` 存在 `localStorage`，根本不在 `AppConfig` 里！但每次切换亮/暗模式都会触发 `saveConfig` 写磁盘 + `fetchModelCapabilities` IPC + 替换 `state.settings.config` 引用重渲染整个 `App`。
- **10 个完全死亡的 Redux State 字段（零 UI 读取，却仍在 Immer 中维护/克隆）**：
  - `chatSlice.ts`: `isDirty`、`contentRevision`、`persistedRevision`（**每次 `agentEventsBatch` 都会 `markDirty` 触发 Immer 克隆这两个对象！**）、`_thinkBuffers`、`appliedEventIdsByRun`、`_appliedEventCountByRun`、`pendingEventsByRun`（已迁去 `streamBookkeeping.ts` 但未从 `ChatState` 清理）、`cacheMetricsByRun`（只写不读）。
  - `agentSlice.ts`: `skillsLoading`（永为 `false`）。
  - `workflowSlice.ts`: `selectedEdgeId`（只写不读）。
- **双份 Transcript 内存占用**：`chatSlice.ts:1300` 在 `resumeSession.fulfilled` 将包含巨大 `metadata.blocks` 的完整 `prompts` 保留在 `allPrompts[sid]`，同时又展开一份到 `entries[sid]`；而 Overview 已改用轻量的 `promptHeaders[sid]`。已物化进 `entries` 的 prompt 无需在 `allPrompts` 长期双份驻留。
- **未按 ID 隔离的全局数组导致闪烁/竞态**：
  - `agentSlice.ts:89-90`：`history` 和 `memories` 是全局单数组而非 `Record<agentId, ...>`，切换 Agent 时闪现上一个 Agent 的数据且存在乱序覆盖风险。
  - `workflowSlice.ts:341-393`：切换或退出 Workflow 时未清空 `runs` 与 `revisions`，闪现旧工作流历史。
- **冗余重复扫描的 Selectors**：`App.tsx:126-296` 同时订阅 `selectEntryIds` + `entriesLength`、`selectPendingApprovalCount` + `selectHasActivePendingApproval` + `selectPendingApprovals`（把全部 entries + subagents 完整扫两遍）、`selectHasActivePendingClarification` + `selectActivePendingClarification`（再扫两遍）。全部可从 2 个 memoized selector 派生。
- **跨 session 过度订阅**：`OverviewTab.tsx:100,104-106` 订阅整个 `projects`/`allPrompts`/`promptHeaders`/`plans` 字典而非 `[activeSessionId]`；`Sidebar.tsx:800-808` 把整个 `processing` 和 `unreadSessions` 字典传给所有（含折叠的）`ProjectGroup`；`SchedulesPage.tsx:39-51` 订阅整个 `state.schedules`（包含无关的 `latestToast`/`unreadSessions`）。

---

### 全局 3：高频 SSE / Tauri 流式事件管线全景审计（防“事件风暴”）

全项目共有 **9 条后端→前端事件通道**（无浏览器 `EventSource`，所有 LLM SSE 均经 Rust 聚合后走 Tauri `emit` IPC；另有 `gateway/src/stream.rs` 为独立远程 HTTP SSE 网关）：

| 事件通道 | 后端发射端 | 前端消费端 | 是否存在事件风暴 / 问题诊断 |
| :--- | :--- | :--- | :--- |
| **`agent-event-batch`** | `lib.rs:786`（16ms / 32 条批处理） | `useAgentEventListener.ts` → `liveStreamStore` / Redux | **整体优秀，但有 4 个高频漏点**：① `useLiveStreamText`（`liveStreamStore.ts:532`）传入内联 `subscribe` 箭头函数，导致 `useSyncExternalStore` **60–120Hz 每帧退订再重订**；② `LiveAssistantBlock` 每帧执行 `stripContextStatus` 的 6 遍全量正则（无快速存在性检查）；③ `MarkdownContent.tsx:452-498` 大代码块和长列表未命中 `>2048` 快路径且 `hasPotentialMathDelimiters` 在 `katexReady=true` 时仍每帧全量扫串；④ `useAgentEventListener.ts:284` 仍监听后端已不发送的旧 `'agent-event'`（且 L142 `ev.subagent_id ? ev.message_id : ev.message_id` 为死三元）。 |
| **`agent-conversation-event`** | **`agent_conversation_runtime.rs:182`（无批处理！逐 token `emit`）** + `channel_commands.rs:1300` | `AgentConversationChat.tsx:514` + `ConversationTimeline.tsx:198` | **🔴 P0 级全应用最大风暴**：① Rust 逐 token 发射（多 Agent 并发可达 **150–300 IPC/s**），且每 200ms 整段克隆 `overlay_text` 序列化 JSON；② 前端 rAF 批内循环调用 `applyConversationAgentEvent` 对每条事件 `cloneBlocks`（$O(E \times B)$）再全量跑正则；③ `liveTurn` 保存在 1,074 行根组件，导致每帧重渲染整个时间线 + 击穿 `memo(PermissionApprovalCard)`；④ **致命放大器**：`ConversationTimeline.tsx:198` 把每帧变引用的 `liveTurn` 传入 `useAutoScroll({ deps })`，导致 **60Hz 销毁并重建 `ResizeObserver` + 卸载重绑 6 个 DOM 滚动/触摸监听器 + 同步 reflow**；⑤ 同时还叠加 **1.5s 全量轮询** `open_agent_channel`（带死字段 `swarm`/`live_turns`/`pending_actions` 与冗余 `session` 加载）+ 无条件 1.5s 轮询 `get_channel_room_board` + Sidebar 8s 轮询 `list_channels`！ |
| **`agent-conversation-approval`** | `agent_conversation_runtime.rs:192` | `AgentConversationChat.tsx:432` | 频率低；但 `AgentsPage.tsx:105` 给 `<AgentConversationChat key={selectedChannelId}>` 强行重建，切频道时重复拆装 2 个 Tauri IPC 监听。 |
| **`workflow-stream-batch`** + 死 **`workflow-stream-event`** | `lib.rs:4549-4593`（32ms Rust 合并文本） | `useWorkflowEventListener.ts` → Redux `workflowSlice` | **🟠 P1 级 Redux 风暴**：Rust 侧做得很好，但前端每帧将 `workflowStreamBatchReceived` 打入全局 Redux，触发全应用 selector 扫描 + 每个 React Flow 节点 8 个 selector（含 `agents.find()` 线性扫描）+ 隐藏的 `TestRunSandbox` 持续重算；且 `useWorkflowEventListener.ts:74-86` 监听了一个 Rust 永不发射的 `'workflow-stream-event'`。 |
| **`workflow-state-event`** | `lib.rs:4615` | `useWorkflowEventListener.ts:45` → Redux | 每次节点状态变迁都序列化全量 `{ snapshot, events }`，而前端完全丢弃 `events`；且隐藏 Tab 持续执行 `JSON.stringify(runSnapshot.state)` 与 `unwrapOutputForDisplay`。 |
| **`cronjob-event`** & **`cronjob-chat-updated`** | `lib.rs:4677` & `cron_executor.rs:167` | `App.tsx:405-440` → Redux `schedulesSlice` | **🟠 P1 双重拉取风暴**：`schedulesSlice.ts` 全部 7 个变更 thunk 手动 `dispatch(fetchCronDashboard())`，紧接着 120ms 后 `App.tsx` 收到 `cronjob-event` 再拉一遍，每次操作 **2× IPC**；收到 `cronjob-chat-updated` 时若点击未读会话还会与 `useSessionLoader` 重复触发 `resumeSession`。 |
| **`preview-event`** | `preview/manager.rs:196, 383` | `usePreviewEvents.ts` → Redux `previewSlice` | **🟠 P1 未批处理日志流**：每行 dev server 日志直打 Redux，叠加 `PreviewPanel` 订阅漏洞，触发频繁重渲染；`NativePreviewSurface` `ResizeObserver` 拖拽侧边栏时无 rAF 节流并发打位置/尺寸 IPC。 |
| **`btw-event`** | `lib.rs:957-1014`（逐 delta 发射） | `useAgentEventListener.ts:295`（rAF 合并）→ Redux `btwDelta` | 前端已做 rAF 合并，但直写 Redux 导致 `ChatArea`（订阅 `selectActiveBtwEntries`）及所有 `LazyEntry`（受 `estimatedHeight` 拖累）在 `/btw` 流式时 60Hz 重渲染。 |

---

### 全局 4：组件切分粒度评估（过粗 vs 过细）

#### 4.1 过粗的“巨石组件”（建议按自然职责拆分的 Top 清单，克制控制在 2–5 块）
全仓 `app/src/components/` 中 **23 个文件 ≥ 500 行，10 个文件 ≥ 1,000 行**：

| 文件 | 行数 | 臃肿原因 | 克制的自然拆分边界（不拆碎） |
| :--- | ---: | :--- | :--- |
| `settings/ProviderTab.tsx` | **2,695** | 把 5 个独立视图（Rail、Catalog、QuickConnect、ProviderForm、Detail+SyncDrawer）和工具函数塞在一个文件，且与 `OnboardingView` 大量重复 | 拆为 `provider/` 目录 5 个职责清晰的子组件 + `features/settings/providerUtils.ts`（与 `OnboardingView` 共享） |
| `layout/Sidebar.tsx` | **1,427** | 混杂导航壳、独立轮询的 `ChannelsAndAgentsSection`（385 行）、`ProjectGroup`、每项目独立弹窗、死 Tab 状态 | 移出本就独立的 `ChannelsAndAgentsSection.tsx` 和 `ProjectGroup.tsx`，Sidebar 本体降至 ~350 行 |
| `settings/MemoryTab.tsx` | **1,260** | 6 个子分区 + 162 行私有的第 4 份 `ReflectionModelSelector` + 400 行内联样式 | 复用共享 `ModelPickerPopover`，按“核心记忆 / 归档检索 / 反思配置”自然拆出 2 个子面板，内联样式迁回 `settings.css` |
| `workflow/StepConfigPanel.tsx` | **1,197** | 6 种不同节点类型的表单编辑器全堆在一个 switch 中 | 按节点类型拆为 `AgentStepEditor` / `RouterStepEditor` / `LoopStepEditor` / `WorkflowSettingsPanel` |
| `chat/mapSources.ts` | **1,127** | 混杂地图服务商 URL、坐标/折线解析、JSON 括号扫描、多格式标准化与压缩 | 拆为 `mapProviders.ts` / `mapParsers.ts` / `mapCompaction.ts`（纯工具模块） |
| `agents/AgentConversationChat.tsx` | **1,074** | 承载 14 个 `useState`、13 个 `useRef`、轮询、事件监听、流式叠加态，并向下透传 **43 个 props** | 将流式 `liveTurn` 隔离进独立流式子组件/外部 store；抽出 channel 同步 hook |
| `workflow/WorkflowEditor.tsx` | **1,049** | 混杂 Hub、Canvas 桥接、3 个 Inspector 连接器、测试输入状态与工具栏动作 | 移出 `TestPrompt` 状态到 `TestRunSandbox`（消除打字重渲染整页），将 Canvas 桥接逻辑独立 |
| `onboarding/OnboardingView.tsx` | **1,014** | 复制了整套 Provider 发现/连接流程 | 复用 `providerUtils.ts` 与 `DiscoveredModelPicker`，体量可直接减半至 ~450 行 |
| `schedules/ScheduleEditor.tsx` | **1,012** | 18 个 `useState` 塞在一个表单组件内 | 拆出 `CadenceBuilder.tsx` 与 `SecurityProfilePicker.tsx` |
| `App.tsx` | **997** | 30 个 selector + 300 行发送/斜杠命令 + 浮层/Toast/主题同步 | 抽出 `useSendMessage.ts` + `<ThemeSync />` / `<CronToast />` / `<ComposerOverlays />` |
| `review/OverviewTab.tsx` & `ReviewTab.tsx` | **928 / 782** | 重复扫描 `entries` 提炼文件改动，Diff 解析器内联在 `ReviewTab` | 共用 `extractSessionFileActivity`；抽出独立 `FileDiffViewer.tsx` 与 `memo(OverviewSubagentRow)` |
| `chat/PermissionApprovalCard.tsx` | **848** | 7 种工具预览器 + 快捷键 + 规则下拉 + 反馈框全在一起 | 抽出 `memo(ApprovalToolPreview.tsx)`（打反馈字不再重渲染 Diff） |
| `chat/ModelSelector.tsx` | **830** | 品牌图标 + 能力推断 + 悬浮子菜单 + 键盘导航全在一起 | 抽出 `ModelGlyph.tsx` + `memo(ModelSubmenu.tsx)` |
| `chat/ChatInput.tsx` | **785** | `input` 状态与静态工具栏/Footer 混在一起，每次按键全量重渲染 | 按渲染边界拆为 `ComposerEditor`（独占 `input` 与补全）+ `ComposerToolbar` + `ComposerFooter` |
| `chat/AgentTurn.tsx` | **692** | 文件变更统计卡片、通知、流式叶子、迭代分组混在一起 | 抽出 `FilesChangedCard.tsx`（与工具函数分离），不需再过度细分 |

#### 4.2 切得太细 / 无意义的包装文件（建议合并或内联）
- **`components/agents/AgentTabs.tsx`（25 行）**：仅被 `AgentDashboard.tsx`（96 行）一处引用，里面只是一个 4 分支 `switch (activeTab)`——直接内联回 `AgentDashboard.tsx`。
- **`components/agents/chat/ApprovalCard.tsx`（36 行）**：仅把 4 个字段转传给 `PermissionApprovalCard`，且因为没包 `memo` + 传内联箭头反而**击穿了 `memo(PermissionApprovalCard)`**——直接内联或用稳定回调处理。
- **`channelWaitReason.ts`（18L）+ `channelWorkStatus.ts`（31L）+ `channelDisplayTitle.ts`（26L）**：3 个总计 75 行的小格式化文件，合并为一个 `channelHelpers.ts`。
- **`RightSidebar` vs `RightSidebarExpanded`（`RightSidebar.tsx` 内部）**：因 `App.tsx:941` 折叠时已直接卸载组件，外层折叠分支是死代码，可合并。
- **`PinnedSessionItem`（`Sidebar.tsx:728-765`）**：为**单个**置顶会话套一整套 `<SessionList>`（每项各挂一套分钟时钟订阅 + 2 个 `useState` + 2 个 `useMemo` + 右键菜单 DOM）——改为共用一组置顶列表或直接渲染 `<SessionRow>`。
- **`sessionDraftStore.ts`（35L）+ `useSessionDraft.ts`（54L）**：合并为单个 85 行文件。
- **`useWindowShow.ts`（17L）**：仅 `App.tsx:272` 调用一次，可改为 `main.tsx` 启动时 6 行直接调用（还能更早显示窗口）。
- **`workflowMentions.ts`（29L）+ `errorNotice.ts`（22L）**：分别与 `agentMentions.ts`（重复了完全相同的 `containsMentionToken`）和 `recoveryNotice.ts` 高度重合，可酌情合并。

#### 4.3 小但**设计合理、必须保留**的组件（切勿合并回去）
- `ThinkingBlock.tsx`（57L）、`GoalBanner.tsx`（50L）、`ProcessingTimer.tsx`（40L）、`EntryRow.tsx`（39L）：它们是**精准的订阅/计时器隔离边界**，防止高频更新波及父组件。
- `ErrorBoundary.tsx`（50L）、`AgentAvatar.tsx`（51L，7 处复用）、`ImageLightbox.tsx`（45L，2 处复用）、`ReadFileWidget.tsx`（60L）、`scrollPin.ts`（94L）、`prependScrollAnchor.ts`（72L）。

---

### 全局 5：代码瘦身与死代码 / 依赖 / 样式清理清单

#### 5.1 确认 100% 死亡的源码与静态资源（零生产引用，可直接删除）
1. **`app/src/components/chat/ThinkingLevelSelector.tsx`（342L）+ `.test.tsx`（232L）+ `model-dropdown.css:488-548`**：已被 `ModelSelector` 子菜单取代，共 **~635 行死代码**。
2. **`app/src/components/chat/SkillSelector.tsx`（300L）+ `styles/skill-selector.css`（160L 中 12/15 死类）**：已被 `AddContextMenu` 取代（仅保留 3 行 `.skill-selector-wrapper`）。
3. **`app/src/components/agents/SkillDrafts.tsx`（209L）**：零引用。
4. **`app/src/components/layout/FileTree.tsx:110-262`（153L）**：`FileTree` / `FileTreeItem` 组件零引用；仅 `getFileIcon`（L23–108）被引用，应迁至 `utils/fileIcons.tsx`。
5. **`app/src/components/layout/CosmicBackground.tsx`（13L）**：零引用。
6. **`app/src/hooks/useTimeout.ts`（24L）**：零引用。
7. **`app/src/hooks/usePreviewToolHandler.ts`（8L）**：空函数 stub（逻辑已并入 `store.ts`），删除文件及 `App.tsx:54,248` 调用。
8. **`app/src/hooks/useTokenCount.ts:10-62`（53L）**：`useTokenCount` / `computeTokenCount` 零引用。
9. **`app/src/hooks/useAutocomplete.ts:397-413,425`**：`highlightedHTML` 零引用，却在**每次按键**时白白执行正则转义和 `.join('')`。
10. **`app/src/components/ui/Toast.tsx`（90L）**：根部挂载了 `<ToastProvider>`，`App.css` 也加载了 `@keyframes toastSlideIn`，但 `useToast()` 全仓 **0 次调用**（实际通知用的是 `App.tsx:952` 的 `.cron-chat-toast`）。二选一：要么统一收编 Toast，要么直接删除。
11. **其他零引用函数/分支**：`turnHelpers.ts:288` `@deprecated progressiveToolVerb`、`conversationTurns.ts:92,497,508,1017` 恒等空操作 `foldPassItems` / 永不构造的 `pass_fold` / `conversationEventIsTerminal`、`AgentConversationChat.tsx:223` 只写不读的 `liveStartedMessageCountRef`、`App.tsx:176` 无实际作用的 `activeTab`（`'code' | 'write'`）、`Sidebar.tsx:1380` 无 `onClick` 的 "Connect Phone"、`ReviewTab.tsx:582` 无 `onClick` 的 `<MoreVerticalIcon />`、`settings.css` 约 **315 行**旧版卡片/表格死样式。
12. **死 Redux Actions/Thunks/Selectors（18 个）**：`chatSlice`（`agentEventReceived`、`clearChat`、`runStateChanged`、`clearSkillsCache`、`steerMessageInjected`）、`selectors.ts`（`selectActiveSessionTodos`、`pendingApprovalEqual`、`selectActivePendingApproval`）、`agentSlice`（`createAgent`、`clearAgentError`）、`previewSlice`（`startPreview`、`fetchPreviews`、`setPreviewVisibility`、`detectFramework`、`setActivePreview`、`clearPreviewError`、`closePreviewPanel`、`setPreviewPanelHeight`）、`previewApi`（`previewGet`、`previewClosePopout`）、`workflowSlice`（`renameStudioWorkflow`）。
13. **死静态资源**：`app/public/tauri.svg`、`app/public/vite.svg`、`app/src/assets/react.svg`（每次构建仍被复制到 `dist/`）。

#### 5.2 `package.json` 依赖与构建产物瘦身
- **立即移除的零引用包**：
  - `geist`（dependencies，已被 `@fontsource/geist-sans` + `@fontsource/geist-mono` 替代，0 引用）
  - `@welldone-software/why-did-you-render`（devDependencies，0 引用）
  - `vite.config.ts:29` 中残留的 `react-markdown`（已卸载）
- **待产品拍板的大头（478 KB + 654 LOC 原型）**：
  - `streamdown` + `@streamdown/math` + `AssistantMarkdownContent.tsx` + `StreamdownAssistantContent.tsx` + `streamdown-prototype/`（654 行明确标注为 `THROWAWAY PROTOTYPE`，且 `NOTES.md:43` 结论是**不替换**自研 `MarkdownContent`）。当前默认关闭（`VITE_STREAMDOWN_ASSISTANT` 未开启），但 Vite 仍向 `dist/assets/` 打包了 **`mermaid` 437.5 KB + 重复的第二份 `marked` 41.0 KB = 478.5 KB**，并拖累 `codeHighlighting.ts` 保留 ~90 行专供它的 token 缓存。建议确认不再需要后彻底移除。
- **`react-icons`（仅 2 处使用）**：因 `lucide-react` 缺少品牌/语言图标（Rust/Python/Docker 等），保留 `react-icons` 是合理的，但应把 `ChatInput.tsx` 和 `FileTree.tsx` 重复映射收归 `utils/fileIcons.tsx` 一处。

---

## 三、局部审计（对应需求 1–4）

### 局部 1：发现的 8 个 P0/P1 真实运行时崩溃、逻辑与安全 Bug（必须最先修）

| # | 严重度 | 文件与行号 | 根因与用户可感知故障 | 修复方式 |
| :--- | :---: | :--- | :--- | :--- |
| 1 | **P0 崩溃** | `components/chat/UserRow.tsx:132-159` | `if (editing) return (...)` 提前返回在 `const animateIn = useRef(...)` 之前——**违反 Rules of Hooks，点击编辑用户消息直接崩溃 React**。 | 将 `animateIn` `useRef` 移到 L132 之前。 |
| 2 | **P0 功能失效** | `components/layout/AppHeader.tsx:38-47` | `reopenPreview` 先同步派发 `open-right-sidebar`（`App` 置 `true`），紧接着又调 `onToggleRightSidebar`（`prev => !prev` 翻回 `false`），**右侧栏折叠时点击 Reopen Preview 瞬开瞬关打不开**。 | 删除 L44–46 的冗余 `onToggleRightSidebar()` 调用。 |
| 3 | **P0 数据丢失** | `hooks/useKeyboardShortcuts.ts:17-25` | 全局 `Escape` 监听未检查 `e.defaultPrevented` 或弹窗/下拉是否打开，**在任何弹窗按 Esc 关闭都会误中断正在跑的 Agent**；且漏调 `flushSessionLiveStreamsToRedux`，**直接丢弃尚未刷入 Redux 的流式正文**。 | 增加弹窗/输入守卫，并复用 `App.tsx` 带 flush 的共享 abort 逻辑。 |
| 4 | **P0 误改数据** | `components/layout/SessionTitle.tsx:23-37` | 编辑标题时切换会话，`isEditingTitle` 和 `titleEditValue` 不重置，按 Enter 会**把新选中的会话重命名为旧会话标题**。 | `useEffect(() => setIsEditingTitle(false), [activeSessionId])` 或加 `key={activeSessionId}`。 |
| 5 | **P0 交互锁死** | `components/chat/ClarificationOverlay.tsx:27-28` + `App.tsx:933` | 连续出现两个澄清问题时未重置 `submitting` / `selections`，**第二个澄清卡片的 Continue 按钮永久禁用锁死**（`ApprovalBlockUI.tsx:36` 同理）。 | 在 `App.tsx:933` 传入 `key={activePendingClarification.prompt_id}`（`ApprovalBlockUI` 同理）。 |
| 6 | **P1 误删风险** | `components/schedules/ScheduleDetail.tsx:64` + `SchedulesPage.tsx:187` | `confirmingDelete` 状态在切换任务时不重置，**在任务 A 点了一次 Delete 后切到任务 B，任务 B 直接处于“确认删除”武装态**。 | 给 `<ScheduleDetail key={selectedJob.id} />` 或在 `useEffect([job.id])` 重置。 |
| 7 | **P1 状态错乱** | `components/workflow/StepConfigPanel.tsx:713` | JSON Schema `<textarea defaultValue={...}>` 缺少 `key={selectedStep.key}`，切换同为 `schema` 模式的两个节点时**显示上一个节点的 Schema**。 | 添加 `key={selectedStep.key}`。 |
| 8 | **P1 安全/杂项** | `components/settings/McpTab.tsx:578,592`；`DialogManager.tsx:76-106`；`AgentConversationChat.tsx:566-577`；`mapSources.ts:946`；`MemoryTab.tsx:430...` | ① `McpTab` 明文渲染 `GITHUB_PERSONAL_ACCESS_TOKEN` 等 env 与 `X-Goog-Api-Key` header；② `DialogManager` Prompt 输入框按 Enter/Esc 触发两次回调（未 `stopPropagation`）；③ `AgentConversationChat` 在 `setView` updater 内做 `dispatchEvent` 副作用且存在 React 18 batching 竞态；④ `mapSources.ts:946` `parsePolyline(row.polyline) \|\| parsePolyline(row.polyline)` 重复调用笔误；⑤ `MemoryTab`/`SkillsTab` 6 处引用未定义的 CSS 变量 `var(--bg-tertiary)`；⑥ `useResizableSidebar.ts:78` 窗口外松开鼠标或 `blur` 时全屏透明遮罩卡死。 | 逐项精准修复（均在 5–15 行以内）。 |

---

### 局部 2：`memo` / `useMemo` / `useCallback` / `useContext` 理性审查

全仓统计：`memo` **86 处**、`useMemo` **173 处**、`useCallback` **301 处**、`useContext` **2 个**。
**核心结论：并非不够多，而是“该稳的地方被击穿了，不该包的地方包了一堆”。**

#### 2.1 `useContext` 审查（全仓仅 2 处，克制得很好，仅 1 处缺陷）
- **`StudioCanvasActionsContext`**（`workflow/nodes.tsx:29`）：**用法正确**，`value` 已稳定 `useMemo`，避免把回调塞进每个 React Flow `node.data`。只需让 `handleDropBlock` 从 `store.getState()` 读 `agents` 即可 100% 稳定。
- **`ToastContext`**（`components/ui/Toast.tsx:14,45`）：**反模式**——`ToastProvider` 同时持有 `toasts` 数组状态且直接传字面量 `value={{ showError }}`，每次弹 Toast 都会重渲染所有消费者（且目前根本无人消费，建议合并或删掉；若保留，必须 `useMemo` 包 `value` 并把列表拆到子组件）。

#### 2.2 典型“无效/被击穿的伪优化”（应移除噪音或修复击穿点）
1. **被上游不稳定 props 击穿的 `React.memo`（修了上游，memo 立刻生效！）**：
   - `memo(LazyEntry)`：被 `ChatArea.tsx:377` 传变化的 `estimatedHeight={entryHeightLedgerRef.current.get(id)}`（`LazyEntry` 仅首次挂载读一次！）以及全员广播的 `onReady` 击穿。
   - `memo(AddContextMenu)`：被 `ChatInput.tsx:601-607` 的 5 个内联箭头回调每次按键击穿。
   - `memo(EditFileWidget)` & `memo(ReadFileWidget)`：被 `TurnIterationUI.tsx:92,102` 的 `argsWithHintPath()` 每次渲染 `return { ...args }` 新对象击穿。
   - `memo(UserRow)`（在 Subagent 详情页）：被 `SubagentDetailPage.tsx:39` 内联 `entry={{ ... }}` 击穿。
   - `memo(DialogManager)`：被 `useConfirmDialog()`（`DialogManager.tsx:156`）内联 `onClose={() => setDialogState(null)}` 击穿。
   - `memo(PermissionApprovalCard)`（在 Channel 聊天页）：被 `ApprovalCard.tsx:33` 未 memo 包装 + 内联 `onRespond` 击穿。
   - `memo(FileDiffViewer)`：被 `ReviewTab.tsx:454-526` 每次 `structureRevision` 重跑 `parseUnifiedDiff` 产生新 `diffRows` 数组击穿（还顺带清空用户展开的上下文行！）。
   - `memo(ProjectGroup)` & `memo(SessionList)`：被 `Sidebar.tsx:800-808` 传入整张 `processingBySession` / `unreadCronSessions` 字典击穿。
   - `memo(ChatArea)` / `memo(ChatInput)` / `memo(EmptyState)`：被 `App.tsx:470-773` 中 `handleSend` / `handleRetry` / `handleAbort` / `handleSteer` 依赖 `sessionTitle` / `defaultModel` / `runId` 击穿（明明 `store` 就在闭包里！）。
2. **纯噪音的 Cargo-Cult 优化（直接删掉，代码更清爽）**：
   - `Sidebar.tsx:1416` `memo(FolderOpenIcon)`（5 行单图标组件）
   - `SessionList.tsx:99-133, 289-303`、`SessionTitle.tsx:26-41`、`OverviewTab.tsx:263-279, 409-434`、`ReviewTab.tsx:386-399`、`TurnFooter.tsx:57-71`、`FeaturedMapCards.tsx:34,59`、`FeaturedWebCards.tsx:81`、`useGitBranch.ts:59-77`、`ChatInput.tsx:380`：**30+ 个只传给原生 `<button>`/`<div>` 或包在 `onClick={() => fn()}` 里的 `useCallback`**（零收益，徒增闭包与依赖数组分配）。
   - `TurnIterationUI.tsx:71`（`useMemo(() => count === 1)`）、`AgentTurn.tsx:416`（`formatTime`）、`SubagentWidgets.tsx:67`（返回单个 icon）、`PermissionSelector.tsx:29-41`（查 4 元素常量数组）、`ModelSelector.tsx:427`（仅渲染中同步调用的 `useCallback`）、`ReviewTab.tsx:39`（无依赖纯函数 `useCallback(getDiffItems, [])` 应直接提到模块顶层）。
   - `useAutocomplete.ts:397-413`：**死掉的 `useMemo(highlightedHTML)`**，每次按键白算。

#### 2.3 真正高价值但目前缺失的局部优化
1. **`liveStreamStore.ts:530-536`**：`useLiveStreamText` 的 `subscribe` 与 `getSnapshot` 必须用 `useCallback(..., [key])` 稳定化（消除 60–120Hz 退订/重订）。
2. **`mapSources.ts:1009-1048`**：在 `parseMapFeaturesFromJson` 前加一行 cheap 子串预检（`/"(?:places|pois|routes|paths|geocodes)"/.test(block.result)`），取消二次 `extractJsonValue`，并按 `TurnBlock` 做 `WeakMap` 缓存——避免每个 `read_file`/`bash`/`grep` 结果都走全文本 JSON 括号扫描 + 双重 `try/catch JSON.parse`。
3. **`chatUtils.ts:17` `stripContextStatus`**：先做 O(1) 关键字快筛再跑 6 个全局正则，避免 50 KB 流式文本每帧全量正则替换。
4. **`SchedulesPage.tsx:54-64` + `scheduleUtils.ts:307`**：把 1s 计时器下沉到仅显示倒计时的 `<RelativeCountdown />` 叶子（且在页签不可见/无秒级倒计时时降频），并把 `new Intl.DateTimeFormat(...)` 提到模块顶层。
5. **`ChatInput.tsx` 拆分编辑态 + `useAutocomplete.ts:231` 早退**：常规打字 `closeAutocomplete()` 已关闭时直接 return（不再 `setAutocompleteItems([])` 新数组）；将 `input` 独占在 `ComposerEditor`，使工具栏、`AddContextMenu`、`ModelSelector`、`ImageLightbox`（加 `memo`）在打字时 0 重渲染。
6. **`MemoryTab.tsx:1061`**：`useMemo(() => parseMarkdown(agverseContent), [agverseContent])`，避免 10s 轮询触发全量 Markdown 重解析（并在 reflection 关闭时停掉轮询）。
7. **`BashWidget.tsx:159-222` & `PermissionApprovalCard.tsx:121-332`**：`ShellOutputBody` 按行分类与 `wrapLines` 解耦并 memo 化，接入同步 `getCachedHighlightedCode` 缓存与可取消高亮；`PermissionApprovalCard` 将 `ToolPreview` 抽为 `memo` 子组件并仅在 `<details>` 展开时再 `JSON.stringify(toolInput)`。
8. **`ReviewTab.tsx` Diff 缓存 + O(N) 化**：按 `(path, block.result)` 缓存 `diffRows` 引用，保留 `memo(FileDiffViewer)` 和展开的上下文行；消除 L59–88 的 $O(N^2)$ 嵌套扫描与 `key={idx}` 导致的 `splice` 全量重排；文件再次被编辑时失效对应 `fileContents` 缓存。
9. **重复 IPC 合并**：
   - `useSkills.ts:33-36`：`refreshFromDisk` 不要先清 `skillsCache = null` 再 force fetch（触发 2–3 次并发 `get_skills` 磁盘扫描），直接单次 `fetchSkills({ force: true })` + in-flight 去重。
   - `FeaturedWebCards.tsx`：`previewImageCache` 增加 in-flight Promise 去重（消除父子同时发 2 次 `resolve_page_image`）。
   - `useGitBranch.ts`：加 `cancelled` 防竞态 + 按 path 共享缓存/订阅（消除空会话时 `EmptyState` 与 `ChatInput` 同时发 2 次 `list_git_branches` 且切换分支后不同步的问题）。
   - `ContextUsagePopover.tsx:133-169`：合并 `contextUsageRevision` 与 `isProcessing` 导致的双发 `get_context_usage`，且弹窗关闭时轮询不调 `setLoading(true/false)`。
   - `RightSidebar.tsx:119` + `OverviewTab.tsx:322`：由 `RightSidebar` 统一拉一次 `list_session_artifacts` 作为 prop 传入 `OverviewTab`。
   - `geocodePlaces.ts:87`：串行 `for ... await` 改为 `Promise.all` + `AbortController`。
   - `TurnFooter.tsx:130` & `SubagentWidgets.tsx:60`：`TurnFooter` 仅在 8s 阶段切换时更新 state（省去 7/8 无效渲染）；`SubagentCard` 复用 `ElapsedTime` 隔离 1s 计时器。

---

### 局部 3：建议配合修改的 Rust 后端点（精准、小改动、大收益）

| # | Rust 文件与位置 | 现状瓶颈 | 建议改动 | 预期收益 |
| :--- | :--- | :--- | :--- | :--- |
| **B1** | `app/src-tauri/src/agent_conversation_runtime.rs:124-195` | 频道内多 Agent 对话每个 `AgentEvent::MessageUpdate`（逐 token）直接 `app_handle.emit("agent-conversation-event", ...)`，无批处理；且每 200ms 整段克隆 `overlay_text`。 | 照搬 `lib.rs:4543-4593` 的 `workflow-stream-batch` 模式，加 **32ms Rust 侧 delta 合并批处理**（`agent-conversation-event-batch`），仅 `ToolStart`/`ToolEnd`/`ApprovalRequired`/终态立即 flush。 | 多 Agent 频道流式 IPC 降 **10x–30x**，WKWebView 主线程大幅减负。 |
| **B2** | `app/src-tauri/src/channel_commands.rs:461-512` + `core/src/channel/tools.rs:340` | 每次 1.5s 轮询 `open_agent_channel` 全量读 SQLite 历史 + 全量 `observe(0)` + 查前端**零使用**的 `swarm`/`live_turns`/`pending_actions` + 冗余 `session_manager.resume()`；随后前端还单独再发 `get_channel_room_board`；Sidebar 每 8s 轮询 `list_channels`。 | ① 去掉 `AgentConversationView` 死字段，当 `entries` 非空时跳过 `session_manager.resume()`，直接内嵌 `room_board`；<br>② 在 `update_room_board` 发射 `"channel-board-updated"`，在频道列表变更点发射 `"channel-list-updated"`；<br>③（可选进阶）提供增量 `observe_agent_channel(channel_id, after_seq)`。 | 彻底干掉 1.5s 全量历史轮询、1.5s RoomBoard 轮询与 8s Sidebar 轮询。 |
| **B3** | `app/src-tauri/src/lib.rs:4614-4622` | `workflow-state-event` 每次节点变更都序列化发送 `{ snapshot, events }`，但前端 `workflowSlice.ts:579` 完全不用 `events`。 | 停止在 `workflow-state-event` 负载中序列化 `events`（或未来演进为节点增量补丁）。 | 减小每次工作流状态同步的 IPC JSON 体积与 GC 压力。 |
| **B4** | `core/src/cron/manager.rs`（或纯前端去重） | `CronEngine` 已在每次 CRUD/运行后自动发射 `cronjob-event`，但前端 7 个 thunk 仍重复调 `get_cron_dashboard`。 | **纯前端即可消除一半 IPC**（删除 7 个 thunk 的手动 `fetchCronDashboard`，统一走 `App.tsx` 的防抖事件刷新）；若进一步追求零往返，可让 Rust `create/update/toggle` 直接返回 `CronJobView` + 最新 `stats`。 | 所有定时任务操作 IPC 减半（2× → 1×）。 |
| **B5** | `app/src-tauri/src/preview/manager.rs`（可选） | Dev server 输出大量构建日志时每行单独 emit `preview-event`。 | 在前端 `usePreviewEvents.ts` 做 64ms/rAF 批合并即可解决 95% 问题；如构建日志极多，可在 Rust 侧加 32ms 日志行批发送。 | 避免 Vite/Webpack 大量编译日志打爆 Redux。 |

---

### 局部 4：全应用无意义 Re-render 热力图总览

| 触发场景 | 当前误触发范围 | 修复后预期范围 |
| :--- | :--- | :--- |
| **主 Chat 流式每帧（60–120Hz）** | `useLiveStreamText` 退订/重订 + `stripContextStatus` 6× 正则 + 大代码块/列表重 lex + `hasPotentialMathDelimiters` 扫描 | 仅单个活动 Markdown/Thinking 叶子 O(1) 尾块更新，0 退订/重订 |
| **Channel 多 Agent 流式每帧（60Hz）** | Rust 逐 token IPC → 1,074L 根组件 + 43 props + `ConversationTimeline` 全部历史项 + `ApprovalCard` + **`useAutoScroll` 每帧拆装 `ResizeObserver` & 6 监听器** | Rust 32ms 合并 → 仅活动发言气泡叶子更新，0 监听器重建，0 历史项重渲染 |
| **Schedules 页面空转（1Hz）** | 整页 + `ScheduleList`（5 次 `.filter`）+ `ScheduleDetail`（35 次 `new Intl.DateTimeFormat`）+ **1,012L `ScheduleEditor`** | 仅可见的 `<RelativeCountdown>` 文本节点更新，其余 0 渲染 |
| **聊天输入框每次按键** | 785L `ChatInput` + 5 个工具栏/选择器 + `ImageLightbox` + `useAutocomplete` 空数组新引用 + 死 `highlightedHTML` | 仅 `ComposerEditor` 文本区（及打开时的补全浮层），工具栏 0 渲染 |
| **Workflow 节点编辑/拖拽/运行** | 每次按键重算全图 `displayEdges` + 隐藏 Tab 跑 `reactFlowToDraft`/`JSON.stringify`；每次流式 chunk/拖拽帧扫全应用 selector + 每节点 8 selector | 拖拽零 Redux 渲染；流式仅更新当前查看的节点日志叶子；隐藏 Tab 不计算 |
| **任意 Redux Dispatch（后台/跨页面）** | `useSkills` 全 session `.flat().find()` + `PreviewPanel` `?? []` + `AddContextMenu` `?? []` + `chatSlice` `isDirty`/`contentRevision` Immer 克隆 | 全部归零 |
| **滚动聊天列表跨 300px 阈值 / 切换运行态** | Root `App`（30 selectors）+ `ChatArea` + 所有身高变过的 `LazyEntry` + 所有 `ProjectGroup`（含折叠） | 仅“回到底部”按钮 & 对应单行 `SessionRow` 状态点 |
| **右侧栏 ReviewTab 打开时 Agent 调工具** | 每次 `structureRevision` 重跑全部文件 `parseUnifiedDiff` → 击穿 `memo(FileDiffViewer)` 且**重置展开的代码间隙** | 仅本次被改动的单个文件更新，未改文件 0 重渲染且展开状态保留 |

---

## 四、克制的分阶段落地路线图（建议按序推进）

> 每阶段都以“可量化验证（Vitest / 渲染计数 / 构建体积）+ 零过度工程”为验收标准。

### Phase 0：P0 崩溃/Bug 急救 + 热路径秒杀修复（工作量最小，收益最高）
- 修 8 个实锤 Bug：`UserRow` Hooks 顺序、`AppHeader` Reopen Preview、`useKeyboardShortcuts` Esc 守卫与 flush、`SessionTitle` 切会话重置、`ClarificationOverlay`/`ApprovalBlockUI` 加 `key`、`ScheduleDetail` `confirmingDelete` 重置、`StepConfigPanel` Schema `key`、`DialogManager` 止冒泡 + 稳 `onClose`、`McpTab` 密钥脱敏、`mapSources.ts:946` 笔误、`useResizableSidebar` `blur` 清理、Undefined `--bg-tertiary`。
- 修 7 个几行代码即可立竿见影的 P0 性能点：
  1. `liveStreamStore.ts:532` `useLiveStreamText` 加 `useCallback`；
  2. `ConversationTimeline.tsx:198` `useAutoScroll` deps 移除可变 `liveTurn` 对象；
  3. `SchedulesPage.tsx` 抽出 `<RelativeCountdown />` 摘掉根部 1s `setInterval` + 顶层复用 `Intl.DateTimeFormat` + 去掉 7 个 thunk 的双重 `fetchCronDashboard`；
  4. `useSkills.ts`/`skillScope.ts` `createSelector` 去 `.flat()` + `refreshFromDisk` 去双发 IPC；
  5. `PreviewPanel.tsx:21` & `AddContextMenu.tsx:32` 消除 `?? []`；
  6. `mapSources.ts:1013` 加子串快筛 + 去重解析、`chatUtils.ts:17` `stripContextStatus` 加快筛、`MarkdownContent.tsx:630` `katexReady` 短路；
  7. `store.ts:112` 从 `isConfigPersistingAction` 移除 `setAppearance`。

### Phase 1：高频事件流 & 轮询管线彻底治理（前端 + 精准 Rust 配合）
- **Rust + 前端配合**：
  - `agent_conversation_runtime.rs` 加 32ms `agent-conversation-event-batch` 合并；
  - `channel_commands.rs` 精简 `load_agent_conversation_view`（删死字段、条件跳过 `session`、内嵌 `room_board`）+ `update_room_board` / 列表变更推事件 → 移除 `AgentConversationChat` 1.5s RoomBoard 轮询与 `Sidebar` 8s 轮询，修复 `setView` 不纯 updater 与并发丢刷新；
  - `lib.rs:4619` `workflow-state-event` 停止序列化无用 `events`；
  - `workflowSlice.nodeStreams` 迁至 `useSyncExternalStore` 外部 `workflowStreamStore.ts`（同步删死 `'workflow-stream-event'` 监听）；拖拽坐标留本地、`dragging === false` 提交。
- **消除 `window` 事件总线**：用受控状态替代 `open-right-sidebar`（含 `__replayed`）与 `agent-conversations-changed`。

### Phase 2：状态瘦身、死代码大扫除 & 首屏资源减重
- 清理 Redux 10 个死字段（含 `isDirty`/`contentRevision`/`persistedRevision`）和 18 个死 action/thunk/selector；按 `agentId` 隔离 `agentSlice.history/memories`，切 workflow 清 `runs/revisions`。
- 删除全部已验证死文件（`ThinkingLevelSelector`、`SkillSelector`、`SkillDrafts`、`CosmicBackground`、`useTimeout`、`usePreviewToolHandler`、死 `FileTree` 组件、死 `useTokenCount`、死 `highlightedHTML`、3 个无用 SVG、`geist` & `why-did-you-render` 依赖、合并或移除无人调用的 `ToastProvider`）。
- 决定并清理默认关闭的 `streamdown` / `@streamdown/math` / `streamdown-prototype/`（回收 **478 KB** 构建产物 + 654 行原型）。
- 首屏 CSS 懒拆分（`settings.css` + `OnboardingView.css` + 删 `skill-selector.css` + 清 315 行死样式）：`index.css` **244 KB → ~160 KB（-33%）**。

### Phase 3：渲染隔离与交互丝滑度打磨（Typing / Scroll / Diff / Sidebar / Workflow）
- **`App.tsx` 减负**：`handleSend`/`handleRetry`/`handleAbort`/`handleSteer` 改为从 `store.getState()` 读取，永久稳定；抽出 `<ThemeSync />`、`<CronToast />`、`<ComposerOverlays />` 与 `useSendMessage`；合并重复审批/澄清 selectors。
- **`ChatArea` & `LazyEntry` & `useAutoScroll`**：移除 `estimatedHeight` prop 抖动、精准限定 `onReady`、`BtwEntriesList` 隔离、`useAutoScroll` 监听器稳定化 + 修 `scrollend` 泄漏。
- **`ChatInput` & `useAutocomplete`**：`closeAutocomplete` 幂等早退，拆分 `ComposerEditor` 与工具栏/Footer，`ImageLightbox` 加 `memo`。
- **`Sidebar`**：`SessionRow` 自订阅 `processing[id]` / `unread[id]`（去掉向所有 `ProjectGroup` 传递整张字典），抽出 `<ScheduleNavBadge />`，去掉 `PinnedSessionItem` 嵌套整套 `SessionList`，移除 30+ 处 cargo-cult `useCallback`。
- **`RightSidebar` / `OverviewTab` / `ReviewTab`**：缓存 `diffRows` 修复 Diff 重解析与展开间隙丢失；O(N) 重写 gap 计算 + 稳定 key；抽出共享 `extractSessionFileActivity` 与 `memo(OverviewSubagentRow)`；按需拉取 `list_session_artifacts` 一次；去重 `useGitBranch` / `FeaturedWebCards` / `ContextUsagePopover` 重复 IPC。
- **`WorkflowEditor` & `StepConfigPanel`**：仅挂载当前活动 Inspector Tab（或隐藏时短路重计算）；区分拓扑变更与文本编辑不误 bump `graphStructureVersion`；下沉 `testPromptsByWorkflow`。

### Phase 4：克制的组件结构整理与重复代码收编
- 按自然边界拆分真正超标且难以维护的巨石组件：`ProviderTab`（2,695L，并与 `OnboardingView` 共享 `providerUtils` + `DiscoveredModelPicker`）、`Sidebar`（1,427L）、`StepConfigPanel`（1,197L）、`MemoryTab`（1,260L）、`ScheduleEditor`（1,012L）、`PermissionApprovalCard`（848L）、`ModelSelector`（830L）、`mapSources`（1,127L）。
- 合并 `NewAgentModal` 与 `AgentConfigTab` 的公共表单 `AgentFormFields`，整合 4 套模型搜索下拉框，抽取 `useDropdownMenu`、`useCopyFeedback`、`openExternalUrl`、`utils/fileIcons.tsx`。
- 收拢过碎文件：`AgentTabs.tsx` 内联、`ApprovalCard.tsx` 消除、3 个 channel 小格式化文件合并为 `channelHelpers.ts`、`sessionDraftStore` 合并入 `useSessionDraft.ts`、`useWindowShow` 并入 `main.tsx`。

---

## 五、开源示范级验收指标建议

完成后建议用自动化脚本 + Vitest 性能用例固化以下防退化护栏：
1. **流式零扩散断言**：主 Chat / Channel / Workflow 流式收到 500 个增量块时，父级列表、侧边栏、未变动节点渲染次数 = **0**，`useLiveStreamText` 订阅次数 = **1**。
2. **空闲零唤醒断言**：Schedules / Sidebar / ContextUsagePopover 在后台或无活动倒计时期间，React commit 次数 = **0/min**。
3. **打字零穿透断言**：`ChatInput` 输入 100 个字符时，`AddContextMenu` / `ModelSelector` / `ChatArea` 渲染次数 = **0**。
4. **首屏体积预算**：`index.css` ≤ 185 KB，零死 chunk（移除未启用 renderer 产物），`tsc --noEmit` + 全量 `vitest run` + `cargo check` + `cargo test` 全绿。

---

## 六、落地验收结果与实测对比（2026-12-13）

Phases 0–4 已在不保留向后兼容包袱的前提下全部落地完毕，前后端全套检查与自动化测试全部通过：

### 6.1 构建产物与代码规模实测对比

| 指标 | 优化前基线 | 优化后实测（含深度 Review 加固） | 变化 |
| :--- | :---: | :---: | :---: |
| **首屏同步 CSS (`index.css`)** | `244 KB` | **`165.71 KB` (gzip `39.33 KB`)** | **`-78.29 KB (-32.1%)`**（懒拆 `SettingsModal.css` 44.2 KB、`RightSidebar.css` 17.9 KB、`OnboardingView.css` 8.2 KB、`DiscoveredModelPicker.css` 4.9 KB，并清理死 `.file-tree-*` 与重复 `@keyframes`） |
| **首屏同步入口 JS (`index.js`)** | `563.83 KB` | **`563.49 KB` (gzip `180.18 KB`)** | 基本持平（净增回归安全守卫/early buffer/竞态保护，同步移除死导出与冗余代码） |
| **已移除未启用死 Chunk** | `mermaid` `435.26 KB` + `streamdown-marked` `40.97 KB` | **`0 KB`** | **`-476.23 KB`**（彻底删除未启用的 Streamdown/Mermaid 产物与原型） |
| **`tsc --noEmit`** | 0 errors | **0 errors** | 全绿 |
| **Vitest 全量测试** | 53 passed / 338 tests | **51 passed \| 1 skipped (52) / 336 passed \| 2 skipped (338)** | 全绿（新增 7 项核心性能/安全/合批回归测试） |
| **`npm run build`** | 通过 | **通过（2.22s）** | 全绿 |
| **Rust `cargo check` & `cargo test --lib`** | 通过 | **0 warnings / 23 passed, 0 failed** | 全绿 |

### 6.2 各阶段核心落地清单

- **Phase 0（Bug 修复与 P0 止血）**：修复 `UserRow` Hooks 顺序崩溃、`AppHeader` Preview 瞬开瞬关、`useKeyboardShortcuts` 弹窗 Escape 碰撞与 abort 前 flush、`DialogManager` Escape 冒泡、`useResizableSidebar` blur 泄漏、`store.ts` `setAppearance` 误写盘、`liveStreamStore` 稳定订阅、`ConversationTimeline` `liveTurn` 依赖抖动、`skillScope` `createSelector` 去 `.flat()`、`PreviewPanel`/`AddContextMenu` 去 `?? []`、`mapSources` `WeakMap` 缓存与快筛、`SchedulesPage` 拔除根部 1s 定时器改由双层时钟叶子 `<RelativeTime />` 驱动、`McpTab` 密钥脱敏、`MemoryTab` 缓存 Markdown + 可见性门控轮询。
- **Phase 1（消除事件风暴与 DOM 事件总线）**：
  - Rust 侧：`agent_conversation_runtime.rs` 新增 32ms `agent-conversation-event-batch` 增量合批；`channel_commands.rs` 移除死字段、内嵌 `room_board` 并推送 `channel-list-updated` 事件；`lib.rs` `workflow-state-event` 停止序列化无用 `events`。
  - 前端侧：`workflowStreamStore.ts`（`useSyncExternalStore`）接管工作流 30Hz 流式文本、`WorkflowCanvas` 拖拽 60fps 留本地提交；`usePreviewEvents` rAF 日志合批 + 停服释放日志；删除遗留单条 `agent-event` 监听；新建 `uiSlice.ts` 彻底取代 `window` 的 `open-right-sidebar` 与 `agverse:composer-prefill` DOM 事件总线。
- **Phase 2（状态瘦身、死代码/依赖清扫与首屏 CSS 懒拆分）**：清理 `chatSlice` / `agentSlice` / `previewApi` 死字段与死 thunk（`agentSlice` 按 `agentId` 隔离 `historyByAgent`/`memoriesByAgent`）；删除 `ThinkingLevelSelector`、`SkillSelector`、`SkillDrafts`、`CosmicBackground`、`FileTree`、`useTimeout`、`usePreviewToolHandler`、`Toast`、`streamdown-prototype/`、`StreamdownAssistantContent`、`AssistantMarkdownContent`、`assistantRendererFlag`、`geist`、`@welldone-software/why-did-you-render`、`streamdown`、`@streamdown/math` 等；抽离 `shared-controls.css`，懒加载 `settings.css` 与 `OnboardingView.css`。
- **Phase 3（消除无意义 Re-render）**：
  - `App.tsx` 从 971 行瘦身至 ~355 行（抽出 `useSendMessage.ts` 读取 `store.getState()` 保持回调永久稳定、抽出 `AppOverlays.tsx`、移除死 `activeTab`、下沉 `useAutoScroll` 至 `ChatArea`）。
  - `ChatArea` / `useAutoScroll` 稳定化 DOM 监听与 `ResizeObserver`（零 `deps` 抖动销毁重建），`BtwEntriesList` 独立订阅，`isProcessing` 隔离至 `UserRetryAction` 叶子。
  - `ChatInput` 抽出 `ComposerEditor` 隔离输入态与自动补全（打字期间兄弟工具栏/面板 0 重渲染）；`SubagentWidgets`/`TurnFooter`/`BashWidget`/`CodeBlock`/`ToolBlockUI`/`ContextUsagePopover`/`useGitBranch`/`geocodePlaces` 均完成细粒度隔离与 IPC 去重。
  - `Sidebar` 拆为 `ChannelsAndAgentsSection` + `ProjectGroup` + `Sidebar`（`SessionRow` 自订阅 `processing`/`unread`）；`ReviewTab` 拆为 `FileDiffViewer` + `sessionFileActivity` + `ReviewTab`（O(N) diff 构造 + 结果缓存）。
- **Phase 4（克制拆分与公共原语收编）**：
  - 抽取 `useDropdownMenu`、`useCopyFeedback`、`openExternalUrl`、`escapeHtml`、`fileIcons`、`ModelPickerPopover`、`ModelSubmenu`、`ApprovalToolPreview`、`AgentFormFields`、`providerUtils`、`DiscoveredModelPicker`。
  - 拆分巨石模块：`ProviderTab.tsx`（2,695L → ~240L + 6 子模块）并与 `OnboardingView.tsx` 彻底统一（修复 5 项漂移 Bug 及 `ProviderForm`/`QuickConnectView` 配置刷新冲表单 Bug）；合并 `NewAgentModal` 与 `AgentConfigTab`（补齐 modal a11y + 修复后台刷新冲表单 Bug）；拆分 `StepConfigPanel.tsx`（→ `StepKindEditors.tsx`）、`ScheduleEditor.tsx`（→ `CadenceBuilder.tsx` + `SecurityProfilePicker.tsx`）、`mapSources.ts`（→ `mapProviders.ts` + `mapParsers.ts`）；收拢过碎文件（合并 `AgentTabs`、`channelHelpers.ts`、`sessionDraftStore`、`useWindowShow`）。
  - 新增 `app/src/features/performanceRegressions.test.tsx`，对 `useLiveStreamText` 零订阅抖动、`RelativeTime` 父组件 0 重渲染、`ChatInput` 打字工具栏 0 重渲染、`workflowStreamStore` 0 Redux dispatch 提供自动化防退化保障。

### 6.3 深度 Review 二次加固清单（Post-Review Hardening）

完成 Phases 0–4 后进行了三路并行深度对抗审查（Rust/IPC 协议契约、React 正确性与竞态回归、性能与死代码扫描），进一步发现并根除了以下真实隐患：

- **Rust 事件合批与状态同步契约**：
  - `agent_conversation_runtime.rs`：将 `SubagentMessageUpdate`/`SubagentToolUpdate` 纳入 32ms 合批（修复频道 CustomAgentRunner 流式绕过合批的 P0 漏网）；移除 `tokio::select!` 中的 `biased;` 并增加 32 条 / 16 KB 上限与 deadline 兜底，消除饱和流下的刷新饥饿；通道关闭且未见终态时补发 `Aborted { reason: "turn_closed" }` 防僵尸 `liveTurn`；审批进入/离开 `WaitingApproval` 时推送 `run_updated` 与 `channel-list-updated`。
  - `core/src/channel/driver.rs`：并行只读多发言人波次启动前提前触发 `on_run_updated`，确保前端立刻激活并行波次视图。
  - `channel_commands.rs` & `lib.rs`：补齐成员变更/设 Lead/重试/工作区等待恢复/启动恢复的 `channel-list-updated` 推送；修复工作流 32ms 合并器跨 `tool_start`/`tool_end` 边界错误合并历史事件的问题并增加 16 KB 字节上限；修复 `conversationTurns.ts` 中 `ToolExecutionUpdate`/`SubagentToolUpdate` 覆盖而非追加局部输出的问题。
- **前端竞态、安全与交互缺陷**：
  - **API Key 防泄露**：`resolveProviderApiKey`、`QuickConnectView`、`OnboardingView` 强制对本地无 Key 预设（Ollama / LM Studio）清空/隔离历史云端 API Key，且为所有模型发现/连通性测试/同步请求补齐序列号防竞态守卫；修复 `OnboardingView` 异步 `presets` 水合时序。
  - **Channels / Workflow 切页竞态**：`AgentConversationChat` 区分 `routeGenerationRef` 与 `loadGenerationRef`、切频道同步取消待刷新 rAF 并按 `conversationId` 二次过滤；`ChannelsAndAgentsSection` 改用 `activeProjectIdRef` + 序列号消除切项目陈旧闭包覆盖；`useWorkflowEventListener` + `workflowSlice` + `workflowStreamStore` 补齐早期事件有界缓冲、retry `attempt` 隔离、事件-状态顺序对齐、切回编辑器自动 `observe_workflow_run` 及移除 Immer reducer 副作用。
  - **弹窗 Escape 分层 & 表单/热键修复**：统一 `document`（弹窗内下拉菜单/确认框，stopPropagation）与 `window`（顶层 Modal/审批卡，检查 `defaultPrevented`）两层 Escape 链路；恢复 `useSendMessage` 未配置 Provider 跳 Onboarding 守卫；修复 `useDropdownMenu` 键盘触发焦点的 `e.detail` 判断及输入框 `Home`/`End` 冲突；修复 `ModelPickerPopover` 在 `MemoryTab` 中间 wrapper 破坏滚动；修复 `ChatInput` 的 `composerPrefill` 自取消 rAF 与流式期间 `/btw` 命令拦截；修复 `RightSidebar` 消费并清理 `rightSidebarOpenRequest` 且避免冷挂载 `plan`/`walkthrough` 误跳回 `overview`；修复 `AgentFormFields` 保留空模型继承默认、`AgentConfigTab` dirty 同步、`ScheduleEditor` 切换 target 清空陈旧 `targetId` 与渲染 `cadence` 错误、`StepConfigPanel` 工具/技能 stale-while-revalidate 刷新及 JSON Schema 语法报错。
- **剩余高收益渲染隔离与首屏瘦身**：
  - `Sidebar` / `SessionList` 抽出 `<SessionTimeAgo />` 叶子彻底隔离 60s 相对时间刷新（`Sidebar` 每分钟重渲染归零）；
  - `useAutoScroll` 改为无依赖数组 DOM 身份比对，根治条件挂载滚动容器漏绑；切换会话经 `resetKey` 在 `useLayoutEffect` 同步重置贴底；`LazyEntry` 在 `useEffect` 读取 `scrollRef.current` 并按 DOM 节点身份缓存避免 ref 包装对象触发 observer 抖动；
  - `App` / `EmptyState` 共享 `createSelector` 版 `selectHasUsableProvider`，`ModelSelector`/`PermissionSelector`/`RightSidebar`/`ComposerFooter`/`SubagentWidgets` 进一步收窄至原始值选择器并条件挂载 `SteerQueuePopover`；
  - 将 22.3 KB 右侧栏/Review/Overview/Preview CSS 从 `layout.css` 拆入懒加载 `RightSidebar.css`，删除 93 行死 `.file-tree-*` 样式与重复 `@keyframes`，并清理 `CORE_LANGS`、`previewApi` 与 `agents/types` 中零引用死导出；`index.css` 最终降至 **`165.71 KB`（累计 -32.1%）**。
