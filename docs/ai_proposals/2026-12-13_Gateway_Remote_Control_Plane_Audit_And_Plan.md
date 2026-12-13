# Agverse Gateway 现状深度审计与远端部署（gRPC + RESTful）控制面架构规划

> **Date:** 2026-12-13  
> **Branch / Commit:** `doc-audit-to-code` (`HEAD 85577f9` + working tree)  
> **Status:** Proposal / Research & Planning  
> **Scope:** `gateway/`、`core/src/paths.rs`、`core/src/runtime/`、`app/src-tauri/src/`、`cli/`

---

## 一、 一句话结论

**当前 `gateway/`（`agverse-gateway`）是一个“能跑通单测和基础 demo 的 Cursor Cloud Agents 风格 HTTP 原型”，骨架方向是对的，但离“可部署到远端服务器、替代 Desktop 通过 REST / gRPC 稳定遥控”还有显著差距：**

1. **已有不错的基础（可直接复用）**：
   - 独立 crate `gateway/`（14 个源文件、约 2,000 行，基于 `axum 0.8`，当前 `cargo test -p agverse-gateway` 零警告通过 3 个单测）。
   - `core` 已按 `ADR-0022` 收敛了核心外部接口（`RunManager`、`Envelope` 单调 `seq` + `replay_since_raw` 内存环形缓存、`ChannelDriver`、`CronEngine`、`DurableWorkflowRuntime`、`WorkspaceLeaseManager`、`LivePermissionStore`、`OsSandboxSpec`）。
   - Gateway 已实现按请求隔离 `Brain::clone_with_overrides`（并发请求不会串改全局 model/mode）、基础 Bearer/Basic Auth、基础 `host`/`git` workspace 准备与基础 `/v1/channels` CRUD。
2. **当前存在 6 类 P0 级缺陷（远端实跑会踩坑或出安全事故）**：
   - `ask_user` 远端回答 **100% 死锁**，且 SSE 把问题内容/审批参数直接丢弃；
   - SSE 流存在 **丢事件竞态窗口**、不支持 `Last-Event-ID` 断线续传、不主动在终态关流；
   - **安全裸奔**：`env.cwd` 无白名单校验（可指向 `/etc`、`/` 且直接在其下 `mkdir artifacts`）、单静态密钥且非恒定时间比较、CORS 全放开、`download` 签名 URL 是假的；
   - **无优雅退出 & 无崩溃恢复**：`SIGTERM` 不会清理子进程组（shell/REPL 变孤儿进程），重启后崩溃的 Run 永远卡在 `RUNNING`；
   - **与当前 `core`/Desktop 严重脱节**：没有接 MCP、没有启 Cron 定时任务、没有接 Workflow、没有启 ReflectionDaemon、没有接 `WorkspaceLeaseManager`、Channel 用 `NoopChannelEventSink`（零流式/零审批路由）、Artifacts 与 12-08 刚落地的统一 Session Artifacts 体系割裂；
   - **完全没有 gRPC、没有远端 CLI/Desktop 客户端接入层、没有容器/systemd 部署打包**。

---

## 二、 现有 `gateway/` 逐模块审计（代码级核实）

### 2.1 当前已暴露接口清单（22 个 HTTP 路由）

位于 `gateway/src/lib.rs:25-76`：

| 分组 | 已实现路由 | 底层对接 | 实际成熟度 |
|---|---|---|---|
| Meta | `GET /health`, `GET /v1/me`, `GET /v1/models` | `Config.models` | 仅骨架（`/v1/models` 只有 `{id}`，无能力/思考档位） |
| Agents | `POST/GET /v1/agents`, `GET/DELETE /v1/agents/{id}`, `POST .../archive`, `.../unarchive` | `AgentStore`(JSON) + `SessionManager` + `agent_registry`(只读混入) | 有身份混用 Bug（见 B6） |
| Runs | `POST/GET .../runs`, `GET .../runs/{runId}`, `GET .../stream`, `POST .../cancel`, `.../approve`, `.../answer` | `RunManager` (per-run isolated) | `answer` 必死锁、`stream` 会丢事件、审批缺参数 |
| Artifacts | `GET .../artifacts`, `.../download`, `.../content` | 仅扫描 `{workspace}/artifacts/` | 与 core 新 Artifacts 体系割裂、假过期 URL、同步读全文件进内存 |
| Channels | `GET/POST /v1/channels`, `GET /v1/channels/{id}`, `POST .../messages`, `.../stop`, `GET .../board`, `PUT .../workspace-mode` | `ChannelRoom` + `ChannelDriver` | 使用 `NoopChannelEventSink`，无流式、无审批路由 |

### 2.2 P0/P1 缺陷清单（精确到文件与行号）

| # | 严重度 | 类别 | 具体问题与根因 | 精确代码位置 |
|---|---|---|---|---|
| **B1** | **P0** | **`ask_user` 必然死锁 + 信息丢失** | 1. `answer` 只调 `rm.command(&run_id, RunCommand::Answer { ... })`，**未调 `rm.resolve_input()`**。但 `ToolOrchestrator::execute_ask_user` 在 `run_turn()` 内阻塞等待 `InputResolver` oneshot，Run 循环根本无法轮询 `cmd_rx` → **100% 死锁**；<br>2. SSE 映射 `RunEvent::InputRequested { prompt_id, .. }` 直接丢弃了 `title`/`questions`/`question`，客户端连问题和选项都看不到；<br>3. `AnswerRequest` 仅接收平铺 `answer: String`，与 `ClarificationAnswers { answers: HashMap<String, Vec<String>> }` 不对齐。 | `gateway/src/runs.rs:407-433`<br>`gateway/src/stream.rs:163-176`<br>`gateway/src/models.rs:162-165`<br>`core/src/runtime/tool_orchestrator.rs:728` |
| **B2** | **P0** | **SSE 丢事件、无法续传、审批信息残缺** | 1. `stream_run` **先 `load_run_log()` 后 `subscribe()`**，两次调用间隙发出的事件永久丢失；<br>2. 忽略 `Last-Event-ID` / `from_seq`，未接入 `core` 现成的零 I/O `replay_since_raw()` 环形缓冲，也没处理 `BroadcastStreamRecvError::Lagged` 自动补帧；<br>3. 收到 `RunCompleted`/`Cancelled`/`Failed` 后不主动结束 SSE 流；<br>4. `ApprovalRequired` 丢弃了 `tool_input`、`danger_level`、`suggested_prefix_rule`、`suggested_exact_rule`、`risk_flags`，远端用户“盲审”；<br>5. `parse_choice` 缺失 `AllowProject`、`AllowFor`、`AllowScoped`、`DenyWithFeedback(String)`。 | `gateway/src/runs.rs:338-369, 435-448`<br>`gateway/src/stream.rs:142-162`<br>`core/src/runtime/manager.rs:1348`<br>`core/src/permission/types.rs:524-546` |
| **B3** | **P0** | **远端安全漏洞** | 1. **宿主机任意目录访问**：`provision_host` 对 `env.cwd` 只检查“绝对路径且存在”，没有任何根目录白名单（`allowed_roots`），可传入 `/`、`/etc`、`~/.ssh`，还会主动在其下 `create_dir_all("artifacts")`；<br>2. **认证薄弱**：仅支持单个全局 `AGVERSE_API_KEY`，用普通 `!=` 比较（非恒定时间），无多 Key / Scope / RBAC / 限流；<br>3. **CORS 裸奔**：硬编码 `CorsLayer::permissive()`；<br>4. **假过期下载链接**：`download_artifact` 返回 `expires_at = +15m`，但 URL 不含任何 HMAC 签名或过期校验，本质只是带主 API Key 访问 `/content`。 | `gateway/src/workspace.rs:40-73`<br>`gateway/src/auth.rs:42`<br>`gateway/src/lib.rs:74`<br>`gateway/src/artifacts.rs:89-101` |
| **B4** | **P0** | **无优雅退出、僵尸状态与资源泄漏** | 1. `main.rs:62` 直接 `axum::serve`，无 `SIGTERM`/`SIGINT` 优雅退出；停服/容器重启时不会对所有活跃 `run_managers` 调 `shutdown_all()`，导致 shell/REPL 子进程组泄漏；<br>2. 启动时缺少类似 Desktop (`app/src-tauri/src/lib.rs:4255-4287`) 的僵尸修复：崩溃时正在跑的 `AgentRecord.runs[id].status = "RUNNING"` 永远停在 `RUNNING`；<br>3. `delete_agent` 不清理 git clone 目录 `~/.agverse/gateway/workspaces/<agentId>`（磁盘持续泄漏）；<br>4. `spawn_run_watcher` 每 400ms 轮询一次 `run_state()`，而非事件驱动监听终态。 | `gateway/src/main.rs:62`<br>`gateway/src/agents.rs:253-281`<br>`gateway/src/runs.rs:147-208` |
| **B5** | **P1** | **核心运行时能力大量未接线** | 1. 未挂 `WorkspaceLeaseManager` 到 `RunManager`（同一目录并发写会互相踩坏）；<br>2. 未调 `run_manager.set_config_path(loaded_path)`（自定义 `AGVERSE_CONFIG` 时持久化权限规则写错位置）；<br>3. 未初始化 `McpClientManager`（远端 Agent **0 个 MCP 工具**）；<br>4. 未启动 `CronEngine`、`DurableWorkflowRuntime`、`ReflectionDaemon`、`AgentInboxDispatcher`；<br>5. `ChannelDriver` 绑定 `NoopChannelEventSink`（Channel 无实时流、遇到需审批工具时无审批通道）；<br>6. `gateway/Cargo.toml:12` 使用 `default-features = false` 禁用了 `embeddings`（无向量记忆检索），且未触发 BM25/HNSW 后台构建。 | `gateway/src/main.rs:36-58`<br>`gateway/src/state.rs:36, 144`<br>`gateway/Cargo.toml:12` |
| **B6** | **P1** | **领域模型混乱、存储与 I/O 隐患** | 1. **资源身份混用**：`GET /v1/agents` 把 `agent_registry`（自定义 Agent 模板）混进了 `AgentStore`（执行会话），`GET /v1/agents/{reg_id}` 返回 200，但 `POST /v1/agents/{reg_id}/runs` 直接 **404**；<br>2. **Artifacts 体系割裂**：`artifacts.rs` 只扫 `{workspace}/artifacts/`，看不到 `core` 重定向到 `~/.agverse/sessions/<sid>/artifacts/` 的 `plan.md`/`walkthrough.md`/`task.md` 及 `session_artifacts` 表；<br>3. **阻塞异步线程 & OOM 风险**：`AgentStore` 在全局 `parking_lot::Mutex` 内做同步 `std::fs` 读写且每次整文件覆写无界 `runs` map；`artifact_content` 同步 `std::fs::read` 整文件读入内存；<br>4. **静默丢弃字段**：`PromptInput.images`、`ModelRef.params`、`RepoInput.pr_url` 解析后被直接忽略；<br>5. **容器路径硬编码**：`core/src/paths.rs:4` 硬编码 `dirs::home_dir().join(".agverse")`，无 `AGVERSE_HOME` / `AGVERSE_DATA_DIR` 环境变量支持。 | `gateway/src/agents.rs:155-221`<br>`gateway/src/runs.rs:216-219`<br>`gateway/src/artifacts.rs:29, 120`<br>`gateway/src/store.rs:112-209`<br>`gateway/src/models.rs:12, 20, 30`<br>`core/src/paths.rs:4-8` |

---

## 三、 Desktop vs Gateway 能力全景对照表

`app/src-tauri` 当前暴露了约 **115 个 Tauri Command**，覆盖完整产品能力；而 `gateway` 仅覆盖其中一小部分：

| 能力域 | Desktop (`app/src-tauri`) | Gateway 现状 | 远端部署优先级 |
|---|---|---|---|
| 单 Agent Run 生命周期 | Start / Cancel / Pause / Resume / Steer / CancelSteer / FollowUp / `/btw` | Start / Cancel（缺 Pause / Resume / Steer / FollowUp / `/btw`） | **P0** |
| 人机交互（审批/澄清） | 完整 Approval（含风险标记、Diff、DenyWithFeedback、Project/Session/Persistent 作用域）+ 结构化 `ask_user` | Approval 缺参数与选项；`ask_user` **死锁**且无题面；缺无人值守策略 | **P0** |
| 事件流与断线恢复 | 内存环形缓冲 `replay_since_raw` + Tauri Event | SSE 有丢事件窗口、无 `Last-Event-ID`、事件被有损裁剪 | **P0** |
| 会话与历史管理 | Session CRUD、完整 Messages/Prompts 读取、Rename/Pin、Rewind/Retry、Context Usage、Manual Compact、Plans/Todos/Goal | 仅创建/归档/删除，**无法读取历史消息**、无 Compact/Usage/Plans | **P0** |
| 工作区隔离与代码审查 | Direct / Isolated (`git_worktree` / `cow_clone`)、Changes Diff、`apply_back`、文件树/读文件/Git 分支 | 仅 `host` cwd 与浅 `git clone`；无 Diff、无 Worktree 隔离与 Apply Back | **P1** |
| Artifacts 与多模态附件 | 统一 `SessionManager::list_artifacts` + `resolve_session_file_path` + 图片附件存储 | 仅 `{workspace}/artifacts/`；图片附件静默忽略 | **P1** |
| 定时任务（Cron） | 完整 `CronEngine` + Dashboard + 立即触发/取消/运行历史 | **完全缺失**（而远端 24×7 服务器恰恰是 Cron 最刚需场景！） | **P1** |
| Multi-Agent Channels | 完整 CRUD、实时流式、审批转发、成员管理、Import/ApplyBack、RoomBoard、Swarm/Inbox | 基础 CRUD + 发消息 + 停止 + Board；**无流式、无审批、无成员/Artifact 管理** | **P1** |
| 自定义 Agent 模板 | `AgentRegistry` 完整 CRUD、Persona Memory、历史、独立运行 | 仅混入只读 list/get，无法远程创建/编辑/运行 | **P1** |
| Durable Workflows (ADK) | Authoring、Publish、Run、Signal、Pause/Resume、Approval、双通道流式 | **完全缺失** | **P2** |
| MCP / Skills / Memory / Config / Permissions | MCP 连接与工具注入、Skills 重载、Permission 治理面板 & AuditLog、模型发现与能力查询、Config 热更新、ReflectionDaemon | **几乎全缺失**（无 MCP、无权限治理、无 Config 热更新、无 Reflection） | **P1–P2** |
| 远端客户端生态 | 仅本地 Tauri IPC（45 处直接 `invoke()`）；CLI 仅本地进程 | 仅 `curl` 文档，无 gRPC、无 OpenAPI、无 CLI `--remote` | **P2–P3** |

---

## 四、 目标架构设计：统一远端控制面（gRPC + RESTful）

### 4.1 核心原则：一套引擎、两套协议、零逻辑重复

当前最大架构债务是：`app/src-tauri/src/lib.rs`（约 4,788 行）和 `gateway/` 各自独立组装 `core` 组件，导致每当 `core` 演进（如权限 2.0、统一 Artifacts、CronEngine、WorkspaceLease），`gateway` 就掉队。

目标分层架构如下：

```text
                       ┌───────────────────────────────────────────┐
                       │              Remote Clients               │
                       │  • ageverse CLI / TUI (--remote)          │
                       │  • Desktop App (Future Remote Profile)    │
                       │  • Web Console / Mobile / Bot / CI        │
                       │  • Auto-generated SDKs (TS / Py / Go / Rs)│
                       └───────────┬───────────────────┬───────────┘
                                   │                   │
                 REST + SSE (JSON) │                   │ gRPC (HTTP/2 + Protobuf)
                  OpenAPI 3.1      │                   │ BiDi Streaming + Reflection
                                   ▼                   ▼
                    ┌──────────────────────┐ ┌──────────────────────┐
                    │   Axum HTTP Adapter  │ │  Tonic gRPC Adapter  │
                    │  /v1/* + /v1/compat  │ │  agverse.v1.*        │
                    └──────────┬───────────┘ └──────────┬───────────┘
                               └───────────┬────────────┘
                                           │  (可单端口按 content-type 多路复用，
                                           │   也支持双端口独立暴露)
                                           ▼
              ┌────────────────────────────────────────────────────────┐
              │       ControlPlaneService (Transport-Agnostic)         │
              │  • AuthN / Scoped Tokens / RBAC / Rate Limit / Audit   │
              │  • Session & Workspace Service (Jail + Worktree/Diff)  │
              │  • Run Service (Lifecycle + Steer + Approval + Replay) │
              │  • Channel / AgentDef / Workflow / Schedule Services   │
              │  • System Service (Models / Config / Perms / MCP / Mem)│
              │  • Unified EventHub (seq-ordered, lag-resyncable)      │
              └────────────────────────────┬───────────────────────────┘
                                           ▼
              ┌────────────────────────────────────────────────────────┐
              │       AgverseHost / ServerRuntime (Shared Bootstrap)   │
              │  (Desktop Tauri 与 Gateway 共用同一套无头启动/恢复/关闭) │
              │  RunManager, Brain, Storage(SQLite WAL), SessionMgr,   │
              │  ProjectMgr, WorkspaceLeaseManager, LivePermStore,     │
              │  McpClientManager, ChannelRoom, CronEngine,            │
              │  DurableWorkflowRuntime, ReflectionDaemon              │
              └────────────────────────────────────────────────────────┘
```

### 4.2 gRPC vs RESTful 的清晰分工与互补

两者共享同一套 Rust Service 层，**不是二选一，而是按场景各司其职**：

| 维度 | gRPC (`tonic` + `prost`) | RESTful + SSE (`axum` + `utoipa`) |
|---|---|---|
| **核心定位** | **“遥控协议”首选** — CLI/TUI 远程模式、Desktop 远程连接、IDE 插件、微服务/编排器调用、强类型 SDK | **“开放接入”首选** — Web 控制台、`curl`/Shell 脚本、CI/CD Webhook、飞书/Slack/Discord Bot、Cursor API 兼容 |
| **实时交互能力** | **双向流（BiDi Streaming）**：单条 HTTP/2 长连接同时下推事件流（文本/思考/工具/审批/澄清/Todo）并上行发送 `Steer`/`Approve`/`Answer`/`Pause`/`Cancel`/`Ack(seq)`，亚毫秒级延迟且带原生背压 | **HTTP POST 控制 + SSE 事件流**：浏览器 `EventSource` 原生可用（无需 Envoy grpc-web 代理），通过标准 `Last-Event-ID` 断线无损续传 |
| **大文件/附件传输** | Client/Server Streaming 分块流式上传下载，内存恒定 O(1) | Multipart 上传 + `ReaderStream` 流式下载 + HMAC 签名短链 |
| **协议契约与自发现** | `proto/agverse/v1/*.proto` + `tonic-reflection` + `tonic-health`（K8s 原生探针） | `utoipa` 自动生成 `/openapi.json`，零漂移文档与客户端生成 |
| **端口部署** | 支持与 Axum **单端口 HTTP/2 多路复用**（`content-type: application/grpc` 路由至 Tonic，其余路由至 Axum，对 Docker / Caddy / Tailscale 极其友好），也支持 `--grpc-bind` 独立端口 | 默认 `:8787`，兼容任意 HTTP 反向代理 |

### 4.3 清晰化的资源模型（解决当前 `Agent` 概念冲突）

建议将领域模型理顺为 **Agverse 原生 `/v1` 资源** + 可选 **Cursor 兼容层**：

1. **Workspace / Project (`/v1/projects`, `ProjectService`)**
   - 远端托管的项目根目录（受 `allowed_workspace_roots` 严格限制）或远端克隆的 Git 仓库。
   - 支持列出文件树、读取文件、查看 Git 分支与 diff。
2. **Session (`/v1/sessions`, `SessionService`)**
   - 对应 `core::SessionManager` 持久化会话（替代原本松散的 JSON `AgentStore`）。
   - 支持 `workspace_mode`: `direct` | `isolated`（复用 `core::workspace_isolation` 的 `GitWorktree` / `CowClone`）| `git_clone`（按需克隆远端 repo）。
   - 暴露：`messages`（完整历史）、`artifacts`（对接 `SessionManager::list_artifacts`）、`changes`（隔离工作区 diff）、`apply-back`、`plans`、`context-usage`、`compact`、`rewind`。
3. **Run (`/v1/runs`, `RunService`)**
   - 单次执行单元：创建（支持 `model`、`mode`、`thinking_level`、`permission_profile`、`images`、`idempotency_key`）、状态查询、事件流订阅（支持 `from_seq` / `Last-Event-ID`）、`steer` / `cancel-steer`、`pause` / `resume`、`cancel`、`approve`（完整 `ApprovalChoice` 含 `deny_with_feedback`）、`answer`（完整 `ClarificationAnswers`）、`btw` 旁路问答。
   - gRPC 提供核心双向流接口：
     ```protobuf
     service RunService {
       rpc CreateRun(CreateRunRequest) returns (RunView);
       rpc GetRun(GetRunRequest) returns (RunView);
       rpc ListRuns(ListRunsRequest) returns (ListRunsResponse);
       // 遥控核心：单条双向流 = 事件下行（含 from_seq 续传）+ 实时遥控指令上行
       rpc AttachRun(stream RunClientFrame) returns (stream RunServerFrame);
       // 常规一元 RPC（供脚本/无状态调用）
       rpc SteerRun(SteerRunRequest) returns (Ack);
       rpc ApproveTool(ApproveToolRequest) returns (Ack);
       rpc AnswerInput(AnswerInputRequest) returns (Ack);
       rpc PauseRun(RunIdRequest) returns (Ack);
       rpc ResumeRun(RunIdRequest) returns (Ack);
       rpc CancelRun(RunIdRequest) returns (RunView);
     }
     ```
4. **Custom Agent Persona (`/v1/agent-defs`, `AgentRegistryService`)**
   - 专门管理 `core::agent_registry` 中的自定义 Agent 模板（CRUD、Persona Memory、独立运行），不再与 Session 混在同一个 endpoint 下造成 404 错乱。
5. **Channel (`/v1/channels`, `ChannelService`)**
   - 保留现有接口并补齐：实时事件流（`GET /v1/channels/{id}/stream` & gRPC `AttachChannel`）、通过自定义 `GatewayChannelEventSink` 支持远端审批、成员管理、Import/ApplyBack、重试 turn。
6. **Schedule / Cron (`/v1/schedules`, `ScheduleService`)**
   - 将 `core::CronEngine` 作为远端常驻守护引擎启动，暴露完整的定时任务 CRUD、预览、立即执行、取消、运行日志与事件流。
7. **Workflow (`/v1/workflows`, `/v1/workflow-runs`, `WorkflowService`)**
   - 挂载 `DurableWorkflowRuntime` + `WorkflowAuthoringService`，暴露发布、触发、Signal、Pause/Resume、Approval 与流式进度。
8. **System & Governance (`/v1/system`, `SystemService`)**
   - `/v1/models`（返回完整能力、上下文窗口、thinking 支持）、`/v1/config`（脱敏读取与受控热更新）、`/v1/permissions`（治理快照、动态切换模式、白/黑名单与审计日志）、`/v1/mcp`（服务器健康状态与重连）、`/v1/skills`、`/v1/memory`、`/health`、`/ready`、`/metrics`。
9. **向后兼容**：现有 `/v1/agents/*`（Cursor 风格）作为轻薄路由别名映射到 `SessionService + RunService`，不破坏已有调用习惯。

---

## 五、 远端部署必须解决的关键工程问题

### 5.1 无人值守 vs 交互式遥控的权限策略
在 Desktop 上，遇到危险工具可以弹窗等人点；在远端服务器上，客户端可能随时离线或由 CI/Cron 触发。必须提供明确的 **Per-Run Approval Policy**：
- **`interactive`（默认用于遥控会话）**：遇到 `ApprovalRequired` / `InputRequested` 向事件流推送完整载荷（含 `tool_input`、`danger_level`、建议规则、`risk_flags` 或完整 `questions`），支持配置 `approval_timeout_secs`（如 300s），超时自动 fail-closed 拒绝并通知模型，避免 Run 永久挂死占坑。
- **`unattended`（用于后台任务 / CI / Cron）**：直接复用 `core::CronPermissionProfile`（`read_only_safe` / `workspace_auto` / `strict`），配合 OS 沙箱（Linux `bwrap` / macOS `sandbox-exec`），绝不卡死在交互等待。

### 5.2 无损事件流与断线重连协议（SSE & gRPC 共用）
彻底消除当前 `stream_run` 的竞态丢事件：
1. **先 `subscribe()`，后 `replay_since_raw(run_id, from_seq)`**；
2. 记录已发送的最大 `high_water_seq`；
3. 消费 live broadcast 时跳过 `env.seq <= high_water_seq`；
4. 若遇到 `BroadcastStreamRecvError::Lagged`，立即基于 `high_water_seq` 调 `replay_since_raw` 补齐缺失帧，**零丢包**；
5. 收到终态事件（`RunCompleted`/`RunCancelled`/`RunFailed`）后推送 `done` 并主动关闭流；
6. 同时支持 `format=envelope`（无损原始 `Envelope`，适合完整遥控客户端与未来 Desktop 远程模式）与 `format=cursor`（精简兼容模式）。

### 5.3 安全加固（面向公网/内网 VPS/云主机部署）
1. **工作区沙箱围栏**：配置 `gateway.allowed_workspace_roots = ["/srv/agverse/workspaces"]`；`host` 模式路径经 `canonicalize()` 后必须落入白名单根目录内，默认甚至可关闭任意 `host` 模式、只允许托管的 `project` / `git_clone` / `worktree`。
2. **多凭证与最小权限**：
   - 支持配置多条 API Key（SHA-256 哈希存储，恒定时间比对），按角色分配 scope（`admin` / `operator` / `readonly`）及允许访问的 `project_ids`；
   - 预留 JWT / OIDC 中间件钩子；
   - 环境变量脱敏核验：`core/src/permission/sandbox.rs` 已按 `_API_KEY`/`_SECRET`/`_TOKEN` 清洗子进程环境，额外把 `AGVERSE_GATEWAY_*` 显式纳入清洗列表，防止 Agent 通过 shell 读取网关自身密钥。
3. **传输与网络边界**：
   - 默认绑定 `127.0.0.1:8787`；暴露远端时支持原生 TLS/mTLS（`rustls`）或推荐搭配 **Tailscale / WireGuard / Caddy / Envoy** 终止 TLS；
   - `cors_allowed_origins` 改为显式配置，默认拒绝跨站通配；
   - 并发上限（`max_concurrent_runs`）、请求体大小限制、HMAC-SHA256 签名短期下载 token（真正校验 `exp`）、流式文件下载（`tokio::fs::File` + `ReaderStream`）。
4. **Linux 进程级隔离**：
   - Docker 镜像内安装 `bubblewrap (bwrap)` + `git` + 常用开发工具链，以非 root 用户运行，让 `core/src/permission/sandbox.rs` 的 Linux 沙箱真实生效；
   - `core/src/paths.rs` 支持 `AGVERSE_HOME` / `AGVERSE_DATA_DIR` 环境变量，使持久化卷可直接挂载到 `/var/lib/agverse`（SQLite、run logs、worktrees、skills、config 统一收敛）。

### 5.4 状态持久化与可运维性
- **废除 JSON `AgentStore`**：网关元数据迁入 SQLite（与 `sessions` 共库或独立表 `gateway_sessions`/`gateway_runs`/`api_keys`），启用 WAL 模式，彻底消除 async 线程同步 fs I/O 与整文件重写。
- **进程生命周期**：
  - 启动时执行全量僵尸恢复（`prompts`、`workflow_runs`、`channel_runs`、`gateway_runs`）；
  - 监听 `SIGTERM` + `SIGINT`：停止接新请求 → 通知 `CronEngine::shutdown()` → 遍历所有活跃 `RunManager` 调 `shutdown_all()`（杀掉全部子进程组）→ `McpClientManager::shutdown_all()` → 退出。
- **可观测性**：
  - `GET /health`（存活探针）、`GET /ready`（就绪探针：SQLite/Brain/MCP）、`GET /metrics`（Prometheus：活跃 Run、并发、Token 消耗、Prompt Cache 命中率、工具耗时、SSE/gRPC 连接数）、JSON 结构化日志（`tracing`）。

---

## 六、 分阶段落地路线图（建议按里程碑推进）

### Phase 0：止血与安全基线（现有 HTTP Gateway 立刻可用，约 2–3 天）
- [ ] 修复 `answer` 调用 `rm.resolve_input()` 消除死锁 + 对齐 `ClarificationAnswers`；补齐 SSE `InputRequested`（题目与选项）与 `ApprovalRequired`（参数、危险度、建议规则、风险标签）+ 补齐 `ApprovalChoice`（含 `DenyWithFeedback`/`AllowProject`）。
- [ ] 重构 `stream_run`：先订阅再回放、`Last-Event-ID`/`from_seq`、`replay_since_raw`、Lag 自动补帧、终态自动关流；用事件驱动替换 400ms `spawn_run_watcher` 轮询。
- [ ] 加上 `SIGTERM`/`SIGINT` 优雅退出（全量 `shutdown_all()`）、启动僵尸状态修复、`set_config_path`、`with_workspace_leases`、`delete_agent` 清理 git workspace。
- [ ] 安全加固：`allowed_workspace_roots` 目录围栏、恒定时间认证、可配置 CORS、真正 HMAC 签名的 artifact 下载短链 + 流式读文件、`core/src/paths.rs` 支持 `AGVERSE_HOME`。

### Phase 1：抽离共享 `AgverseHost` & 补齐核心能力对等（约 5–7 天）
- [ ] 将 Desktop 与 Gateway 公共的无头初始化逻辑下沉为共享 `AgverseHost` / `ControlPlaneService`（统一挂载 MCP、CronEngine、WorkflowRuntime、ChannelRoom、ReflectionDaemon、WorkspaceLeaseManager、可选 `embeddings` feature）。
- [ ] 用 SQLite 替换 `AgentStore` JSON；理顺 `/v1/sessions`、`/v1/runs`、`/v1/agent-defs` 资源模型（保留 `/v1/agents` 兼容别名）。
- [ ] 补齐核心遥控能力：
  - Run：`steer`/`cancel-steer`、`pause`/`resume`、`btw`、图片附件、无人值守权限 Profile & 审批超时；
  - Session：读取消息历史、统一 `SessionManager::list_artifacts`、工作区隔离（`git_worktree`/`cow_clone`）+ `changes` + `apply-back`、Context Usage & Manual Compact；
  - Channel：实现 `GatewayChannelEventSink`（SSE 流 + 远端审批路由）、成员与 Artifact 管理；
  - Schedule & System：暴露 `/v1/schedules`（24×7 远端定时任务）、`/v1/models`（完整能力）、`/v1/permissions`（权限治理与审计）、`/v1/projects`。

### Phase 2：引入 gRPC 控制面 + 双协议统一承载（约 4–5 天）
- [ ] 新建 `proto/agverse/v1/`（`common.proto`, `run.proto`, `session.proto`, `channel.proto`, `schedule.proto`, `workflow.proto`, `system.proto`）及 `gateway/build.rs`（`tonic-build`）。
- [ ] 基于 `tonic` 实现 gRPC 服务，直接调用 Phase 1 的 `ControlPlaneService`；实现核心双向流 `AttachRun` / `AttachChannel` 与流式文件传输；接入 `tonic-health` 与 `tonic-reflection`。
- [ ] 实现 HTTP/2 单端口多路复用（Axum REST + Tonic gRPC 共用端口，同时支持拆端口配置）+ 原生 TLS/mTLS + `utoipa` 自动生成 `/openapi.json`。

### Phase 3：远端部署打包 & 遥控客户端（约 5–7 天）
- [ ] **部署包**：多阶段 Linux `Dockerfile`（内置 `git` + `bwrap` + 非 root 用户 + `/data` 挂载 + healthcheck）、`docker-compose.yml`（含可选 Caddy TLS / Tailscale 模板）、`systemd` service 文件、`/ready` + `/metrics`、多 Key 作用域认证。
- [ ] **CLI / TUI 远端遥控模式**：为 `cli/` 增加 `--remote <url>`（基于 Tonic gRPC 客户端 + `AttachRun` 双向流），实现在本地终端直接像操作本地 Agent 一样遥控远端服务器（流式输出、实时审批、Steer、管理 Cron 与 Sessions）。
- [ ] **（远期可选）Desktop 远程连接模式**：在 `app/src/` 抽一层 `Transport` 抽象（`LocalTauriTransport` vs `RemoteGatewayTransport`），让 Desktop UI 也能一键切换到远端服务器。

---

## 七、 建议优先确认的设计取舍（待拍板）

1. **主要遥控客户端是谁？**
   - 如果近期主要用 **脚本 / 自建前端 / Bot / 自动化服务** 遥控：优先落地 **Phase 0 + Phase 1（REST + SSE）**，再加 Phase 2（gRPC）。
   - 如果近期就想用 **本地 CLI/TUI 或强类型 SDK 实时双向遥控（含审批、Steer、流式）**：建议 **Phase 0 → Phase 1 Service 层抽离 → Phase 2 gRPC 与 REST 同步落地**。
2. **远端部署环境与隔离级别？**
   - 个人单租户 Linux VPS / Mac mini（通过 Tailscale/VPN 或 HTTPS 反代访问）：单进程 + `bwrap`/`sandbox-exec` + `allowed_workspace_roots` + 多 API Key 即可非常稳健。
   - 多人/多租户共享集群：需进一步引入用户隔离、配额限制、Per-Session 容器执行器（Docker/Firecracker Runner）。
3. **首批必须开放的子系统范围？**
   - 建议 MVP 闭环聚焦：**Sessions/Runs（完整遥控 + 审批 + 工作区隔离/Diff）+ MCP + Cron 定时任务 + Channels 流式**；Workflow Studio 与 Memory 治理放下一批。
