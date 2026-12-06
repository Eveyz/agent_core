# Agverse Harness 升级总控索引（Agent 派单指南）

> **日期**: 2026-11-16  
> **状态**: Completed (2026-11-16)  
> **关联评审报告**: [`docs/ai_proposals/2026-11-15_Agent_Harness_Audit_And_Roadmap.md`](../ai_proposals/2026-11-15_Agent_Harness_Audit_And_Roadmap.md)

---

## 一、 5 份执行计划与模块边界划分

这 5 份计划已按**文件归属正交化（Orthogonal File Ownership）**拆分，互不踩文件，既可以**按推荐优先级串行执行**，也可以用 **Git Worktree 同时派给多个 Coding Agent 并行开发**：

| 推荐顺序 | 计划文件 | 解决的核心主题 | 独占负责的核心文件范围 |
|---|---|---|---|
| **第 1 批** | [`2026-11-16_Plan_04_Tools_Permission_And_Harbor_Eval.md`](2026-11-16_Plan_04_Tools_Permission_And_Harbor_Eval.md) | 编码工具链、权限防穿透、CLI 断路、Harbor 容器卡死与 `contract_v1` 门禁恢复 | `core/src/tools/*`, `core/src/permission/{mod,rules,command_analysis.inc,whitelist}.rs`, `core/src/paths.rs`, `core/src/prompt.rs`, `cli/*`, `core/src/eval/*`, `ageverse_harbor/*` |
| **第 1 批** | [`2026-11-16_Plan_01_Context_And_Cache_Overhaul.md`](2026-11-16_Plan_01_Context_And_Cache_Overhaul.md) | Context Engine 分段重构、单轮长任务内部压缩、消息拓扑防 400、KV-Cache 保护 | `core/src/context.rs`, `core/src/compressor.rs`, `core/src/hygiene.rs`, `core/src/hygiene/policy.rs`, `core/src/runtime/run/{compact,context}.rs` |
| **第 2 批** | [`2026-11-16_Plan_03_Provider_Protocols_And_Resilience.md`](2026-11-16_Plan_03_Provider_Protocols_And_Resilience.md) | OpenAI Responses 并行工具、Anthropic 缓存断点与 400 修复、DeepSeek Reasoner、重试熔断收敛 | `core/src/client/*`, `core/src/error_recovery/*`, `core/src/runtime/run/recovery.rs` |
| **第 2 批** | [`2026-11-16_Plan_02_Runtime_Performance_And_Loop_Unification.md`](2026-11-16_Plan_02_Runtime_Performance_And_Loop_Unification.md) | `EventLog`/`AuditLog` 去阻塞、`RunHandle` 自动回收、`ToolScheduler` 防竞争、`Subagent` 超时/Spill 统一、Doom-Loop 守卫 | `core/src/runtime/{event_log,manager,agent_loop,tool_orchestrator,tool_scheduler,guard}.rs`, `core/src/permission/audit.rs`, `core/src/subagent/mod.rs` |
| **第 3 批** | [`2026-11-16_Plan_05_Channel_Memory_And_Architecture_Cleanup.md`](2026-11-16_Plan_05_Channel_Memory_And_Architecture_Cleanup.md) | Channel Git Worktree 污染与 `apply_back` 修复、记忆 HNSW/Embedding 修复、去轮询、四代死代码清理 | `core/src/channel/*`, `core/src/agent_swarm/*`, `core/src/agent_messaging/*`, `core/src/agent_registry/runner.rs`, `core/src/memory/*`, `gateway/*` |

---

## 二、 直接发给 Coding Agent 的标准派单提示词

每次给 Agent 派单时，只需复制下面这段话并替换对应的 Plan 文件路径即可：

```text
请严格按照 docs/active_plans/<替换成对应的Plan文件名>.md 执行开发与修复：
1. 先完整阅读该 Plan 文档及其中列出的所有源码文件，确认行号与上下文；
2. 严格遵守文档顶部的“并行安全边界（Owned Files）”，不要修改禁止触碰的模块；
3. 按 Step 1 -> Step N 顺序分步实现，每完成一个 Step 运行一次局部 cargo check / cargo test；
4. 必须补齐文档“三、验收标准与必写测试”中要求的全部回归单元测试，并跑通底部的验证命令；
5. 全部通过后汇报修改摘要与测试输出。
```

---

## 三、 全量合入后的最终总验收命令

5 份计划全部合入后，执行以下三条命令做端到端验收：

```bash
# 1. 全工作区编译与单测
cargo test --workspace

# 2. 脚手架契约门禁（必须 10/10 pass 且 harness_fail_rate == 0%）
./evals/run_contract.sh

# 3. Harbor Terminal-Bench 2.0 实战复测（macOS 先构建 Linux 二进制）
./ageverse_harbor/build-linux.sh
./ageverse_harbor/run.sh
```
