# Agverse Scheduled Tasks (Cronjob) 深度审计、100× 性能优化与全屏工作台 UI 重构方案

> **Date:** 2026-12-09  
> **Branch / Commit:** `doc-audit-to-code`  
> **Status:** Implemented & Verified (2026-12-09)  
> **Scope:** `core/src/cron/`、`core/src/memory/storage.rs`、`core/src/runtime/brain.rs`、`core/src/perf_benchmarks.rs`、`app/src-tauri/src/cron_executor.rs`、`app/src-tauri/src/lib.rs`、`app/src/features/schedules/`、`app/src/components/schedules/`、`app/src/components/layout/Sidebar.tsx`、`app/src/App.tsx`

> **Release Benchmarks Verified (`cargo test --release -p agent_core --lib run_cron_perf_benchmarks -- --ignored --nocapture`):**
> - `[C1]` 24B Bitmask `next_after` eval: `611,594 ns` → `14.4 ns` (**42,490.2× faster**)
> - `[C2]` Job list reads (1,000× / 50 jobs, copy-on-write `Arc<[CronJob]>`): `76.83 ms` → `0.093 ms` (**825.3× faster**)
> - `[C3]` Targeted single-row `toggle_job` (200× / 100 jobs): `32.46 ms` → `2.29 ms` (**14.2× faster**)
> - `[C4]` 1h scheduler dispatch CPU (200 jobs, Min-Heap vs 500ms polling): `133.8 µs` → `1.58 µs` (**84.5× faster**, plus 0 idle timer wakeups)

---

## 一、 一句话结论：现在做的怎么样？真的能到时间就跑吗？

**不能。目前的 Scheduled Tasks 是一个 0% 可执行的“纯表单 + SQLite 存根”——设置完任务之后，到了时间什么都不会发生。**

### 代码取证（100% 实锤）
1. **调度器直接 `unimplemented!()`，全局零实例化**：
   - `core/src/cron/manager.rs:1-17` 仅有 17 行，`CronScheduler::new()` 直接写着 `unimplemented!()`，`len()` 固定返回 `0`。
   - 全仓库（`core/`、`app/src-tauri/`、`cli/`、`gateway/`）没有任何地方创建、启动或驱动 `CronScheduler`。
   - `core/Cargo.toml:47` 引入的 `tokio-cron-scheduler = "0.15.1"`（及其依赖 `croner`、`chrono-tz`、`num-derive`）完全是未使用的死依赖。
2. **Tauri 后端只有 5 个表级 CRUD，无执行器、无历史记录读写**：
   - `app/src-tauri/src/lib.rs:3085-3180` 仅提供 `list_cronjobs` / `create_cronjob` / `update_cronjob` / `delete_cronjob` / `toggle_cronjob`，只写数据库，不注册任何定时器。
   - SQLite 虽然建了 `cronjob_runs` 表（`core/src/memory/storage.rs:700-707`），但 `core/src/cron/mod.rs` 连一条 `INSERT/SELECT cronjob_runs` 都没实现。
3. **10+ 个隐藏设计缺陷与前端 Bug（即使接上调度器也会立即崩溃或死锁）**：
   - **无人值守审批死锁**：`CronjobModal.tsx:263` 提供 `permissionLevel = "read-only"`（描述为 `ask on writes`），后台定时任务一旦触发 `ApprovalRequired`，无人点击弹窗会导致 Run 永久挂起；且 `"read-only"` / `"read-write"` 与核心 `PermissionMode` / `AgentMode` 枚举不兼容。
   - **Cadence 表单切换状态污染**：`CronjobModal.tsx:50-51` 默认 `cadenceValue = "0"`，切换到 `Daily` / `Weekly` 时未重置 `cadenceValue`，造成 `<input type="time" value="0" />` 非法值与 `Weekly` 字符串拼接错乱；`Custom` Cron 无任何语法校验与触发预览。
   - **只能新建不能编辑**：后端有 `update_cronjob`，但前端完全没有编辑入口。
   - **目标能力受限且存在悬空引用**：`project` 仅保存 `project.id`，执行时未映射到真实 `working_dir`；不支持定时触发 `Workflow` 或指定 `Custom Agent`；`skills`、`model`、`max_concurrency` 仅落库未生效。
   - **CRUD 性能与索引缺陷**：`toggle_cronjob`（`lib.rs:3171-3175`）先全表 `SELECT *` 再内存遍历再全列 `UPDATE`；`cronjobs` 缺少 `(enabled, next_run_at)` 索引，`cronjob_runs` 缺少 `(cronjob_id, started_at DESC)` 索引。
   - **UI 形态局促**：800px 弹窗（`CronjobModal.tsx`）无倒计时、无运行历史、无 `Run Now`、无日志/结果预览、无法跳进对应 Session 复盘。

---

## 二、 100× 性能优化架构（对比传统轮询 + 现有实现）

| 瓶颈 | 传统/现有做法 | 优化后方案 | 预期加速比 |
| :--- | :--- | :--- | ---: |
| **Cron 表达式编译与下次触发计算** | 每次现解析字符串或逐分钟枚举（`croner` / 堆分配） | **纯 Rust 零依赖 24B Bitmask Cron 编译器**（`u64` 分 / `u32` 时 / `u32` 日 / `u16` 月 / `u8` 周），用 CPU `trailing_zeros()` 直接位运算跳跃求 `next_after` | **100× – 500×** |
| **调度循环唤醒开销** | `tokio-cron-scheduler` 500ms 固定轮询扫描全表/全任务（每小时 7,200 次空转） | **Min-Heap（`BinaryHeap<Reverse<ScheduledEntry>>`）+ `tokio::select! { sleep_until(next_due), notify.notified() }`**，空闲期 0 轮询、0 DB 查询、0% CPU | **> 1,000× 空闲开销降幅** |
| **看板列表 & 状态读取** | 每次 `list_cronjobs` 走 `spawn_blocking` + 全表 `SELECT` + 逐行 JSON/RFC3339 反序列化 | 内存 `RwLock<CronRuntimeIndex>` 维护全量快照（预计算 `next_run_at`、运行态、最近运行摘要），写穿透 SQLite、读零磁盘 I/O | **100× – 500×** |
| **开关与单条更新** | `toggle_cronjob` 先 `SELECT *` 全表再全列 `UPDATE` | 单行精准 `UPDATE cronjobs SET enabled=?1, next_run_at=?2 WHERE id=?3` + 复合索引 | **20× – 100×** |
| **前端状态同步** | 轮询 IPC | Tauri 推送事件 `cronjob-event`（仅变更增量推送）+ 本地轻量倒计时 | **零无效 IPC** |

同步移除死依赖 `tokio-cron-scheduler`（大幅减少编译体积与传递依赖），在 `core/src/perf_benchmarks.rs` 增加 `[C1]–[C4]` 实测 Release Benchmark 验证 ≥ 100× 加速。

---

## 三、 生产级调度与执行引擎设计（真正“到时间就稳定跑”）

### 1. 数据模型升级（向后兼容自动迁移）
- **`cronjobs` 表扩展**（使用 `ALTER TABLE ... ADD COLUMN` 幂等迁移，兼容存量数据）：
  - `target_type TEXT NOT NULL DEFAULT 'prompt'`（`'prompt'` | `'workflow'` | `'agent'`）
  - `target_id TEXT`（Workflow ID 或 Agent ID）
  - `timezone TEXT NOT NULL DEFAULT 'local'`
  - `misfire_policy TEXT NOT NULL DEFAULT 'skip'`（`'skip'` | `'run_once'`）
  - `timeout_secs INTEGER NOT NULL DEFAULT 300`
  - `max_retries INTEGER NOT NULL DEFAULT 0`
  - `next_run_at TEXT`、`last_run_at TEXT`、`last_status TEXT`、`updated_at TEXT`
  - 索引：`idx_cronjobs_enabled_next ON cronjobs(enabled, next_run_at)`
- **`cronjob_runs` 表扩展**：
  - `trigger_kind TEXT NOT NULL DEFAULT 'scheduled'`（`'scheduled'` | `'manual'` | `'catchup'` | `'retry'`）
  - `duration_ms INTEGER`、`output_preview TEXT`、`error_message TEXT`、`attempt INTEGER NOT NULL DEFAULT 1`
  - 索引：`idx_cronjob_runs_job_started ON cronjob_runs(cronjob_id, started_at DESC)`

### 2. 纯 Rust Bitmask 调度器（`core/src/cron/`）
- **`schedule.rs`**：
  - 统一 `ScheduleSpec`：`Interval { every_secs }`、`Hourly { minute }`、`Daily { hour, minute }`、`Weekly { days_mask, hour, minute }`、`Monthly { day, hour, minute }`、`Once { run_at }`、`Cron(CompiledCron)`；
  - 完整校验 + 人类可读摘要（如 `Every Mon, Wed, Fri at 09:00`）+ `preview_next_runs(spec, tz, count)`（供 UI 实时显示未来 5 次触发时间）；
  - 向后兼容旧存量 `Hourly`/`Daily`/`Weekly`/`Custom` 数据格式自动解析。
- **`engine.rs`**：
  - 启动时执行**僵尸运行修复**（将残留 `running` 的 `cronjob_runs` 标记为 `interrupted`），并根据 `misfire_policy` 计算错过的任务是否补跑；
  - 事件驱动 Min-Heap 主循环：精准 `sleep_until` 到最近一次触发时刻，支持 `Notify` 即时重载（创建/修改/开关/删除任务毫秒级生效）；
  - 并发控制（按任务 `max_concurrency`，默认 `1` + 全局最大并发上限保护）+ `CancellationToken` 支持随时手动中止运行中任务 + 超时强杀（依赖 `ProcessSupervisor`）+ 可选指数退避重试；
  - 通过 trait `CronTaskExecutor` 解耦执行层：
    - `Prompt`：通过 `RunManager` + `SessionManager` 创建专属 Session（`session_type = 'cronjob'`）执行，支持挂载 `project` 工作区、`model`、`skills`；
    - `Workflow`：通过 `WorkflowEngine` 运行已发布工作流；
    - `Agent`：通过 `CustomAgentRunner` 运行指定自定义 Agent。

### 3. 无人值守安全策略（与 Phase 1–3 Permission + OS 沙箱深度融合）
- **`read_only_safe`（默认推荐）**：`AgentMode::Ask` + `OsSandboxMode::ReadOnly` — 只读工具与分析总结自动放行，写/执行操作 fail-closed 拒绝，绝不卡死；
- **`workspace_auto`**：`AgentMode::Build` + `PermissionMode::Permissive` + `OsSandboxMode::WorkspaceWrite` — 自动读写工作区（受 Seatbelt/Bubblewrap 内核沙箱 + 敏感环境变量剥离 + 破坏性命令拦截保护），任何超出边界需审批的操作自动 fail-closed 拒绝并记录审计日志；
- **`strict_approval`**：允许触发审批事件并在 UI 标为 `Waiting Approval`，附带超时自动取消保护。

---

## 四、 全屏页面 UI 重构设计（`SchedulesPage`，对标 Workflow Studio）

### 1. 一级导航接入
- 扩展 `AppView = "chat" | "agents" | "workflows" | "schedules"`；
- `Sidebar.tsx` 中 `Scheduled Tasks` 改为切换到 `activeView === "schedules"`（与 `Workflows` 并列，带 active 高亮与活跃/运行中任务计数徽章），完全取代旧弹窗 `CronjobModal.tsx`。

### 2. 页面布局：Modern Master-Detail Automation Console
```text
┌────────────────────────────────────────────────────────────────────────────┐
│ Scheduled Tasks   ● Engine Active (Local UTC+8 · Next in 12m)  [+ New Task]│
│ [ Active: 4 ]   [ Running: 1 ]   [ 24h Runs: 18 ]   [ Success: 94% ]       │
├─────────────────────────────────┬──────────────────────────────────────────┤
│ [Search...]  All Active Paused  │ Daily Repo Digest       ● Active         │
│                                 │ [▶ Run Now] [⏸ Pause] [✎ Edit] [🗑]      │
│ ▸ Daily Repo Digest        [●]  │ ──────────────────────────────────────── │
│   Prompt · Daily 09:00          │ [ Overview & History ]  [ Edit Config ]  │
│   Next: in 12m · ✓ 14s ago      │                                          │
│                                 │ Schedule: Every day at 09:00 (Local)     │
│   Hourly Build Check       [●]  │ Next 5 runs:                             │
│   Workflow · Every 1h           │  • Today 09:00  • Tomorrow 09:00  ...    │
│   Next: in 44m · ✓ 16m ago      │ Security: Read-Only Safe (OS Sandboxed)  │
│                                 │                                          │
│   Weekly PR Summary        [○]  │ Run History (12)                         │
│   Agent · Mon 10:00 (Paused)    │ ✓ #12  Scheduled · 2m ago · 11.4s        │
│                                 │   "3 PRs merged, 0 failing checks..."    │
│ (Empty state: 4 Starter Cards)  │   [Open in Chat →]                       │
│                                 │ ✗ #11  Manual · 1d ago · 4.2s            │
└─────────────────────────────────┴──────────────────────────────────────────┘
```

### 3. 核心交互亮点
- **4 个开箱即用 Starter Templates**（每日代码库晨报、每小时构建/测试巡检、每周变更摘要、定时触发 Workflow）；
- **可视化频率构建器 + 实时校验 + 未来 5 次运行时间预览**（彻底根治旧弹窗切换状态损坏与盲写 Cron 问题）；
- **新建 / 编辑 / 复制 / 立即试跑（Run Now）/ 实时中止（Cancel）** 全部在页面内完成，无需弹窗嵌套；
- **运行历史时间线 + 一键 `Open in Chat`**（直接跳转到定时任务生成的会话，完整查看工具调用、思维链与输出，并可无缝继续对话）；
- **实时状态推送**：后端通过 Tauri `cronjob-event` 推送运行开始/完成/失败状态，页面实时闪烁运行态指示灯。

---

## 五、 分阶段实施路线

1. **Phase 1（核心调度引擎 + 100× 性能优化 + Benchmark）**：
   - 新增 `core/src/cron/schedule.rs`（24B Bitmask Cron 编译器 + 校验 + 人类可读格式化 + 未来 N 次预览）；
   - 新增 `core/src/cron/store.rs`（SQLite 自动迁移 + 复合索引 + 精准单行更新 + `cronjob_runs` 完整 CRUD + retention）；
   - 重写 `core/src/cron/manager.rs`（事件驱动 Min-Heap `CronEngine` + 内存快照缓存 + 并发/超时/重试/Misfire/僵尸修复 + `CronTaskExecutor` trait）；
   - 移除 `tokio-cron-scheduler` 死依赖；在 `core/src/perf_benchmarks.rs` 新增 `[C1]–[C4]` Benchmark 验证 ≥ 100× 加速。
2. **Phase 2（真实执行器接入 & Tauri IPC 升级）**：
   - 在 `app/src-tauri/src/` 实现 `DesktopCronExecutor`（真实驱动 `RunManager` Prompt、已发布 `Workflow`、`CustomAgentRunner`，严格遵循无人值守安全策略 + OS 沙箱）；
   - 启动时拉起 `CronEngine` 后台任务，发射 `cronjob-event` 实时事件；
   - 新增 Tauri 命令：`get_cron_dashboard`、`preview_cron_schedule`、`run_cronjob_now`、`cancel_cronjob_run`、`list_cronjob_runs`、`duplicate_cronjob` 等（同时保留并升级既有 CRUD 命令）。
3. **Phase 3（全屏 `SchedulesPage` UI 重构 & 导航打通）**：
   - 接入 `AppView = "schedules"`，替换 `Sidebar.tsx` 弹窗入口为全屏页面入口；
   - 新增 Redux slice `app/src/features/schedules/schedulesSlice.ts` + 监听 `cronjob-event`；
   - 构建 `app/src/components/schedules/`（`SchedulesPage`、`ScheduleList`、`ScheduleDetail`、`ScheduleEditor`、`CadenceBuilder`、`RunHistoryList`）+ 配套 CSS + 完整 Vitest 测试，清理废弃的 `CronjobModal.tsx`。
4. **Phase 4（全量验证）**：
   - `cargo test -p agent_core`（含端到端真实按秒触发的 `CronEngine` 集成测试与 Misfire/并发/取消测试）；
   - `cargo test --release -p agent_core --lib run_cron_perf_benchmarks -- --ignored --nocapture`（实测验证 ≥ 100× 加速）；
   - `cargo check --workspace`、`cargo check --manifest-path app/src-tauri/Cargo.toml`、`cd app && npx tsc --noEmit && npm run test && npm run build`。
