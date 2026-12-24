# Harn Phase 0 垂直切片实施计划

> **关联文档**：[harn-architecture.md](harn-architecture.md) · [harn-mvp-spec.md](harn-mvp-spec.md) · [harn-conversation-ux-spec.md](harn-conversation-ux-spec.md) · [harn-agy-acp-plan.md](harn-agy-acp-plan.md) · [harn-worker-dispatch-design.md](harn-worker-dispatch-design.md) · [harn-domain-refactor-plan.md](harn-domain-refactor-plan.md) · [harn-protocol-and-schema.md](harn-protocol-and-schema.md)（v0 初始参考草图） · 根工程校验与 Rust 品味见 [AGENTS.md](../../AGENTS.md)
> **版本**：v1.23（2026-12-24 · 同步 Track D D5 结构化 Diff 审阅、受保护批注与统一返回导航验收记录）
>
> **当前进展**：已交付 Spike 1–4、Slice 0、A1–A2.4（PGID）、Web B1–B4.1、对话 UX Phase 1/2/3A、领域重构 Tier 1/2、W1、Agy A5、工作区与线程生命周期、W2（隔离开发与 `harn worker` CLI）；Track D 已完成 **D0**（D0.1 `de16262`..D0.5 `4a36cdd`）、**D1**（D1.1 `c6a7028` `crates/harn-client` + D1.2 `dade550` 桌面端 `harnd` 状态页与后台单线程 Tokio 桥接 + `e3396e9` 桌面领域模块重组，已合入 `main` 并通过 Linux/macOS/Web 全量 CI `run 50964047024`；微动效打磨与 Linux 图形实机暂缓）、**D2**（工作台与跨端同步）、**D3**（`96cd86e`、`51de12c` 可恢复会话阅读）、**D4**（D4.1 `5524589` Composer 与请求核对 + D4.2 `9b2a7bd` 审批/追问/队列 + D4.3 `b164546` Worker 交互与跨区跳转）与 **D5**（`f3fc338` 受保护批注与批次回执 + `f36059e` 桌面端结构化 Diff 审阅、行内批注与统一返回导航；macOS 全工作区门禁、隔离 `harnd` 实机与 6 张 2× Retina 截图验收通过）。Checkpoint 和 Linux cgroups v2 延后。
>
> **下一步**：推进 [Track D](#track-d) 的 **D6 首次使用与桌面交付**，实施细节、验证证据与遗留项见 [harn-gpui-plan.md](harn-gpui-plan.md)。


---

## 第一部分：开工前技术 Spike（已完成）

四项高风险外部事实均已实测闭环，完整报告归档于 [../spikes/](../spikes/)，12 份脱敏离线回归样本（7 Codex + 5 ACP，含 `A5` 新增 1 份）归档于 [crates/harn-agent/tests/fixtures/](../../crates/harn-agent/tests/fixtures/)：

- **Spike 1（已完成）**：[spike1-codex-app-server.md](../spikes/spike1-codex-app-server.md) — 实测 `codex-cli 0.173.0` 的 `codex app-server --stdio` 帧格式、`approvalPolicy × sandbox × approvalsReviewer` 权限轴与四档权限模式映射、`CODEX_HOME` 多账号零污染隔离，产出 7 份 Codex 脱敏样本。
- **Spike 2（已完成）**：[spike2-acp-agents.md](../spikes/spike2-acp-agents.md) — 用 `agent-client-protocol 5.6.1` 零厂商特判跑通 `agy 1.5.23`、`qwen 1.0.0-preview.2`、`cursor-agent 2026.11.22`，产出 4 份 ACP 脱敏样本。
- **Spike 3（已完成）**：[spike3-turso-storage.md](../spikes/spike3-turso-storage.md) — 验证 `turso 0.8.4`（须配置 `default-features = false, features = ["pure-rust-crypto"]`）原样执行 `0001_init.sql`、Single Writer Actor 高频并发读写零报错、标准 `sqlite3` 文件兼容及运行期零 `libsqlite3.so`。
- **Spike 4（已完成）**：[spike4-worker-dispatch.md](../spikes/spike4-worker-dispatch.md) — 实测 Codex/ACP 的 `stdio` MCP 桥接注入与 token 隔离、工具审批弹窗边界、ACP v1 `session/set_config_option(Mode)` 同步确认与续聊重设，以及各家写保护语义边界，支撑跨 Agent 异步 Worker 派发设计。

---

## 第二部分：Phase 0 子切片与演进计划（每步可审查可验证）

### 拆分与并行原则
1. **按单一语义闭环与审查体积拆分（约 400–800 LOC / PR）**：不教条限制单 crate（同一动作的 `harn-protocol` DTO + `harn-store` DAO + `harn-daemon` RPC 合并审查更直观），同时绝不提前创建空壳 crate。
2. **协议先行**。Track A 落地业务规则，Track B 和 D 按平台接入同一份 `harn-protocol`。Rust 直接复用协议类型，Web 使用 `ts-rs` 导出的 `apps/web/src/generated/protocol.ts`。业务契约变化时同步检查各端，交互功能按需实现。
3. **每步保持仓库全绿**：每个子切片完成时必须通过 [AGENTS.md](../../AGENTS.md) 全量门禁：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo doc --workspace --no-deps`、`cargo test --workspace`（前端工程同步运行 `npm run typecheck && npm test && npm run build`），并具备明确的本步可运行验收。

```text
[串行底座]  0.1 协议+ts-rs ─▶ 0.2 Turso存储 ─▶ 0.3 最小harnd+CLI
                                                       │
                    ┌──────────────────────────────────┴──────────────────────────────────┐
                    ▼ Track A: Rust 运行时与 CLI                                           ▼ Track B: 工作台交互
            A1.1 Trait+Codex编解码/回放                                             B1 apps/web + 回环 WebSocket ✅
            A1.2 Codex活进程 + harn-ledger                                          B2 三区骨架 + 空间侧栏 + 焦点跳转(Mod+J/K)
            A1.3 线程状态机 + subscribe_events + CLI  ══════ [Gate 1: thread.*] ══▶ B3 1:N Chat + 内联审批 + HUD + 快捷键
            A2.1 共享 ACP 驱动(Agy/Qwen/Cursor)                                             │
            A2.2a crates/harn-vcs (GitVcs Worktree谱系)                                     │
            A2.2b Gate 2a 协议+存储+Daemon ws/project ═════ [Gate 2a: ws.*] ═════▶ (B2 切真工作区 CRUD)
            A2.2c harn ws create/rm & project rm CLI                                        │
            A2.3 GitVcs Diff/snapshot + 双侧批注后端  ══════ [Gate 2b: diff/ann] ═▶ B4.1 Diff 审阅 + 双侧行级批注 UI
            A2.4 Codex/ACP PGID 回收✅ (cgroups v2 延后)                                    │
            ─── Catalog 同步 + 领域重构 Tier 1/2 + 存储/流式解耦与渲染加固 ✅ ──────────────┤
            W1 跨 Agent Worker 派发 Slice 1 ✅ (同 worktree 并行评审/复审) ════════▶ (Web Worker 卡片/线程分组/控制条)
            ─── 工作区生命周期 PR 1 + 空闲线程删除 PR 2 ✅ ─────────────────────────────────┤
            W2 跨 Agent Worker 派发 Slice 2 ✅ (new_child 隔离开发 + Web W2/Workers 设置 + harn worker CLI) │
            A3.1 harn-shell (附属人类 PTY)            ══════ [Gate 3a: shell.*] ══▶ │
            A3.2 Tab Hand Off 确定性引擎              ══════ [Gate 3b: hand_off] ═▶ B4.2 Hand Off + 附属 Shell + Preview UI
            A3.3 harn-preview 反代 + DOM Picker       ══════ [Gate 3c: preview.*] ▶ │
            A4.1 低 glibc 单文件 harnd 发布构建                                             │
            A4.2 SSH 自动下发 + 隧道 + harn --env     ══════ [Gate 4: ssh状态] ═══▶ B5 SSH 引导进度 + 断线重连 UI
                    └──────────────────────────────────┬──────────────────────────────────┘
                                                       ▼
                                           C1 全量 9 类异常态回归 + 性能/OOM 压测收口

[Track D]  D0 原型 ─▶ D1 连接 ─▶ D2 工作台 ─▶ D3 会话 ─▶ D4 交互 ─▶ D5 审阅 ─▶ D6 桌面交付
```

---

### 启动底座：Slice 0（串行，3 步 · 已完成）

> 仓库根 [Cargo.toml](../../Cargo.toml)、[clippy.toml](../../clippy.toml) 与 [AGENTS.md](../../AGENTS.md) 已初始化完毕，以下直接进入代码子切片。

| 子切片 | 范围 | 核心交付 | 验收标准 |
| :--- | :--- | :--- | :--- |
| **`0.1`** ✅ | `crates/harn-protocol` | 领域 Newtype ID（初始 10 个，`W1` 新增 `WorkerBatchId`/`WorkerRunId` 共 12 个）、`EventSeq`、`DriverKind`、`ThreadStatus`、`ApprovalDecision`、`RemoveMode`、`FocusCounts`；JSON-RPC 2.0 NDJSON 帧封装与 §4.4 结构化错误码 `RpcErrorKind`；`system.hello` / `system.status` DTO；`ts-rs`（`12.0.1`）自动导出 `apps/web/src/generated/protocol.ts` | `cargo test -p harn-protocol` 验证 serde 往返、错误码映射与 TS 导出零漂移；`clippy -D warnings` 全绿 |
| **`0.2`** ✅ | `crates/harn-store` | 对象安全 `Store` Trait 与 `StoreError`（`thiserror`）；接入 `0001_init.sql`（初始 10 表 7 索引，演进至今为 **16 张 `STRICT` 表 + 17 条索引**）；连接初始化 PRAGMA 与 `0600` 文件权限；**Single Writer Actor + 只读连接**；`local` 环境引导、`append_event`（含 UTF-8 lossy 清洗与单调 `EventSeq`）、`list_events_after`、`transition_thread_status`（CAS 校验）、`focus_counts` 及满足外键的最小核心 CRUD | `cargo test -p harn-store` 验证迁移幂等、STRICT/CHECK/FK、非法状态流转拒绝、8 reader + writer 并发零 `SQLITE_BUSY`、重开持久化 |
| **`0.3`** ✅ | `crates/harn-daemon` + `crates/harn-cli` | `harnd` 监听 `~/.harn/run/harnd.sock`（`0600`）、NDJSON 读写（16 MiB 单行上限）、强制首帧 `system.hello` 协议版本握手（含 `host_arch`/`host_os`）、`system.status`（查 `Store::focus_counts` + `active_turns` / RSS / `cgroup_available`）、`SIGINT`/`SIGTERM` 优雅清理 socket 与关闭存储；`harn status [--json]` 最小 CLI | 临时目录端到端集成测试（握手成功/版本不匹配拒绝/超限帧拒绝/优雅清理）+ 本机实跑 `harnd` 与 `harn status --json`。**解锁 `B1`。** |

---

### Track A：Rust 后端运行时与 CLI（14 步）

| 子切片 | 涉及范围 | 核心交付 | 验收标准 |
| :--- | :--- | :--- | :--- |
| **`A1.1`** ✅ | `harn-protocol` + `crates/harn-agent` | 融入 Spike 2 §4 细化类型（`PermissionModeOption`、`ApprovalOption`、`ApprovalDecision::SelectOption`、`UsageReport`）；落地对象安全 `AgentDriver` / `AgentSession` / `DriverEvent` / `DriverError` / `SessionStartSpec`（`model_id: Option<String>` 与轻量 `SandboxLaunchPolicy::Direct` 占位值类型）；将 11 份脱敏样本迁入 [crates/harn-agent/tests/fixtures/](../../crates/harn-agent/tests/fixtures/) 并修正文档相对链接；实现原生 Codex 帧编解码与状态翻译（无 `"jsonrpc"`、宽容未知字段、`emittedAtMs`、客户端/服务端 ID 分离与 turn 级审批 ID 隔离、四档 Codex 权限模式 `own`/`ask`/`auto`/`full-access` 及 `approvalsReviewer` 校验与诚实回读、未支持 `ServerRequest` 返回 `-32601`、`item/started(fileChange)` 关联、`turn/completed` 权威边界、瞬时 `willRetry` vs 终态错误） | 7 份 Codex 离线 Replay Fixture 单测全绿（零外网/零外部进程） |
| **`A1.2`** ✅ | `crates/harn-agent` + `crates/harn-ledger` | `codex app-server --stdio` 活进程驱动（双向 ID 路由、`initialize`/`initialized`、`probe_health`、`thread/start\|resume`、`turn/start\|interrupt`、`resolve_approval`、`-c` 分层配置叠加零改 `~/.codex`、非阻塞 `Drop` + async `close()`）；`harn-ledger` 多账号 `CODEX_HOME` 隔离（防御性 `-c 'cli_auth_credentials_store="file"'`）、`account/rateLimits` `QuotaSnapshot` 解析与 Token/估算成本账本 | Mock stdio 集成测试 + `harn-ledger` 隔离与限流单测 + `#[ignore]` 真实 `codex` 冒烟测试 |
| **`A1.3`** ✅ | `harn-protocol` + `harn-store` + `harn-daemon` + `harn-cli` | **Gate 1**：补齐 `provider.*` / `thread.*` / `system.subscribe_events` 与推送通知帧（`event.appended`/`thread.status_changed`/`focus.counts_changed`/`quota.updated`）并刷新 `protocol.ts`；`harnd` 落地确定性 `ThreadStatus` 状态机（严分 `needs_decision` 与 `ready`、拒绝向 `running` 重复发消息）、事件落盘、`after_seq` 补发广播，挂载真实 `CodexDriver`/`harn-ledger`（含最小本地目录项目/工作区注册）；CLI 补齐 `harn thread ls/new/send/read/approve/cancel --json` | `FakeAgentDriver` 全状态流转与 `after_seq` 重连测试全绿 + 真机跑通 Codex 发消息 → 流式输出 → `needs_decision` 审批 → `ready` → 杀重启 `harnd` 后 `harn thread read` 历史完好。**解锁 `B3`。** |
| **`A2.1`** ✅ | `crates/harn-agent` + `crates/harn-daemon` | 基于 `agent-client-protocol`（`5.6.1`）实现共享 ACP v1 翻译层与活进程 `AcpDriver` 并接入 `harnd`：覆盖 Spike 2 全部防坑点（动态 `modes`/`config_options`、`PermissionOption.name` 原样透传、`agentInfo: None` 回退、含 `\n` 的不透明 `toolCallId`、可选/全零 `Usage`、按 `mcpCapabilities` 过滤非 stdio MCP、`session/cancel`）。已按 [harn-agy-acp-plan.md](harn-agy-acp-plan.md) 补齐 Agy ACP A1–A4（按模型探测与一次性 `thought_level` 下发、订阅套餐与 `agy usage --json` 模型组额度、按实例 `system_prompt_append` 已合入 `0001_init.sql`、`auto_review` 审查元数据透出），并在 `R3` / `R3.5` 升级为优先 `session/set_config_option(Mode)` + 续聊重设模式，以及一等 `DriverKind::{Codex, Agy, Qwen, Cursor}` 与 `AcpAgent::{Agy, Qwen, Cursor}`（移除通用 `Custom ACP` 与 `--acp-id`）。 | 原 4 份 ACP 离线 Replay Fixture（203 帧；`A5` 增至 5 份 228 帧）单测全绿 + Mock ACP 集成测试 + `#[ignore]` 真机实跑 `agy`/`qwen`/`cursor-agent` 与 Agy `1.5.30` A1–A4 全量实测 |
| **`A2.2a`** ✅ | `crates/harn-vcs` | 对象安全 `WorkspaceVcs` Trait、`VcsError`（`thiserror`）与 `GitVcs` 工作区生命周期（新建 `git worktree`、复用现有分支、基于父工作区派生子 Worktree、`git worktree list --porcelain` 前置检测 `branch_in_use` 异常态 #9 精准报 `conflict_path`、未提交/未跟踪文件检测与 `RemoveMode::Safe \| Force` 安全/强制删除 + `prune` 支撑 `dirty_workspace` 异常态 #8、仓库默认分支探测） | 临时 Git 仓库集成测试全覆盖（父子 worktree、冲突分支精准报路径、脏工作区安全拒绝/强制清理、prune 与默认分支探测） |
| **`A2.2b`** ✅ | `harn-protocol` + `harn-store` + `harn-daemon` | **Gate 2a**：补齐 `project.remove` / `workspace.create` / `workspace.remove` RPC 契约并刷新 `protocol.ts`；`harn-store` 补齐 `delete_project` 与子工作区查询/级联辅助；`harnd` 注入 `Arc<dyn WorkspaceVcs>`、落地 `project.remove`/`workspace.create`/`workspace.remove`（支持 `KeepChildren \| RemoveChildren`、删前关闭受影响线程的活跃 `AgentSession`、`VcsError` 映射 `-32010`/`-32011`、`project.add` 默认分支探测） | Daemon 端到端集成测试（父子 worktree 生命周期、异常态 #8/#9、删工作区前停活跃会话）+ `apps/web` 类型检查与构建全绿。**解锁 `B2` 切真。** |
| **`A2.2c`** ✅ | `crates/harn-cli` | 补齐 `harn ws create`（新建 worktree / 已有分支 / `--parent` / `--base-ref`）、`harn ws rm`（`--force` 与子工作区策略）与 `harn project rm`，全部支持 `--json` 输出 | 参数解析单测 + CLI 端到端集成测试与本机 `harn ws` 验证 |
| **`A2.3`** ✅ | `harn-protocol` + `harn-store` + `crates/harn-vcs` + `harn-daemon` | **Gate 2b**（拆为 `A2.3a` + `A2.3b` 落地）：`GitVcs` 只读 `WorkingTree`/`AgainstBase` 结构化 `FileDiff[]`（含 hunk 行号与 `hunk_fingerprint`）与 `snapshot_facts`；`diff_annotations` DAO（含 `side` / `scope` / `anchor_json` 与单事务原子批标记）；`workspace.diff` 与 `annotation.{list,create,update,delete,send_batch}` RPC（支持 `Old`/`New` 双侧批注、`-32012` `annotation_detached` 错误码、按工作区并发串行化、异常态 #6 行号重锚定/脱落、动态反引号围栏批量拼装并刷新 `protocol.ts`）。*轻量 Git Checkpoint 与 `A2.3c` CLI 经对齐暂缓（`checkpoints` 表与 `CheckpointId` 留占位）。* | 临时 Git 仓库与 Daemon 端到端集成测试全覆盖（含 `Old`/`New` 双侧、重命名/重建、并发竞态、异常态 #6 重锚与脱落、`-32012` 拦截、批量发送拼装），Rust 250 + Web 15 测试全绿。**已解锁 `B4.1` 与 `A3.2`。** |
| **`A2.4`**（PGID ✅ / cgroups 延后） | `crates/harn-agent`（后续：`crates/harn-sandbox` + `harn-daemon`） | **已落地**：在 `crates/harn-agent/src/io.rs` 收口共享 Unix PGID 进程树回收（`ProcessGroupChild` + `SIGCHLD`/`waitid(WNOWAIT)` 非收割组清扫 + 继承 `stdout` 崩溃防挂起 + 非阻塞 `Drop`，由 Codex 与 ACP 共同复用）。**按需延后**：完整 `harn-sandbox`（Linux 无 root `systemd-run --user --scope` `MemoryMax`/`TasksMax`、`cgroup_oom` 异常态 #5、`workspace.set_memory_limit`），不阻塞下游切片。 | Codex 与 ACP Linux 子孙进程回收回归测试全绿；cgroups v2 真机 OOM 验收待后续按需启用时补齐 |
| **`A3.1`** | `harn-protocol` + `crates/harn-shell` + `harn-daemon` | **Gate 3a**：基于 `portable-pty`（`0.9.0`）的独立工作区普通人类 Shell（`shell.open/write/resize/close` + `shell.output` 推送），与 Agent 状态机零耦合 | `cargo test -p harn-shell`（PTY 回显、resize、关闭清理无僵尸进程）。**解锁 `B4.2` Shell 部分。** |
| **`A3.2`** | `harn-protocol` + `crates/harn-agent` + `harn-store` + `harn-daemon` | **Gate 3b**：确定性 Tab Hand Off 装配引擎（零 LLM / 零回溯 MCP）：落盘只读 `~/.harn/snapshots/<id>.md` + `artifacts` 记录、必保首条 User 目标与近期摘要预算裁剪、工具证据 ≤ 4 KB、UTF-8 字符边界截断、动态反引号围栏、`VcsSnapshotFacts` 客观快照、**权限强制降级铁律**（Codex 强制 `read-only`，ACP 经 `session/set_config_option(Mode)` / `session/set_mode` 切至确认模式），支持同工作区或新子 Worktree 落点（新建目标会话按目标实例配置应用 `system_prompt_append` 且不写入快照，不残留源线程的一次性思考强度覆盖）；`thread.hand_off` RPC | 确定性单测全覆盖（预算优先级、嵌套反引号围栏、UTF-8 截断、全权限降级断言、快照文件生成）。**解锁 `B4.2` Hand Off 部分。** |
| **`A3.3`** | `harn-protocol` + `crates/harn-preview` + `harn-daemon` | **Gate 3c**：轻量本地 HTTP 反向代理（剥离 `X-Frame-Options`/`CSP frame-ancestors`、透传鉴权/拒嵌诊断码处理异常态 #7）；`text/html` 尾注极薄 DOM Picker 脚本（高亮节点、提取 CSS Selector / 截断 `outerHTML` / 关键计算样式经 `postMessage` 回传）；`preview.list_ports/start_proxy/stop_proxy` | `cargo test -p harn-preview`（本地 mock HTTP server 验证头剥离、脚本注入、非 HTML 透传、错误诊断码）。**解锁 `B4.2` Preview 部分。** |
| **`A4.1`** | CI / 发布构建脚本 | 低版本 glibc 基线环境（`glibc 2.28`/`2.31` 容器或 `cargo-zigbuild`，构建期配 `clang`/`libclang-dev`）产出 `x86_64-unknown-linux-gnu` 与 `aarch64-unknown-linux-gnu` 单文件 `harnd` 与 SHA-256 清单 | 自动校验 `ldd` 零 `libsqlite3.so`/`libssl.so` 及最高 GLIBC 符号版本合规 |
| **`A4.2`** | `apps/desktop` + `harn-cli`（通过 `harn-client` 连接转发后的 Socket） | **Gate 4**：解析 `~/.ssh/config` → ControlMaster 复用 → 探测 `uname -m` 与远端 `harnd` SHA-256 → `ssh` stdin 流式上传并 `chmod +x` → 启动远端 `harnd` 与 `-L` Unix Socket / Preview 按需端口转发 → 指数退避断线重连（`1s→2s→4s→8s→30s`）+ `after_seq` 增量补齐；精确阶段错误码 `ssh_bootstrap_failed`（异常态 #1/#2）；CLI 补齐 `harn env ls` 与 `--env <alias>` | 回环/Mock SSH 集成测试（首次上传、SHA-256 命中跳过、断线重连 `after_seq` 零丢事件、认证/磁盘失败精准报错）。**解锁 `B5`。** |

---

### Track B：工作台交互

B1–B4.1 已由 React Web 交付，保留现有功能与协议回归。B4.2 和 B5 沿用既有编号，按平台接入。Web 后续优先验证窄屏查看和移动审批，远程接入需独立设计。桌面端原生实现见 [Track D](#track-d)。

| 子切片 | 依赖闸门 | 核心交付 | 验收标准 |
| :--- | :--- | :--- | :--- |
| **`B1`** ✅（Web） | Slice 0 | 初始化 `apps/web`（Vite + React + TS，直接 import `src/generated/protocol.ts`）与回环 WebSocket 实时桥接；抽象薄 `RpcTransport`（支持基于 `protocol.ts` 的 `MockTransport` 与实连本地 `harnd` 的 `WebSocketRpcTransport`） | `tsc --noEmit` + 前端单测 + 实时连接本地 `harnd` 验证 `system.*`/`project.*`/`workspace.*`/`provider.*`/`thread.*` |
| **`B2`** ✅（Web） | `B1`（Gate 1 & 2a） | 三区布局骨架与纯 TS 外部 Store（经 `catalog.snapshot` / `catalog.changed` 实时同步）；左侧固定空间侧栏（`Environment → Project → Workspace` 父子树形缩进、5 态语义点、添加项目与 `fs.list_dir` 目录选择器、新建 Worktree/现有分支、派生子 Worktree、安全/强制删除确认弹窗含子工作区策略与异常态 #8/#9）；注意力跳转采用 `Mod+J`/`Mod+[` 轮询与 `Mod+K`（Search & Jump）置顶展示 `Needs Decision`/`Error`/`Ready` 线程（保留后端 `FocusCounts` 统计与侧栏状态点，不设顶部 Focus Bar 导航栏，绝不重排侧栏）。已分 `B2a`/`B2b` 切真接入 `workspace.create`/`remove` 与 `project.remove`。 | 前端 Store 与 Live/Mock 回归测试全绿，已接入本地 `harnd` 实时工作区生命周期 |
| **`B3`** ✅（Web） | Gate 1 + `B2` | 工作区 `1:N` Thread 标签栏；统一 `SettingsModal`（含 `Providers` / `Workers` / `General` / `Daemon`）与多账号配额 HUD（含 Agy 套餐、模型组额度与实例系统指令设置）；按 [harn-conversation-ux-spec.md](harn-conversation-ux-spec.md) 与 [harn-agy-acp-plan.md](harn-agy-acp-plan.md) 落地对话 UX **Phase 1 & 2**、Agy ACP A1–A5 及后续舞台重构：Turn 文档流、GFM/代码高亮、`WorkRail` 轨迹与 `Plan`、按模型思考强度选择器、内联审批与底部停靠 `QuestionDock` 追问坞（`auto_review` 来源标注、客户端约束校验与敏感回答脱敏）、`Edited N file(s)` 本轮改动卡、`Mod+F` 轨迹检索、托管 `Queue next` 队列、结构化附件回放、空态引导页与异常态卡片（*`$EDITOR` 外跳待桌面宿主能力接真*） | 前端单测与 Live 回归全绿，已实测 Codex、Cursor ACP 与 Agy `1.5.30`/`1.5.32` 多轮对话、排队、计划、额度、问答与审批流程 |
| **`B4.1`** ✅（Web） | Gate 2b + `B2` | 右侧 Diff 审阅面板（`WorkingTree`/`AgainstBase` 切换、文件增删统计与按本轮路径过滤）；`Old`/`New` 双侧行槽 `+`/拖拽与 `Shift` 多行范围批注、失效批注折叠区（异常态 #6）、`Send N notes to ▾` 批量发送；已叠加对话 UX **Phase 3A** 精确 Old/New 行/hunk 跳转、`diff_note` 结构化附件回放、`sent_turn_id` 持久化回链（`View message`）、跨线程 `Back to <Thread>` 原位/草稿恢复与过时/歧义/重连保护（*`$EDITOR` 外跳为占位提示，Checkpoint 随后端延后*） | 前后端单测与双 Agent（Codex + Cursor）同 worktree 实测全绿（含行偏移重定位、改写过期保护、刷新回链与批量防错发） |
| **`B4.2`** | Gate 3a/3b/3c + 对应客户端会话视图 | Hand Off 复用服务端规则，Shell 优先接入桌面端，Preview 先验证 Web 点选。交互包括 `Hand Off ↗` 弹窗（目标驱动/账号/模型、同工作区或新子 Worktree、全权限自动降级醒目安全提示与目标交互模式展示）；右侧 Inspector 附属人类 Shell 面板（Web 已以 `useSidePanes` / `LauncherPane` 预建多实例侧边面板与 `Ctrl+\`` / `Mod+Shift+\`` 入口）；右侧 Preview 标签页（端口选择/地址栏/刷新/Desktop-Mobile 视口、`Open in System Browser` 逃生按钮、异常态 #7 提示、`Design Mode 🎯` + `PromptAttachment::Dom` Context Chip） | Web 验证 Codex 改前端 → iframe 点选元素修样式 → Diff 批注发回 → Tab Hand Off 交接 ACP，权限由服务端降级。桌面验证 Shell 输入、调整尺寸与关闭。 |
| **`B5`**（Desktop） | Gate 4 + `D2` | `+ Add SSH Host` 列表/手填弹窗、分阶段透明引导进度、侧栏远端环境节点与本地并列展示、`Reconnecting...` 黄色顶标 + 远端工作区只读灰态 + `Reconnect Now`、失败诊断弹窗 | 桌面端选中一台全新 Linux SSH 主机，15 秒内完成首次部署并跑通远端 Chat/Diff/Preview 与断网重连 |

---

### Track D

**GPUI 原生桌面与共享 Rust 客户端（D0–D5 已完成，当前推进 D6）**。从 [D0 原生窗口验证](harn-gpui-plan.md#d0) 起步已完成 macOS 验证与 Linux CI 无显示门禁（Linux 图形实机暂缓），D1 起随实际 RPC 用例引入 `harn-client`。各端职责见[多客户端架构](harn-client-architecture.md)。子任务、联调步骤与验收记录统一维护在 [GPUI 桌面端开发计划](harn-gpui-plan.md)。

| 切片 | 交付 | 如何验收 |
| --- | --- | --- |
| D0 · 技术验证 | 已完成（macOS 验证 + Linux CI 无显示门禁；Linux 图形实机暂缓，微动效打磨记为遗留项），下一步 D1。在 `apps/desktop` 建立 GPUI + GPUI Kit 原型，macOS 完成窗口/IME/流式/50k Diff 验证，Linux `ubuntu-latest` CI 通过全量 `--workspace` 检查与 `harn-daemon`/`harn-cli` 图形依赖隔离。 | 真实窗口中中文选词回车不发送，流式 Markdown 更新时上滚和选区稳定，跨段复制可用，大型 Diff 可滚动并选择行范围。记录样本规模、平台与未通过项。 |
| D1 · 连接 | 已完成（已合入 `main`，macOS 本地与驱动实测及 Linux/macOS/Web 全量 CI `run 50964047024` 均通过；Linux 图形实机暂缓）。新增 `harn-client`，从 CLI 提取 Unix Socket、握手、类型化请求和错误处理。桌面端显示连接状态。 | 使用隔离数据目录启动 `harnd`，关闭 WebSocket 仍可读取状态。协议不匹配、连接断开可见，I/O 不阻塞窗口。 |
| D2 · 工作台 | 已完成（`67c17ff`、`14c0a3d`、`7516427`、`bf849ed`）。侧栏、工作区、线程标签、Catalog 订阅、并发请求分发。CLI 切换到共享库并移除重复实现。 | 并发响应按 ID 分发，订阅响应前的推送不丢失。跨端增删同步，CLI 的 `--json`、`--follow` 与退出行为通过回归。 |
| D3 · 会话 | 已完成（`96cd86e`、`51de12c`）。隔离实机采集 6 张 Retina 截图，覆盖搜索、离线历史保留、深浅主题和窄窗布局，详见[验证记录](harn-gpui-plan.md#d3)。历史分页、流式增量、Markdown、工具轨迹与断线重同步。 | 重连恢复进行中的回合，已持久化消息和实时文本不重复。切换线程后阅读位置稳定。 |
| D4 · 交互 | 已完成（`5524589`、`9b2a7bd`、`b164546`）。macOS 全工作区门禁（`839 passed`）、隔离真机 Codex 回合及可控 Socket 15 张 2× Retina 截图通过，详见[验证记录](harn-gpui-plan.md#d4)。Composer、请求核对、精确取消、内联审批、QuestionDock、队列、Worker 批次/控制与跨区跳转。 | 可完成一次真实 Agent 回合。另一端处理审批后本地不再重复提交，断线后能核对发送结果。 |
| D5 · 审阅 | 已完成（`f3fc338`、`f36059e`）。macOS 全工作区门禁（`918 passed`，桌面 `340 passed`）、Web `254 passed`、隔离 `harnd` 实机与 6 张 2× Retina 截图通过，详见[验证记录](harn-gpui-plan.md#d5)。Working tree / Against base、双侧范围与行内批注、受保护批注与批次回执、窄窗抽屉、统一返回栈与跨页精准回链。 | 跨线程发送批注可回跳原位置。改写或歧义时提示失效，避免错误定位。 |
| D6 · 桌面交付 | Provider、配额、设置、原生菜单、窗口与 daemon 生命周期、打包。 | 安装产物可启动并连接守护进程，关闭窗口后任务继续。Desktop 构建无需 Web 产物，CLI 与 daemon 可在无图形依赖环境独立构建。 |

---

### 中期地基加固（已完成）与 Worker 派发里程碑

在完成 `A2.4` PGID 与 `B4.1` 后，项目先完成了启动优化/Catalog 同步及全栈领域地基重构，并将原 V1 规划中的跨 Agent 异步 Worker 派发提前至当前优先阶段（排在 `A3.1`–`A3.3` / `B4.2` 与 `A4` / `B5` 之前）：

| 阶段 | 范围 | 核心交付与状态 | 详细设计 / 验收 |
| :--- | :--- | :--- | :--- |
| **Catalog 同步 + Domain Refactor Tier 1 & 2** ✅ | 全仓（7 crate + `apps/web`） | 并发 RPC + `HealthProbeCache` + 懒加载 summary diff（`0a435bc`）、`catalog.snapshot`/`catalog.changed` 与纯 TS 外部 Store（`a430fbd` / `1e641a9`）；Tier 1 `R1`–`R4`（强类型 `EventPayload` & 共享 `BoundedLineReader`、`ThreadRuntime`/`ProjectionHub`/`Quotas`、厂商能力 SSOT + 5 Bug 修复、一等 `DriverKind::{Codex, Agy, Qwen, Cursor}`、`workspace/` 收口）与 Tier 2 `T2.1`–`T2.4`（`annotations/` 收口、DTO 强类型化与 `QuotaAvailability` SSOT、隔离 TOCTOU 修复 + 有界 `AcpSession` + 纯函数队列 + 嵌套 CLI、Web Store 与大组件瘦身）全部完成（`a0466ee`..`8b69d8b`）。 | 详见 [harn-domain-refactor-plan.md](harn-domain-refactor-plan.md) |
| **模块拆分 + 存储/流式解耦 + 持久化与渲染加固** ✅ | 全仓（7 crate + `apps/web`） | 大型 Rust 模块拆分（`runtime/turn/`、`rpc/dispatch.rs`、`writer/`、`turso_store/`、`codex/{protocol,translator}/`、`vcs/{git,diff}/`）与集成测试收口（16→8 二进制，`d0bed2d`）；Turso 文件库 `WAL + NORMAL`、全连接 `temp_store = MEMORY`、独立 OS 写线程、`append_event` 32 条 group-commit 与热查询缓存（`496f152`/`deda382`）；`StreamHub` 将实时增量（`thread.stream_delta`/`thread.stream_snapshot`）与持久化里程碑解耦并记录 `reasoning.duration_ms`（`fe88da6`/`ec6f43d`）；`WorkspaceVcs::current_branch` 自动探测本地工作区当前分支（`8e78c17`）；commit-first 原子回合落盘、`TurnStep`、`NeedsDecision -> Ready` 与 `Arc<dyn Store>` 故障收敛（`3df95ae`）；macOS 集成测试与 Clippy 兼容修复（`6d32ca9`/`3cde149`）；Web `ReadingViewport` 实时流投影隔离（`overlayLiveTurn`）、跟随滚动逆向遍历与 60Hz Markdown 平滑揭示（`add78d6`）。 | 代码基线 `add78d6` |
| **`W1`（Worker Dispatch Slice 1）** ✅ | `harn-protocol` + `harn-store` + `harn-agent` + `harn-daemon` + `apps/web` | 同工作区并行评审 & 多轮同线程 Re-review（`W1.1`–`W1.5` 5 个 PR 全部合入 `4a05db4`..`089eec3`，真机 Codex/Agy/Qwen 全流程实测通过；随后完成全仓模块层级与可见性整理 `36fbc8a`）。 | 详见 [harn-worker-dispatch-design.md](harn-worker-dispatch-design.md#8-垂直切片5-pr-实施计划与验收) |
| **试用反馈体验打磨（UX & 流式）** ✅ | `harn-agent` + `harn-daemon` + `apps/web` | ✅ 切片 1：Codex 权限四档显式重设计（去 `own`，改为 `read-only` / `workspace-write` / `auto`（默认，Approve for me） / `full-access`）及各 Agent 驱动默认受控自动审批档位统一（Agy/Qwen 默认 `auto`、Cursor 默认 `agent`，新增驱动在预设内强制显式声明）；✅ 切片 2：Turn 页脚去 `Timing & usage` 合并弹窗与 `delta` 术语、顶栏 `Turn X of Y ▾` 替换为侧边小横条（Turn Tick Rail）、子线程 `Earlier work · N` 排布清理及草稿菜单 `Escape` 修复；✅ 切片 3：全链路打点确认 `harnd` 落盘与转发 `< 5ms`（后端保持不变），前端实现自适应单时钟流式揭示（`350ms` 窗口、`60ms` 基线与主线程耗时退让、`remend` 尾块补全、`remark-cjk-friendly`、增量分块、`300ms` 按词渐显与选区保持，覆盖 `final`/`commentary`）、`pace` / `revealFromStart` / `snapshotGen` 门控与即时回落、`WorkRail` 即时输出 + `110ms` 主工具尾流高度过渡 / `100ms` 思考预览淡入，保持直接追底。（多平台共存下的 `harn_workers` 路由策略另行讨论，暂缓。） | 详见 [harn-architecture.md §4.1](harn-architecture.md#41-异构计算单元层harn-agent) 与 [harn-conversation-ux-spec.md §4.4 / §5.2](harn-conversation-ux-spec.md#44-最终答复markdown本轮改动条与页脚) |
| **Agy / ACP 适配（A5 / 切片 B）** ✅ | `harn-protocol` + `harn-agent` + `harn-daemon` + `harn-cli` + `apps/web` | `AcpDialect` 底座（仅 `Agy` 开启非零 `usage_update` 步末 flush、`invoke_subagent` 归类为 `SubAgent`、`<childUuid>:` 转发子工具过滤且保留权限提升后的完成态追踪；全部 ACP 驱动支持标准 `messageId` 切分）；有界去重 ASCII 白名单 drift 诊断；握手声明并接入 `elicitation.form` 问答（`QuestionItem.allow_multiple` 多选、TS 绑定同步、敏感字段识别与 `SecretRedactor` 联动）；`Agy` Stop 后重启运行时（含卡死取消超时强杀，以及 `stream.rs` 与 `decisions.rs` 兜底路径在暴露 `Idle` 前驱逐并关闭旧会话槽位）；前端 10 s 静默回落 `Waiting for agent` 与单次定时器隐藏流式光标；新增 `agy 1.5.31` 脱敏 25 帧回放（`acp_agy_1_5_31_subagent.ndjson`）。明确不做本地 `brain/` 轮询或 SQLite/protobuf 读取；已通过自动化、离线回放与 `agy 1.5.32` 真机 Web 端到端验收（`elicitation/create` 表单问答与 Stop 后 `session/resume` 续发；敏感字段、`decline`、卡死取消超时强杀与 `Caller` 兜底仍由离线/mock 覆盖）。 | 详见 [harn-agy-acp-plan.md A5](harn-agy-acp-plan.md#a5--方言底座elicitationform-问答与中断后重启) 与 [harn-conversation-ux-spec.md §4.2 / §5.1](harn-conversation-ux-spec.md#42-单槽位活跃状态条消灭空白卡死感) |
| **工作区生命周期（PR 1）与空闲线程删除（PR 2）** ✅ | `harn-protocol` + `harn-ledger` + `harn-store` + `harn-vcs` + `harn-daemon` + `harn-cli` + `apps/web` | **PR 1（`5b70bd3`）**：`VcsKind::GitBranch` 替换为 `ProjectFolder`（保留 `JjWorkspace`），`project.add` 接受 Git 仓库或普通目录并原子建唯一不可单删根工作区（`idx_workspaces_project_root`、`Project.root_workspace_id` 派生）；移除 `workspace.register_local` 与 `--no-worktree`；`workspace.create` 仅建 linked worktree（`NewWorktree` / `ExistingBranchWorktree`），支持 daemon 自动分支 `harn-<末10位>` 与开窗按需 `workspace.preflight_create`；拆分 `RemoveMode` 与 `WorkspaceChildPolicy`，`RemoveChildren`（`expected_descendant_ids`）与 `project.remove`（`expected_workspace_ids`）即使 `Force` 下也校验快照（`-32013`），`Safe` 拦截锁定 worktree 与子模块。<br>**PR 2（`87ab4e3`）**：`Store::delete_thread` 替换为 `Store::delete_idle_thread`，新增 `thread.delete`、`CatalogChangedNotification::ThreadRemoved`、`harn thread rm\|delete\|remove`、`UsageLedger::remove_thread` 与 Web `DeleteThreadModal`（标签右键 / Thread actions / `Mod+K`，默认聚焦 `Cancel`）；按选项 B 仅删空闲/`Ready`/`Error` 线程（拒绝活跃回合、非空队列、`running`/`claimed` 与未挂起 `Auto` 未交付 run；允许删挂起 `Auto` 或已结算 `Manual` 批次并提示丢弃未交付数），事务内解绑存活子线程、置空父批次 `worker_thread_id` 与批注 `sent_turn_id` 并跨端同步清理。 | 详见 [harn-architecture.md §3 / §4.3](harn-architecture.md#3-核心领域模型与-turso-存储设计) 与 [harn-worker-dispatch-design.md §5.4](harn-worker-dispatch-design.md#54-拒审空输出取消删除与无条件重启恢复)；全仓单测/集成测试与 Orca 真实浏览器 E2E 全绿 |
| **工作区与线程生命周期后续 Backlog（PR 3+）** | `harn-protocol` + `harn-vcs` + `harn-daemon` + `apps/web` | 明确延后项：首句发送时懒建 worktree（需改为按独立 draft ID 固定目标并处理分步失败复用）；`branch.list` 已有分支下拉（当前为手填文本框）；删除 worktree 时可选“已合并则顺手删本地分支”；项目级外部 Git worktree 自动发现开关（复用 `list_worktrees`）；删除运行中 / 有排队 / 有待交付批次的非空闲线程。*(明确不做 LLM 自动重写分支名。)* | 按需拆 PR 实施 |
| **`W2`（Worker Dispatch Slice 2）** ✅ | `harn-protocol` + `harn-store` + `harn-vcs` + `harn-daemon` + `harn-cli` + `apps/web` | **W2.1（`5461f54`）**：支持混合批次与幂等派发，`new_child` 从同批锁定的父工作区已提交 `HEAD` OID 创建隔离 worktree，批次入库前失败则回滚新建资源，完成后保留分支并在 Web（`WorkerBatchCard` / `WorkerBrief` / `WorkerWake`）展示分支与有界变更摘要；Web 设置页随后拆出独立的 `Settings → Workers`（`WorkersSettingsSection`）按驱动分组展示双说明与开关。<br>**W2.2（`9b44df8`）**：`harn worker list \| dispatch \| status \| cancel` 均支持 `--json`，`dispatch` 支持单任务参数或通过 `--tasks-file <path\|->` 从文件或标准输入读取规范 `WorkerTaskSpec[]`。 | 详见 [harn-worker-dispatch-design.md §8 Slice 2](harn-worker-dispatch-design.md#8-垂直切片5-pr-实施计划与验收) |

---

### 最终收口（1 步）

| 子切片 | 范围 | 核心交付与验收 |
| :--- | :--- | :--- |
| **`C1`** | 全仓回归与压测 | 按 [harn-mvp-spec.md](harn-mvp-spec.md) §4 逐条验收并固化全部 **9 类异常态** 回归用例；实测本地/SSH 远端各 5 个活跃 Worktree 下 `harnd` 常驻内存 < 50 MB、远端 cgroup OOM 不影响 SSH 连接与其他工作区。 |

---

## 第三部分：工程约束与工具配置归口

仓库级工程约束不再在本文档重复抄录，直接以根目录配置文件为准：
- **Lint 与模块风格（`mod_module_files` / `unwrap_used` 等）**：见 [Cargo.toml](../../Cargo.toml) 与 [clippy.toml](../../clippy.toml)。
- **校验命令与通用 Rust 设计品味**：见 [AGENTS.md](../../AGENTS.md)。
