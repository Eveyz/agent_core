# PLAN-0023: Channel Collaboration Model

```yaml
---
id: PLAN-0023
type: PLAN
title: Channel Collaboration Model
status: Draft
author: agent_core (AI-generated, requires human review)
created: 2026-08-28
updated: 2026-08-30
reviewers: [zniverse]
related: [PLAN-0009, PLAN-0015]
supersedes: ~
superseded_by: ~
tags: [channel, agents, workspace, context-projection]
---
```

## Objective

把产品主线从「和某个 agent 聊天」改为「Channel 是协作与历史空间，Agent 是可加入多个 Channel 的成员」。

- Direct Chat = 只有一个 agent 的 Channel。
- Team Channel = 有多个 agents 的 Channel。
- Agent 页面只负责 Directory / Settings，不再拥有聊天历史。
- 同一个 Agent 可以加入多个 Channel，因此自然拥有多个独立上下文。

用户侧不需要知道 Swarm Run。内部用参与人数区分执行形态：

```text
ChannelRun.participants == 1  → 单 agent 执行
ChannelRun.participants > 1   → 多 agent 协作
```

**契约未验收前不改表、不画侧边栏。** T1/T2 的契约与词表写在本文；T3 起才动 schema / runtime / UI。

## Background

当前并不是「每个 custom agent 全局只有一个 session」，而是更窄的约束：

> 每个 `(agent_id, project_id)` 只能有一条 conversation，每条 conversation 再 1:1 绑定一条 transcript session。

这把「联系人」「聊天历史」「swarm 归属」「执行目录」缠在一起：

- [`UNIQUE(agent_id, project_id)`](../../core/src/memory/storage.rs) 强制一个 agent 在一个 project 里只有一间房。
- [`open_conversation()`](../../core/src/agent_messaging/mod.rs) 对已存在的 `(agent, project)` 做 get-or-create，无法新建独立 chat。
- Sidebar 按 `agent_id` 取一条 conversation：[Sidebar.tsx](../../app/src/components/layout/Sidebar.tsx)。
- Swarm 按 participant + project 取 latest：[`latest_for_agent_project()`](../../core/src/agent_swarm/mod.rs)。打开 Reviewer 的 chat 可能看到 Coder 的 swarm。
- Peer send 再 `open_conversation(to, project)`，把 A2A 写进「该 agent 在该 project 的唯一 conversation」。
- Workspace 仍属于 swarm。[`occupy_or_fail`](../../core/src/agent_swarm/workspace.rs) 曾在 project 上排他拦截第二个非终态 swarm；Direct 对话可以绕开 lease，只用 session `cwd`。**现已改为每个 Channel 独占 `~/.agverse/channels/<channel_id>/workspace`，不再占用 project root。**
- [`CustomAgentRunner`](../../core/src/agent_registry/runner.rs) 用 `ResumeSession` 把 `sessions` 表当 LLM 上下文。

在 Agent 下面加 session switcher 只能缓解「同一 project 多个独立 chat」，不能解决 swarm 归属、workspace 占用和群聊 prompt 串台。Channel 把这四层拆开：

```text
Channel     用户可见历史与成员
Agent       可重复加入不同 Channel 的 persona
ChannelRun  Channel 中发生的一次执行
Workspace   Run 租用的执行目录
```

仓库里的 `sessions` 表已经表示持久 transcript。新模型里不要再用 Session 表示「某 agent 在某次 Run 看到的上下文」；那个概念叫 `AgentTurnContext`。

## Glossary

| Term | Meaning |
|------|---------|
| Channel | 用户可见的协作与历史空间 |
| ChannelMembership | Agent 与 Channel 的关系（`lead` 或 `member`） |
| ChannelTimeline | 该 Channel 上持久化、按序的 `ChannelEntry` 日志 |
| ChannelEntry | 用户可见时间线条目 |
| ChannelRun | 由 Channel 消息触发的一次执行 |
| AgentTurn | ChannelRun 中某个 agent 的一轮模型执行 |
| AgentTurnContext | 从 Channel + Run + Agent 投影出的单次执行输入 |
| WorkspaceSource | 始终是 Channel 自己的目录 `~/.agverse/channels/<channel_id>/workspace`。Project 只是关联元数据，不是 cwd |
| WorkspaceBinding | Run 对路径的不可变绑定（路径不漂移，不是文件 snapshot） |
| TurnWorkspaceLease | executor 存活期间持有的访问租约 |
| AgentMemory | persona 的跨 Channel 长期记忆 |
| `sessions` table | 内部 runtime transcript；不对用户暴露，也不表示投影 |

人是 Channel 的隐式参与者，不是 Membership 行。`Add Bots` / 成员多选只列出 Agent。

## Domain Model

```text
Channel
  ├── Memberships
  ├── ChannelTimeline
  ├── WorkspaceSource
  └── ChannelRuns

ChannelRun
  ├── Participants
  ├── WorkspaceBinding
  └── AgentTurns

AgentTurn
  ├── AgentTurnContext
  └── TurnWorkspaceLease
```

### Invariants

1. Channel 拥有用户可见历史、成员、unread、approval、pending input。
2. Channel timeline 不等于模型 transcript。Direct 和 Team 都走同一条执行路径：`project(channel_id, run_id, agent_id) → AgentTurnContext`。
3. 对正在运行的 agent，只有它自己的历史输出可以是 `assistant`；其他 agents 的内容是带作者的结构化 Channel context。
4. 每个 Channel 独占一份 workspace（`~/.agverse/channels/<id>/workspace`）。Run 绑定这条路径；Turn 持有访问租约。即使 Channel 挂在某个 Project 下，也不把 project root 当作 cwd，更不按 agent 分目录。
5. Direct 和 Team 使用完全相同的内部模型。Direct 只是 `project(...)` 的退化输入，不是另一条 runner。
6. A2A 只能在当前 Channel 成员之间发生，并归入当前 Channel。禁止 get-or-create「该 agent 在该 project 的唯一 conversation」。
7. 同一 Channel 在 V1 同时最多一个 root Run。
8. 同一 Agent 在 V1 仍串行（现有 `ActiveAgentRuns`）。并行边界是 workspace lease，不是「同一 Coder 的实例数 N」。
9. 投影生成的 Channel identity（名称、成员、instructions、真实 workspace 路径）是 runtime 可信上下文，必须合并进该 agent 的 system prompt。禁止把它放进会被 `Subagent::with_history()` 丢掉的 history system message。
10. 平台拥有隐形协作协议；每个 Channel 有一个不发言的 Coordinator。`@` / `@all` / Direct / channel instructions 是硬规则。Classifier 只切换回路（discussion / single_owner / work_then_review），不为闲聊点名发言者。Discussion 邀请全员，成员可以 `(pass)`；`@Name` 是邀请不是工单。失败则按角色退回 WorkThenReview / SingleOwner。Coordinator 默认用 Channel lead 的模型，可用 `coordinator_model` 覆盖。Coordinator 对话隐形，工作状态可见。

## Scope

### In Scope

- Channel、Membership、Direct/Team 统一模型。
- 现有 `agent_conversations` 迁移为 Direct Channel（一条 Membership）。
- ChannelEntry 类型、可见性、live overlay vs 持久化。
- `AgentTurnContext` 投影规则、角色映射、分段摘要。
- 一个 Channel 同时最多一个 root Run。
- 所有 Channel Run（含 solo Direct）都经过 workspace binding/lease。
- **每个 Channel 都有专属 workspace**（`~/.agverse/channels/<channel_id>/workspace`），包括挂在 Project 下的 Channel。不要写 project root，也不要按 agent 建文件夹。失败时的 transcript dump 写在同级 `transcripts/`。
- 默认 lead；未 @ 的 Team 由隐形 Coordinator 只分类回路：discussion 邀请全员且可 `(pass)`，work_then_review / single_owner 仍走派工。失败则有审查角色走 work-then-review，否则只跑 lead。`@Agent` 邀请那些人（可 pass）；`@all` 仍要求全员回复。instructions 可强制 `discussion` / `single owner` / `work then review`。有正文的 `NO_REPLY` / `VERIFIED` 仍要落成气泡。
- Channel Settings 管名称、说明、成员加减、artifacts；不是选 leader 的主入口。
- `@` 非成员：先确认加入，再触发 Run。不自动拉人，也不静默失败。
- V1 UI：按最近活动混排 Channel 与 Direct；`+` 分叉 New Agent / New Channel；等待原因拆开。
- Agent 页变成 Directory / Settings。

### Out of Scope

- Thread
- 同一 agent 跨 Channel 多实例并行
- per-agent worktree
- 自动 apply
- 把 Channel 移动到另一个 project（更安全的后续动作是 Fork）
- 把 raw tool call、完整 A2A transport、私有 runtime transcript 塞进 Channel 时间线
- Pin / Archive / search / all-projects 大而全
- 把 `sessions` 表改名为 Channel 或投影

## ChannelEntry Contract

时间线是持久化的、按 Channel 有序的 `ChannelEntry` 日志。未提交的 turn 是 live overlay，完成后才落成条目。现有 `AgentMessage` 继续做内部通信协议；投影后才生成 `DelegationCard` 或 `AgentPost`。Transport message 不等于 UI message。

### Types

| Type | When it appears | Persistence | User visible |
|------|-----------------|-------------|--------------|
| `UserPost` | 人发了一条 | Immediate | Yes |
| `AgentPost` | 某 agent 面向用户的一轮完成（成功或失败） | After the turn ends | Yes |
| `DelegationCard` | lead 向成员发出委托，或成员回了用户该看见的结果 | After projecting A2A | Yes, compressed |
| `ApprovalRequest` | 需要人批工具/权限 | Immediate; same id updated on resolution | Yes |
| `InputRequest` | agent 停下来问人 | Immediate; same id updated on reply | Yes |
| `RunStatus` | 对人有意义的状态跃迁 | Yes | Yes, sparse |
| `MembershipEvent` | 加入、移出、默认 lead 变更 | Yes | Yes |

`ArtifactReference` 不是独立条目。它是 `UserPost` / `AgentPost` / `DelegationCard` 上的附件。

`RunStatus` 只允许：`waiting_approval`、`waiting_input`、`waiting_workspace`、`completed`、`failed`、`cancelled`。`started` 可省略（第一条 `AgentPost` 已能表达）。重试、抢锁、调度、hop 计数不进时间线。

### Not on the timeline

- 原始 tool call / tool output
- 模型内部推理
- 完整 A2A transport message
- 每个 agent 的私有 runtime transcript
- 没有用户价值的重试、锁和调度事件

### Record shape

每条 Entry 至少有：`id`、`channel_id`、`run_id?`、`author`（`user` | `agent_id` | `system`）、`created_at`、`sequence`。

- Unread 按 `sequence` 走。
- `ApprovalRequest` / `InputRequest` 是可变记录（同一 id 更新状态）。
- 其余默认不可变。

### Live vs durable

```text
正在流式输出的 turn  →  overlay（不占 sequence）
turn 结束           →  一条 AgentPost（失败则带 error，仍是 AgentPost）
```

刷新或切走再回来，不得丢失半个气泡，也不得把 token 流写进日志。

### Migration of existing Direct transcripts

现有 Direct conversation 的 session 里，user/assistant 文本变成 `UserPost` / `AgentPost`。tool 轮次丢掉或压进该 `AgentPost` 的折叠详情，不要迁成独立 Entry。

## AgentTurnContext Contract

从第一天只有一条执行入口：

```text
project(channel_id, run_id, agent_id) → AgentTurnContext
```

Direct Channel 的投影很简单；Team Channel 的投影更复杂。Direct 加入第二个 agent 升级成 Team 时，不切换 runner。

### Result shape

投影结果是稳定结构，不是「一堆拼进 prompt 的字符串」：

```text
AgentTurnContext
  identity        agent_id, persona, tools, permissions
  channel         id, title, instructions, members, current_lead
  run             id, status, budgets, this agent's prior turns in this run
  request         UserPost 原文；若是被委托，外加 lead 的委托原文
  timeline        少量相关 ChannelEntry（已渲染、带作者）
  summary         Channel 级压缩摘要（不是 raw log）
  artifacts       显式引用的路径/ids，相对 Channel workspace
  memory          AgentMemory 检索结果
  workspace       binding path + lease access (RO/RW)
```

### Role mapping (hard rule)

> 对正在运行的 agent，只有它自己在本 Channel / 本 Run 里已经说过的话可以是 `assistant`。其他 agent 的 `AgentPost`、委托、用户话，全部是带作者的结构化上下文（或 `user` 侧的 channel context 块）。禁止把 Reviewer 的回复写成 Coder 的 assistant 历史。

### Lead projection

1. Channel instructions、成员、当前 lead
2. Channel summary
3. 最近 N 条相关 `ChannelEntry`（V1 可先「最近 N 条」）
4. 本次 `UserPost` 原文
5. 本 Run 状态和预算余量
6. **自己的** 先前 `AgentPost`（这才是 assistant 历史）
7. AgentMemory 检索（按本次 request，不是整库倾倒）

### Delegatee projection

1. 自己的 persona / tools / permissions
2. Channel summary（短）
3. 本次用户请求（知道「为什么而做」，不是去回用户）
4. Lead 委托原文（主任务）
5. 显式 artifacts
6. **自己在本 Run 中的** 先前输出
7. 最小成员名单（谁是 lead、自己是谁）

默认不给：完整 Channel 历史、别人的 raw transcript、别人的 tool output、别人的 assistant 消息、与委托无关的闲聊。

被委托者的主输入是委托原文 + 少量 Channel summary。回执投影成 `DelegationCard`；面向用户的总结通常仍由 lead 写成 `AgentPost`。

### Summary and prompt cache

「压缩后的 Channel summary」如果每回合重写，前缀每次都变，prompt cache 全废。

V1 规则：

- Summary 是 Channel 上的惰性物，**按 Entry sequence 分段**，已封闭的前缀不再改写。
- 新 Entry 只追加「未封闭尾巴」的摘要，或超过阈值才把尾巴封成下一段。
- `AgentTurnContext` 的稳定前缀 = persona + channel identity + 已封闭 summary 段。
- 每次 turn 变化的是：尾巴上的少量 Entry、本次 request、本 Run 状态、memory 检索。

V1 Direct 可以不生成独立 summary，只用「自己的 AgentPost 历史 + 最近 N 条 Entry」。函数签名仍然是同一个 `project(...)`。

## Concurrency and waiting

领域规则：

```text
同一 Channel：V1 一个 root Run
同一 Workspace：RW lease 决定并发
不同 Workspace：理论上可以并行
同一 Agent 的容量：运行时 quota（V1 = 1）
```

「同一 Agent 最多 N 个实例」不是产品概念。V1 保留当前按 `agent_id` 串行的 `ActiveAgentRuns`。等 Channel、workspace、approval 路由稳定后，再把 semaphore 从 1 提升为配置额度。

UI 必须区分等待原因，不能全部显示成 `Queued`：

- `Waiting for agent`
- `Waiting for workspace`
- `Waiting for approval`
- `Queued behind channel run`

当前实现注意：

- Turn 级 process-local RwLock 在 [`workspace.rs`](../../core/src/agent_swarm/workspace.rs)（RO 共享 / RW 独占）。
- 不同 Channel 的 workspace 互不占用；同一 Project 里可以同时跑多条 Channel（V1 仍受「同一 Channel 一个 root Run」和「同一 Agent 串行」约束）。
- Direct 对话今天可以不走这套 binding。Channel 化后，**所有** Channel Run 都要租用该 Channel 自己的 workspace。
- `WorkspaceBinding` 的「不可变」只指这次 Run 绑死哪条路径，不是把文件拍成 snapshot。不要对整个 repo 做每条消息的拷贝。

磁盘布局（生产）：

```text
~/.agverse/channels/{channel_id}/
  workspace/      # 所有 Channel 的 tool cwd（adhoc 与 project 一样）
  transcripts/    # 该 Channel 本轮失败/中止的 recovery dump
```

禁止：

- `~/.agverse/agents/{agent_id}/...`（一个 agent 会加入多个 Channel）
- `~/.agverse/swarms/channels/{id}/workspace`
- 把 project root 当作排他写目标

同一 Channel 由 Channel 拥有持久目录；不要再为每次 swarm 单独建一个用完即弃的 scratch，否则下一轮找不到上一轮生成的文件。失败 transcript 也不要落到全局 `~/.agverse/subagents/`。

## V1 creation and navigation

侧边栏按最近活动混排：Team Channel（叠头像）和 Direct（单头像）。不必先做成 Channels / Direct 两个分组。

`+` 分叉：

```text
+
 ├── New Agent     → 创建 persona（Directory），不创建聊天
 └── New Channel   → 命名 + 勾选要加入的 agents → 一条 Channel
```

规则：

- **New Agent** 是造定义，不是造 Direct。造完可以问「要现在打开和它的聊天吗」，默认打开 Direct。沿用现有 [Sidebar.tsx](../../app/src/components/layout/Sidebar.tsx) 的 New agent 流。
- **New Channel**：Name + 勾选 agents。至少选一个，Create 才可用。只列出 Agent，不含用户。
- 只选一个也成立——那是命名过的单成员 Channel，和「点 Coder 产生的 Direct」同类，只是有自己的标题。
- 默认 lead = 勾选列表里的第一个（可在 Channel Settings 里改）。未 @ 的 Team 消息按房间发言：相关的人回，其他人可以保持沉默。`@某 agent` 点名那些人。
- Workspace 不要塞进这个弹窗。无论当前是不是某个 Project，新建 Channel 都使用自己的 `~/.agverse/channels/<id>/workspace`。

点已有 Agent = 打开该 agent 在当前 project 最近一条 Direct。没有则创建。这是最短日常路径，不能变成「先建 Channel 再拉人」。

时间线上的 `@Agent` 邀请那些人开口，他们仍可 `(pass)`。未 @ 时，Team Channel 里每个成员都可以选择发言或沉默。`@` 了一个不在 Channel 里的 agent：弹出「把 Reviewer 加入此 Channel？」；加入成功后，这条 `UserPost` 才触发 Run。

## Worked example: Direct upgrades to Team

场景：用户在 Project A 里先和 Coder 聊，再把 Reviewer 拉进同一个 Channel。

### 1. 点 Coder

创建 Direct Channel `#`（系统标题可用 Coder 名，或第一条用户消息后再自动标题）。

```text
Channel id=ch-1  workspace=~/.agverse/channels/ch-1/workspace  (project A 只是关联，不是 cwd)
Membership: Coder (lead)
```

还没有 `ChannelEntry`。没有 `ChannelRun`。

### 2. 用户发送 “Review the authentication architecture.”

```text
UserPost        seq=1  author=user
ChannelRun      run-1  lead=Coder  participants=[Coder]
project(ch-1, run-1, Coder) → AgentTurnContext
  request = UserPost 原文
  assistant history = (empty)
  timeline = [UserPost seq=1]
  workspace = lease on ~/.agverse/channels/ch-1/workspace (RW, because Coder tools are not read-only)
```

Coder 完成后：

```text
AgentPost       seq=2  author=Coder   “I’ll inspect the implementation…”
RunStatus       seq=3  completed      (optional if the AgentPost is enough)
```

### 3. 用户把 Reviewer 加入 ch-1

```text
MembershipEvent seq=4  Reviewer joined; still Coder=lead
```

内部模型不变，仍是同一个 Channel。`project(...)` 入口不变。现在 `participants` 可以大于 1。

### 4. 用户发送 “@Reviewer check Coder’s findings.”

Reviewer 当时还不是 lead。`@Reviewer` 只覆盖 **这次** Run：

```text
UserPost        seq=5  author=user   mentions=[Reviewer]
ChannelRun      run-2  lead=Reviewer  participants=[Coder, Reviewer]
```

若 Reviewer 事先不在成员里，seq=5 在确认加入之前不得启动 Run。本例已在步骤 3 加入。

`project(ch-1, run-2, Reviewer)`：

- assistant 历史 = Reviewer 自己的先前 AgentPost（无）
- 其他人的内容（Coder 的 seq=2、用户 seq=1/5）= 带作者的 channel context，**不是** assistant
- 主任务 = UserPost 原文（因为是用户直接 @，不是 Coder 委托）

Reviewer 完成后：

```text
AgentPost       seq=6  author=Reviewer  “I found a token rotation issue…”
```

### 5. 用户再问 Coder，Coder 委托 Reviewer

```text
UserPost        seq=7  author=user    “Fix the rotation issue.”
ChannelRun      run-3  lead=Coder     (无 @，默认 lead)
```

`project(ch-1, run-3, Coder)`：自己的 AgentPost（seq=2）可以是 assistant；Reviewer 的 seq=6 是带作者的上下文。

Coder 调用成员内的 `send_agent_message` → 内部 `AgentMessage` **不**进时间线。投影后：

```text
DelegationCard  seq=8  Coder → Reviewer  “Please verify the patch in auth.rs”
```

`project(ch-1, run-3, Reviewer)`：

- 主输入 = 委托原文
- 加上短 Channel summary、本次用户请求、显式 artifacts
- 不给 Coder 的 raw transcript / tool output
- assistant 历史 = Reviewer 自己的 seq=6

Reviewer 回执 → 另一张 `DelegationCard`。Coder 再面向用户写：

```text
AgentPost       seq=9  author=Coder   “Rotation is fixed; Reviewer confirmed.”
```

全程没有写入 Reviewer 的「最近 Direct」，也没有 `open_conversation(Reviewer, Project A)`。

## Tasks

契约（T1/T2）写在本文；T3 起必须等 T1/T2 验收。**T3 之前不改 schema，T7 之前不把 Channel UI 当作可合并的产品表面。**

| ID | Task | Owner | Status | ETA |
|----|------|-------|--------|-----|
| T1 | ChannelEntry / AgentTurnContext 契约（含 Direct→Team 例子） | agent_core | Done | 2026-08-28 |
| T2 | 领域词表（本文 Glossary；不把实现细节写进 CONTEXT.md） | agent_core | Done | 2026-08-28 |
| T3 | 存储：Channel、Membership、ChannelEntry、ChannelRun；conversation → Direct；去掉 `UNIQUE(agent_id, project_id)`；废除幂等 `open_conversation(agent, project)` | agent_core | Done | 2026-08-28 |
| T4 | 路由：`ChannelRun.channel_id` 取代 `latest_for_agent_project`；A2A 仅当前成员；委托投影为 `DelegationCard` | agent_core | Done | 2026-08-28 |
| T5 | Workspace：每个 Channel 独占 `~/.agverse/channels/<id>/workspace`；solo Direct 也走 lease；失败 transcript 写在同级 `transcripts/`。不再占用 project root，不按 agent 分目录 | agent_core | Done | 2026-08-28 |
| T6 | Runner：`ResumeSession` 改为 `project(...)`；角色映射硬约束 | agent_core | Done | 2026-08-28 |
| T7 | UI：混排 recents、`+` 菜单、New Channel 弹窗、等待原因、Agent 页不再拥有历史 | agent_core | Done | 2026-08-28 |
| T9 | 隐形 Coordinator：协作协议、SingleOwner / WorkThenReview / Discussion、验证失败返工、工作状态可见 | agent_core | Done | 2026-08-30 |

## Milestones

| Milestone | Description | Target Date |
|-----------|-------------|-------------|
| M0 | 本文 Draft：词表、Entry 契约、投影契约、Direct→Team 例子 | 2026-08-28 |
| M1 | T3–T4：Channel 存储与 A2A 归属，现有 Direct 可迁移、不再按 agent+project 合并 | — |
| M2 | T5–T6：所有 Channel Run 走 lease；执行上下文来自投影 | — |
| M3 | T7：混排导航与创建流；Agent 页不再承担历史 | — |

## Risks & Mitigations

| Risk | Impact | Likelihood | Mitigation |
|------|--------|------------|------------|
| 把 Channel 时间线当每个 agent 的 prompt，角色错乱、上下文膨胀 | High | High | 单一 `project(...)` 入口 + 角色映射硬约束；T6 验收用 Team 例子 |
| 多 chat 后仍 `open_conversation(to, project)`，swarm 灌进错误 Direct | High | High | T4 先于 T7；A2A 目标必须是当前 Channel 成员 conversation/channel id |
| Direct 继续绕开 workspace lease，同项目静默互写 | High | High | T5 把 workspace 提升为通用 Run 模块；每个 Channel 独占目录，不再占用 project root |
| Summary 每回合重写，打爆 prompt cache | Med | High | 按 sequence 分段封闭；Direct V1 可不用独立 summary |
| 创建流变成「名字 + 成员 + 项目」三步，日常点 Coder 变重 | Med | Med | 点 Agent = 最近 Direct；弹窗不选项目；New Agent 不创建聊天 |
| 过早画侧边栏，模型还在按 agent+project 合并 | High | Med | 契约未验收前不改表、不画侧边栏 |

## Success Criteria

- 读本文即可回答：Channel 是什么、Entry 有哪些、某 agent 开跑时 `project(...)` 喂什么、A2A 写到哪里、workspace 谁拥有谁租用。
- 现有每条 `(agent, project)` conversation 都能迁成一条 Direct Channel + 一行 Membership，且工具原文不变成独立 Entry。
- Direct 加入第二个 agent 后仍走同一个 `project(...)`，不切换 runner。
- 用户能区分 `Waiting for agent` / `Waiting for workspace` / `Waiting for approval` / `Queued behind channel run`。
- 点 Coder 仍然是「打开最近 Direct」，不必先创建 Channel。
- 仓库在 M0 只有文档变更，无 schema / runtime / UI 代码变更。

## Change Log

| Date | Author | Change |
|------|--------|--------|
| 2026-08-28 | agent_core | Created as Draft: frozen Channel model, Entry/projection contracts, Direct→Team example, sequenced T3–T7 |
| 2026-08-28 | agent_core | Implemented T3–T7: Channel storage/routing/projection, Direct lease via Channel Run, mixed recents UI |
| 2026-08-30 | agent_core | ChannelRoom seam (command/observe/snapshot/list), async run queue, unique timeline, structured RunOutcome, worktree ADR-0023, Channel-first Recents/Stop/Ask everyone |
| 2026-08-31 | agent_core | Invisible Coordinator classifies unaddressed Team intent with one bounded model call; phrase matching removed; `@` / Direct / instructions remain hard rules |
| 2026-09-01 | agent_core | Discussion 抄 Grok Bot 房间物理：邀请+pass、@ 是过滤器、每轮重扫、最多 3 轮；classifier 只切换回路，不再点名发言者 |

---
*Generated by AI Agent (agent_core)*
*Model: Cursor Grok 4.6 | Timestamp: 2026-08-30T13:47:00+08:00*
