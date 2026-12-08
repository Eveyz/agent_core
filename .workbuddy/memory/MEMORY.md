# agent_core 项目长期记忆

## 项目是什么

**Agverse** — Rust 原生的 AI 编程 Agent。仓库名 `agent_core`，产品名 Agverse，版本 0.1.0（早期）。
一个共享运行时 + 四个界面：Desktop（Tauri 2 + React/Vite）、CLI REPL、TUI（ratatui 0.30）、Gateway（Axum HTTP）。

## 技术决策

### 前端形态（2026-08-30 更正）
- TUI 与 Desktop **并存**，不是二选一：
  - `cli/src/tui/` — ratatui 0.30，终端全屏 UI
  - `app/` — Tauri 2 + React + Vite，186 个 TS/TSX 文件，中英双语（locales/en.json, zh.json）
- 早期笔记里"不引入 TypeScript 前端"的决策已被推翻，不要再引用

### 架构关键
- TUI / Desktop / CLI / Gateway 都只是 AgentEvent 流的消费者，业务逻辑全在 `core/`
- `core/src/lib.rs` 导出 38 个模块：runtime、context、memory、permission、tools、mcp、skills、workflow、agent_swarm、agent_messaging、subagent、cron、worktree、eval 等
- 执行链路：Brain → RunManager → Run（每次请求一个 Run，隔离 + 可中途 steer）
- 上下文引擎是核心差异化：7 段式 prompt 组装、KV-cache 命中遥测、5 阶段压缩管线
- 权限分层：沙箱 → 模式 → 规则 → 五级人工审批
- 持久化：SQLite（`~/.agverse/memory.db`）+ append-only JSONL 事件日志（崩溃可恢复）

## 代码规模（2026-08-30 实测）

| 部分 | 规模 |
|---|---|
| core + cli + gateway Rust | ~90,370 行 |
| core/src | 167 个 .rs 文件 |
| Rust 测试 | core 798 / cli 14 / gateway 0 |
| 前端 app/src | 186 个 .ts/.tsx |

## 已知问题

- `docs/index.md` 引用的 `docs/DESIGN.md` **不存在**（链接失效）
- 根目录 `agent_core_full_audit.md` / `agent_core_full_audit_ds.md` 是 2026-07-05 的自审，当时仅 44,078 行，现已翻倍，结论已过时
- `CLAUDE.md` 是空文件
- 自审记录的关键风险：subagent 工具中存在进程级全局 CWD 变更（并发隐患）

## 当前分支

`codex/agent-messaging` — 正在做 agent 间持久化消息（agent_messaging / agent_swarm / agent_registry）与 swarm 工作区锁定。
