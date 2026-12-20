# Harn 全产品领域抽象与重构计划（Domain Refactor Plan）

> **更新日期**：2026-12-15（**历史重构快照**；2026-12-20 同步进度状态与行号锚点） · **进度**：Tier 1（`R1` `a0466ee`/`6abe9e7`、`R2` `94ed6c5`、`R3` `9bf70d0`、`R3.5` `ab2a09f`、`R4` `2ebffc1`）与 Tier 2（`T2.1` `307a7b8`、`T2.2` `1c1a638`、`T2.3` `5c39c69`、`T2.4` `8b69d8b`）全部完成，随后完成 `d0bed2d`..`add78d6` 加固。后续 `W1`、`36fbc8a`、`5b70bd3`、`87ab4e3`、`W2`（`5461f54`/`9b44df8`）均已合入，文中行数/字段数/变体数均为当时里程碑快照，不再持续同步，实时状态以当前代码为准。
> **前置定位**：Worker Dispatch（Slice 1 / Slice 2）实施前的轻量地基重构
> **关联文档**：[系统架构](harn-architecture.md) · [跨 Agent Worker 派发设计](harn-worker-dispatch-design.md) · [Spike 4 实测报告](../spikes/spike4-worker-dispatch.md) · [对话交互规格](harn-conversation-ux-spec.md) · [工程规范](../../AGENTS.md)

---

## 1. 重构原则与 Crate 边界结论

### 1.1 轻量领域建模准则（Rust 风格）

当前底层能力 crate（`harn-protocol`、`harn-vcs`、`harn-store`、`harn-ledger`、`harn-agent`）、`harn-daemon/src/{runtime,rpc,workspace,annotations}/`、`harn-cli` 与 `apps/web` 核心状态/视图模块均已完成地基重构、模块拆分与瘦身（[runtime.rs](../../crates/harn-daemon/src/runtime.rs) 由 4,445 行 / 25 字段经 Tier 2 收至 3,551 行 / 13 字段，并在 `d0bed2d`..`3df95ae` 拆出 `runtime/turn/` 与 `stream_hub.rs` 后收至 676 行 / 15 字段；[workbenchController.ts](../../apps/web/src/state/workbenchController.ts) 2,155→1,715 行、[DiffPane.tsx](../../apps/web/src/components/panel/DiffPane.tsx) 2,138→1,104 行、[WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx) 1,427→571 行后经 `add78d6` 内聚 `ReadingViewport` 为 642 行）。

本次重构遵循 Rust 社区共识的**轻量领域建模**（对齐 *Effective Rust*、*Rust API Guidelines*、*Microsoft Pragmatic Rust Guidelines* 与 [AGENTS.md](../../AGENTS.md)），**拒绝 Java 式的 OOP 抽象膨胀**：

1. **让非法状态无法表示（Make invalid states unrepresentable）**：优先使用带数据 `enum`、语义 newtype 与一次性校验构造器，消灭跨端 `serde_json::Value`、`""` 哨兵和松散平行 `Option`。
2. **私有字段 + 小结构体收口不变量（Encapsulate invariants by ownership）**：像现有 [HealthProbeCache](../../crates/harn-daemon/src/runtime/health_cache.rs) 与 [AccountHomes](../../crates/harn-ledger/src/isolation.rs) 一样，将必须协同加锁、校验与清理的状态收进独立小 `struct`（如 `ThreadRuntime`、`ProjectionHub`、`Quotas`、`WorkspaceGuards`、`WorktreePaths`），利用 Rust 模块私有性与借用检查器守住边界，不裸挂到 `DaemonRuntime`。
3. **单一真相源（SSOT）**：线协议与纯状态跃迁/谓词归 `harn-protocol`，持久化状态归 `harn-store`，厂商能力与模式映射归 `harn-agent`，前端与 CLI 只做渲染与交互，不在内存建影子状态也不在多端重复业务判断。
4. **应用代码偏向具体类型，不造虚 Trait**：只为真正的多态后端（如 `AgentDriver`、`WorkspaceVcs`、`Store`）定义 Trait；编排与领域模块全部使用具体结构体与纯函数，避免 `*Service` / `*Manager` / `*Factory` 伪抽象。

### 1.2 Crate 边界结论（保持当前 7 个 Crate，重整 `harn-daemon` 内部模块）

当前 Cargo workspace 的 7 个 crate 依赖图扁平且无循环：

```text
                           harn-protocol (纯线协议 DTO / 值类型 / opt-in framing)
            ┌──────────────┬──────────────┬──────────────┬──────────────┬──────────────┐
            ▼              ▼              ▼              ▼              ▼              ▼
       harn-ledger     harn-store     harn-vcs      harn-agent      harn-cli     apps/web (ts-rs)
            └──────────────┴──────┬───────┴──────────────┘
                                  ▼
                             harn-daemon (组合根与运行时编排)
```

- **保持 7 个 crate 不增不减**：底层能力 crate 职责清晰且编译快；直到未来引入独立外部子系统（如 `harn-preview` 预览进程管理或独立 SSH 隧道传输）前，不再拆分新 crate。
- **`harn-protocol` 中的 `project` / `workspace` / `thread` 本质是线协议契约**：供 `harnd`、`harn` CLI 与 `apps/web` 三端共享，天然保持为无 IO 的薄 DTO + 纯值谓词（如 `ThreadStatus` 跃迁、`VcsKind::is_managed_worktree()`）。
- **核心整改在 `harn-daemon/src/` 内部**：将占 daemon 62% 代码量的 3 个大文件按领域拆成私有封装清晰的子模块：
  - `runtime/`（`thread_runtime.rs`、`projection_hub.rs`、`quotas.rs`、`health_cache.rs`、`queue.rs`，以及后续 `d0bed2d` / `fe88da6` 拆出/新增的 `mapping.rs`、`providers.rs`、`threads.rs`、`stream_hub.rs`、`turn.rs` 与 `turn/{launch,decisions,stream}.rs`；另 `rpc.rs` 已拆出 `rpc/dispatch.rs`）—— R2 与后续拆分 ✅ 已落地；
  - `workspace/`（`paths.rs`、`removal.rs`、`guards.rs`、`fs.rs` + `workspace.rs`）—— R4 ✅ 已落地（**不单拆 `harn-workspace` crate**，避免跨 `store`/`vcs`/`agent`/`EventBus` 强造回调 Trait）；
  - `annotations/`（`anchor.rs`、`batch_prompt.rs` + `annotations.rs`）—— T2.1 ✅ 已落地。
- **底层能力 crate 已彻底平级**：T2.3 已将 `IsolatedLaunchSpec` 归位至 [crates/harn-agent/src/isolation.rs](../../crates/harn-agent/src/isolation.rs)，切断了 `harn-agent -> harn-ledger` 单点依赖边，四个底层能力 crate 现仅依赖 `harn-protocol`。

---

## 2. Tier 1：Worker Dispatch 前置地基重构（5 个独立可验证批次）

| 批次 | 主题 | 状态 | 基线提交 |
| --- | --- | --- | --- |
| **R1** | 规范事件载荷强类型化 & 共享 `BoundedLineReader` | ✅ 已完成 | `a0466ee`（另 `6abe9e7` 完成去里程碑测试命名与 pedantic 清理） |
| **R2** | `DaemonRuntime` 核心状态拆解 & `harn-store` 写路径硬化 | ✅ 已完成 | `94ed6c5` |
| **R3** | 厂商能力单一真相、5 个线上 Bug 修复与底层安全硬化 | ✅ 已完成 | `9bf70d0` |
| **R3.5** | 一等 `DriverKind::{Codex, Agy, Qwen, Cursor}` 枚举收口（移除 `Custom ACP` 与 `acp_registry_id`） | ✅ 已完成 | `ab2a09f` |
| **R4** | `Workspace` 领域模块收口（路径、删除计划、并发守卫、Diff/FS 与可复用创建原语） | ✅ 已完成 | `2ebffc1` |

### 批次 R1 ✅ · 规范事件载荷强类型化 & 跨 Crate 帧读取收口（已完成）
- **`harn-protocol`**：提升 `ToolCallKind` / `CommandAction` / `ToolCallStatus` / `ToolCallInput`；新增 [event.rs](../../crates/harn-protocol/src/event.rs) 定义 17-variant tagged `EventPayload` 并 flatten 到 `ThreadEvent` / `EventAppendedNotification`，统一 `ErrorEvent`、`ApprovalResolvedEvent`（`User` / `Provider`）及必填 `QuestionAskedEvent.is_blocking`；新增 opt-in feature `framing`（正常依赖严格仅含 `tokio/io-util`）提供 cancel-safe `BoundedLineReader<R>`（[framing.rs](../../crates/harn-protocol/src/framing.rs)），删除 3 份重复实现。
- **`harn-store` / `harn-daemon`**：存储边界按 `EventPayload` 编解码校验，消除 `runtime.rs` 中事件 `json!({})` 拼装与自解析 JSON；`BroadcastEnvelope.message` 包装为 `Arc<BroadcastMessage>` 减少扇出拷贝。
- **`harn-cli` & `apps/web`**：CLI 全面切换强类型渲染（完整展示权限审批 `requested`/`cwd`/`grant_root`、提问 `id`/选项/标记及按 `turn_id` 去重的工具输出），补齐 `follow_stop_outcome` 与格式化单测；Web 删除 `eventPayloads.ts`（494 行）并切换生成的 [protocol.ts](../../apps/web/src/generated/protocol.ts)。

### 批次 R2 ✅ · `DaemonRuntime` 核心状态拆解 & `harn-store` 写路径硬化（已完成）
- **`harn-protocol`**：将 `ThreadStatus` 合法跃迁表及谓词（`as_str`、`is_launchable`、`active_turn_id`、`validate_transition`、`ThreadTransitionError`）提升至 [harn-protocol/src/domain.rs](../../crates/harn-protocol/src/domain.rs) 作为单一真相源。
- **`harn-store`**：引入 `ThreadTransitionCommit` 统一状态+事件+队列的原子提交接口；将 [turso_store/writer.rs](../../crates/harn-store/src/turso_store/writer.rs) 的 `WriteCommand` 拆分为嵌套穷尽子枚举（`CatalogWrite` / `ThreadWrite` / `AnnotationWrite`，`W1` 增 `WorkerWrite`，现位于 `turso_store/writer/{catalog,thread,annotation,worker}.rs`），零 catch-all 分支。
- **`harn-agent`**：新增共享 `CodexDriver::probe` 与轻量 3 帧 `CodexDriver::refresh_quota`（`initialize` → `initialized` → `account/rateLimits/read`）及回归测试。
- **`harn-daemon`**：
  - 拆分 [thread_runtime.rs](../../crates/harn-daemon/src/runtime/thread_runtime.rs)（`ThreadRuntime` + 强类型 `ActiveTurnPhase::Launching { launch_done } | Streaming { decisions: PendingDecisionQueue }`）、[projection_hub.rs](../../crates/harn-daemon/src/runtime/projection_hub.rs)（`ProjectionHub` + 按持锁类型特化的 `Publication<'a, Order>`）与 [quotas.rs](../../crates/harn-daemon/src/runtime/quotas.rs)（`Quotas` + `join_all` 并发刷新与 ticket 保序）；
  - 移除 `Idle | Error` 跃迁时的隐藏自动暂停副作用，改为显式 `QueueMutation::{Unchanged, Replace(ThreadQueue), Pause}`，并清零 `runtime.rs` 当时全部 5 处 `#[expect(clippy::too_many_arguments)]`（*注：后续 `DaemonRuntime::initialize` 因传入绑定 socket 现有 1 处*）。

### 批次 R3 ✅ · 厂商能力单一真相、5 个线上 Bug 修复与底层安全硬化（已完成）
- **厂商预设与能力表收口（`harn-agent` → `harn-protocol` → `harn-daemon` / `apps/web`）**：
  - 在 [crates/harn-agent/src/acp/config.rs](../../crates/harn-agent/src/acp/config.rs) 收口唯一 `AcpVendorPreset` 表，在 `AgentDriver` 暴露同步的 `DriverInstanceProfile`（删除 0 生产调用的 `AgentDriver::capabilities()` / `DriverCapabilities`），彻底清零当时 `harn-daemon/src/` 中的 `"agy"` 与 `DriverKind` 业务分支（*注：后续 `W1` 在 `runtime/workers/policy.rs` 与 `runtime/workers.rs` 引入少量 `DriverKind` 评审模式分支*）；
  - 在 [crates/harn-protocol/src/provider.rs](../../crates/harn-protocol/src/provider.rs) 新增 `ProviderQuotaSupport`（`None` / `IncludedInHealthProbe` / `Independent`）并在 `DriverHealth` / `ProviderHealthStatus::Healthy` 暴露 `quota_support`、`supports_per_model_effort_probe` 与 `supports_system_prompt_append`，重新生成 [protocol.ts](../../apps/web/src/generated/protocol.ts)，驱动 [ProvidersSettingsSection.tsx](../../apps/web/src/components/modals/settings/ProvidersSettingsSection.tsx) 与 [WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx) 移除所有 `"agy"` 业务分支。
- **5 个线上 Bug 全部修复并补齐回归测试**：
  1. [crates/harn-agent/src/acp/driver.rs](../../crates/harn-agent/src/acp/driver.rs)：优先调用同步确认的 ACP v1 `session/set_config_option(Mode)`（响应缺失 `configOptions` 时 fail-closed），未声明时回退 `session/set_mode`，`SessionStartKind::Resumed`（`resume`/`load`）后无条件重设并验证模式；
  2. [crates/harn-agent/src/acp/turn.rs](../../crates/harn-agent/src/acp/turn.rs)：`ApprovalDecision::AllowSession` 仅匹配 `AllowSession` → `AllowOnce`，绝不提权映射到持久化 `AllowAlways`；
  3. [useStageComposerConfig.ts](../../apps/web/src/components/stage/useStageComposerConfig.ts#L121-L125)（原 `WorkspaceStage.tsx`）与 [HandOffModal.tsx](../../apps/web/src/components/modals/HandOffModal.tsx#L44-L49)：移除前端对 Codex 默认模式硬改 `"ask"` 的覆盖，统一以 driver 声明的 `default_permission_mode` 为准；
  4. [InlineDecisionCard.tsx](../../apps/web/src/components/stage/InlineDecisionCard.tsx)、[timelineProjection.ts](../../apps/web/src/state/timelineProjection.ts)、[WorkRail.tsx](../../apps/web/src/components/stage/WorkRail.tsx) 与 [approval.ts](../../apps/web/src/lib/approval.ts)：`deny_always` / `cancel_turn` 保留原 `option_id`，依据 `ApprovalOption.kind` + `label` 归类审计结果与拒绝提示（跨分页缺失原请求时诚实显示 `unknown`）；
  5. [threadAttention.ts](../../apps/web/src/lib/threadAttention.ts) 与 [workbenchController.ts](../../apps/web/src/state/workbenchController.ts)：抽离纯函数 `nextAttentionThread` 修复 `Mod+J` 仅在 2 个线程间乒乓循环的 Bug。
- **进程组、Translator 与 MCP 凭据硬化**：
  - 将 `ProcessGroupChild`（`WNOWAIT` PGID 锁定 + 子孙进程清扫）提升至 [crates/harn-agent/src/io.rs](../../crates/harn-agent/src/io.rs) 并由 ACP [transport.rs](../../crates/harn-agent/src/acp/transport.rs) 复用（补齐 Linux 子进程清扫测试）；
  - 将 `CodexTranslator` 9 个单回合字段归组为 `TurnTranslationState`（随 `turn/completed` 重置，保留会话级 `synthetic_compaction_seq`）；
  - 新增统一前置校验 [crates/harn-agent/src/mcp.rs](../../crates/harn-agent/src/mcp.rs)，Codex stdio MCP 密钥改由子进程 `.env(...)` + `env_vars=[...]` 传递（无条件保留 `CODEX_HOME` 禁止覆盖），`load_project_mcp_servers` 对损坏的 `projects.shared_config_json` 记录脱敏 warning（仅记 `classify()`/行列号）。

### 批次 R3.5 ✅ · 一等 `DriverKind::{Codex, Agy, Qwen, Cursor}` 枚举收口（已完成）
- **产品决策**：取消通用 `Custom ACP` 逃生舱与未实测的 `OpenCode` 预设，对每个受支持 Agent 做显式一等适配；ACP 下沉为 `harn-agent` 内部共享传输与状态机底座。
- **`harn-protocol` / `harn-store` / `harn-ledger`**：`DriverKind` 升级为 `{ Codex, Agy, Qwen, Cursor }`，彻底删除 `DriverKind::Acp` 与 `acp_registry_id` 字段/数据库列，收紧 `provider_instances.driver_kind` CHECK 约束，并将 `Agy | Qwen | Cursor` 显式接入 `HOME`/`XDG_*` 账号隔离与跨驱动配额隔离。
- **`harn-agent` / `harn-daemon` / `harn-cli`**：新增 ACP 专用枚举 `AcpAgent::{Agy, Qwen, Cursor}` 让非法 `AcpDriver` 不可构造；`AcpVendorPreset::for_agent` 改为穷尽 `const fn`，移除 `shell-words` 直接依赖与 CLI `--acp-id` 参数；`DriverRegistry::default_live` 显式挂载 4 个一等驱动。
- **`apps/web`**：新增 [driver.ts](../../apps/web/src/lib/driver.ts) 统一展示名与协议特性，清理 [AddProviderView.tsx](../../apps/web/src/components/modals/settings/AddProviderView.tsx) 中的 `Custom ACP`/`OpenCode` 及命令输入框，保留 `Agy`/`Qwen`/`Cursor` 的 XDG 登录前缀与会话级 effort 继承。

### 批次 R4 ✅ · `Workspace` 领域模块收口（已完成）
- **`harn-protocol`**：在 [domain.rs](../../crates/harn-protocol/src/domain.rs) 新增 `VcsKind::is_managed_worktree()`，清零 `harn-daemon` 中散落的 `== VcsKind::GitWorktree` 判断。
- **`harn-vcs`**：在 [vcs.rs](../../crates/harn-vcs/src/vcs.rs#L250-L253) 与 [git.rs](../../crates/harn-vcs/src/git.rs#L213-L229) 新增 `WorkspaceVcs::ensure_workspace_root`，彻底消除 daemon 层直接探测 `.git` 目录布局的越界耦合。
- **`harn-daemon/src/workspace/`（替代已删除的 `workspace_lifecycle.rs`）**：
  - [workspace/paths.rs](../../crates/harn-daemon/src/workspace/paths.rs)（`WorktreePaths`）：私有封装 `worktrees_dir`、路径安全分段校验与 branch slug 化，复用 [config.rs](../../crates/harn-daemon/src/config.rs#L225-L253) 的 `0o700` 目录创建/加固，并在 `workspace.remove`、失败创建与 DB 回滚路径补齐空项目目录回收；
  - [workspace/removal.rs](../../crates/harn-daemon/src/workspace/removal.rs)（`WorkspaceRemovalPlan`）：纯值对象 + Kahn 叶子优先拓扑排序（含防环兜底），分离 RPC 响应顺序与叶子优先删除顺序，修复 `project.remove` 删除多级子 worktree 时的顺序 Bug，同时保留 `project.remove` 的单条 `delete_project` 原子级联删除；
  - [workspace/guards.rs](../../crates/harn-daemon/src/workspace/guards.rs)（`WorkspaceGuards`）：私有收口原 `DaemonRuntime` 裸挂的 `project_locks`、`removing_workspaces`、`annotation_locks`（`DaemonRuntime` 从 16 字段收口至 13 字段），`RemovingWorkspacesGuard<'a>` 借用 `&'a ProjectLockGuard` 守住并发不变量，并通过 `lock_annotations_if_active` 补齐 [annotations.rs](../../crates/harn-daemon/src/annotations.rs)（原 `diff_annotations.rs`）中 `annotation.update`、`annotation.delete` 与 `annotation.list(Live)` 的删除态守卫；
  - [workspace/fs.rs](../../crates/harn-daemon/src/workspace/fs.rs)（`WorkspaceFs`）：从原 `diff_annotations.rs` 迁出共享 `diff` 管道与受限文本读取 `read_text_lines_contained`；
  - [workspace.rs](../../crates/harn-daemon/src/workspace.rs)：汇总 `project.*` / `workspace.*` / `workspace.diff` 编排与 `Workspaces` 聚合体，当时抽出支持 `base_ref_override` 的 `provision_child_worktree` 与 `ChildWorktreeProvisionRequest`（注：已在 `W2.1` 重构为共享纯磁盘创建 helper 并移除旧符号）。

---

## 3. Tier 2：领域深化与全栈瘦身（4 个独立可验证批次）

| 批次 | 主题 | 状态 | 基线提交 |
| --- | --- | --- | --- |
| **T2.1** | 批注领域模块收口（`annotations/` 拆分、值类型、状态机 SSOT 与存储层校验） | ✅ 已完成 | `307a7b8` |
| **T2.2** | 协议 DTO 强类型化 & 配额可用性 SSOT（集中一次全栈 Breaking Wire 批次） | ✅ 已完成 | `1c1a638` |
| **T2.3** | Rust 底层硬化与卫生收口（账号隔离归位与 TOCTOU 修复、`AcpSession` 有界通道、`ThreadQueue`、`harn-cli`） | ✅ 已完成 | `5c39c69` |
| **T2.4** | Web 客户端大文件瘦身（`catalogReducer`、`workbenchController`、`DiffAnnotationsStore`、`DiffPane`、`WorkspaceStage`） | ✅ 已完成 | `8b69d8b` |

1. **T2.1 ✅ · 批注模块收口（已完成）**：
   - 删除 `diff_annotations.rs`，拆为 [annotations.rs](../../crates/harn-daemon/src/annotations.rs)（659 行）+ [annotations/anchor.rs](../../crates/harn-daemon/src/annotations/anchor.rs)（`ReconcileCache<'a>` 直接持 `&dyn WorkspaceVcs` 脱离 `DaemonRuntime`）+ [annotations/batch_prompt.rs](../../crates/harn-daemon/src/annotations/batch_prompt.rs)（158 行）；
   - 引入 `LineRange` / `RepoRelativePath` / `AnchorTarget` 与具名 `OldSideCandidate`，全库清零 `#[expect(clippy::too_many_arguments)]` 与 5 元组，并删除只写不读的 `AnnotationAnchor.scope`；
   - 在 [annotation.rs](../../crates/harn-protocol/src/annotation.rs#L105-L133) 沉淀 `AnnotationStatus::validate_transition` 与 `AnnotationTransitionError`（Rust-only，零线协议改动），泛化 [StoreError::InvalidStateTransition](../../crates/harn-store/src/error.rs#L17-L26) 并在 [turso_store/writer/annotation.rs](../../crates/harn-store/src/turso_store/writer/annotation.rs) 事务内兜底校验。
2. **T2.2 ✅ · 协议 DTO 强类型化 & 配额可用性 SSOT（已完成）**：
   - `ModelInfo` 三个松散 effort 字段收口为 `ReasoningEffortCatalog::{RequiresModelProbe, Unsupported, Supported { options, default }}`，同步删除冗余布尔 `supports_per_model_effort_probe`；
   - `Thread.{model_id, permission_mode}` 去掉 `""` 哨兵改 `Option<String>`（同步 `0001_init.sql` 不可为空串的 `CHECK` 约束、`harn-store`、`SessionStartSpec`、`harn-cli` 与 `apps/web`），ACP 在 agent 未声明任何权限模式时对显式 `permission_mode: Some(...)` fail-closed 拒绝；
   - `PromptAttachment` 收敛为带 `kind` tag 的枚举（`dom` / `diff_note` / `file` / `quote` / `paste`），前端直接消费 `PromptAttachment` 并退役 `ComposerChip` 镜像层；
   - 将 `QuotaAvailability`（含 `earliest_reset_at_ms`）提升至 `harn-protocol` 并随快照/事件下发，`Quotas::mark_rate_limited` 实时记录限流状态并广播 `BroadcastMessage::QuotaUpdated`（`quota.updated`），退役 `apps/web/src/lib/quota.ts`。
3. **T2.3 ✅ · Rust 底层硬化与卫生收口（已完成）**：
   - 账号隔离归位与安全硬化：将 `IsolatedLaunchSpec` / `LaunchEnvVar` 迁入 [crates/harn-agent/src/isolation.rs](../../crates/harn-agent/src/isolation.rs) 并由 ACP 与 Codex 共用，彻底切断 `harn-agent -> harn-ledger` 依赖；将 `runtime.rs` 的 `prepare_custom_account_home` 合并为 [AccountHomes::prepare_isolation](../../crates/harn-ledger/src/isolation.rs#L215-L236)（去除尾随 `/` 防绕过 `O_NOFOLLOW`），Unix 下改用 `rustix` `O_DIRECTORY | O_NOFOLLOW` + `fchmod` 零 `unsafe` 修复 symlink `chmod` TOCTOU；
   - 有界 `AcpSession` 背压：在 [crates/harn-agent/src/acp/session.rs](../../crates/harn-agent/src/acp/session.rs) 与 [turn.rs](../../crates/harn-agent/src/acp/turn.rs) 对齐 `CodexSession` 的有界通道（`256`）+ `VecDeque` 缓冲上限（`1024`）+ `biased;` `select!`，并统一 `DriverError::TurnAlreadyActive`；
   - 纯函数 `ThreadQueue` 与嵌套 `harn-cli`：在 [crates/harn-daemon/src/runtime/queue.rs](../../crates/harn-daemon/src/runtime/queue.rs) 抽出 `apply_queue_action` / `QueueMutationOutcome` 并修复 4 个校验/幂等/错误码 Bug；在 [crates/harn-cli/src/cli.rs](../../crates/harn-cli/src/cli.rs) 与 [main.rs](../../crates/harn-cli/src/main.rs) 将扁平 21-variant `Command` 嵌套为 `Command::Run(RunCommand { format, socket, action })`，静态清零 `main.rs` 4 处 `unreachable!()`。
   - *已评估跳过*：`ProjectSharedConfig`（无配置写入 RPC 前不值得跨 crate 升格）与 `KeyedAsyncLocks<K>`（仅 3 处且 prune 语义不同，收益不足以抵消抽象间接）。
4. **T2.4 ✅ · Web 客户端大文件瘦身（已完成）**：
   - [catalogReducer.ts](../../apps/web/src/state/catalogReducer.ts) 直接返回 `CatalogTransition { state, removed }` 消除 `workbenchController.ts` 双份删除集合计算；抽离 [providerHealthStore.ts](../../apps/web/src/state/providerHealthStore.ts)（含 4 项单测），并将乐观发消息状态机归还 [threadStreamStore.ts](../../apps/web/src/state/threadStreamStore.ts)（私有化 12 个内部微操作，[workbenchController.ts](../../apps/web/src/state/workbenchController.ts) 2,155→1,702 行）；
   - 将 `pendingScrollRestore` / `pendingTurnJump` 从 [diffAnnotationsStore.ts](../../apps/web/src/state/diffAnnotationsStore.ts)（799→726 行）迁回控制器，修复线程删除漏清理 `pendingScrollRestore` 并补齐回归测试；
   - [DiffPane.tsx](../../apps/web/src/components/panel/DiffPane.tsx)（2,138→1,104 行）拆出 `apps/web/src/components/panel/diff/` 下的 `diffAnchorUtils.ts` / `DiffPaneHeader.tsx` / `DiffTargetBanner.tsx` / `DiffFileCard.tsx` 并修正旧路径注释；[WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx)（1,427→571 行）拆出 `useStageComposerConfig.ts` / `useStageScroll.ts` / `StageEmptyStates.tsx`。

---

## 4. Tier 3：保持现状、设计反模式与现阶段延后项

### 4.1 现状良好，直接保留并作为模板
- `crates/harn-protocol/src/{event.rs, framing.rs}`（强类型 `EventPayload` 与 opt-in `tokio/io-util` cancel-safe `BoundedLineReader`；`ToolAutoReview` / `ApprovalOption` 位于 `crates/harn-protocol/src/agent.rs`）
- `crates/harn-vcs`（`WorkspaceVcs` / `GitVcs` / `git/{porcelain,refs,worktree,diff}.rs` / `diff/{fingerprint,numstat,unified,untracked}.rs`）
- `crates/harn-ledger`（`QuotaTracker` / `UsageLedger` / `AccountHomes` 路径 containment）
- `crates/harn-agent` 核心边界（object-safe `AgentDriver` / `AgentSession`、`AcpAgent` / `AcpVendorPreset`、`DriverInstanceProfile`、共享 `ProcessGroupChild` 与 `validate_mcp_servers`、`CodexPermissionMode` / `CodexExpectedPermissions`、`codex/{protocol,translator}/`、`TurnTranslationState`、`SecretRedactor`、`StderrDrainer`、`watch::Receiver` 模型推送）
- `crates/harn-daemon` 现有小结构体与子模块（`ThreadRuntime`、`ProjectionHub`、`StreamHub`、`Quotas`、`runtime/turn/{launch,decisions,stream}.rs`、`rpc/dispatch.rs`、`Workspaces` / `WorktreePaths` / `WorkspaceRemovalPlan` / `WorkspaceGuards` / `WorkspaceFs`、`HealthProbeCache` + `ProbeFlightToken`、`DriverRegistry`、`EventBus`、`ConnectionSubscription`、`ConnectionPhase`、`DaemonConfig`、`fs_browse.rs`）
- `crates/harn-store`（独立写线程 + group-commit + `turso_store/{pool,reads}.rs` + `turso_store/writer/{catalog,thread,annotation,worker}.rs`、SQL 派生 `FocusCounts`、5 态 `ThreadStatus` 与 5 列编解码、`New*`/`*Record` 与 DTO 分离）
- `crates/harn-cli`（具体 `DaemonClient`、超时分层、clap newtype 参数、强类型 `format.rs`）
- `apps/web`（`catalogReducer.ts`、`providerHealthStore.ts`、`driver.ts`、`threadAttention.ts`、`approval.ts`、`useSidePanes.ts`、`wsTransport.ts`、`TimelineProjectionCache` CoW、`toolSummary.ts`、`workTrace.ts`、`capturedPatch.ts`、`diffTarget.ts`、`ToolReviewNote.tsx`、`LiveStatusBar.tsx`）

### 4.2 设计反模式（原则上不引入）
- 不单拆 `harn-workspace` crate，也不造 `WorkspaceManager` / `WorkspaceService` / `ProjectService` / `ReconcileStrategy` / `DaemonClient` 等单实现虚 Trait（除非未来真正出现第二个实现）；
- 不在内存中建 `Workspace` 或 `FocusManager` 影子状态对象（Turso 为唯一真相源，内存仅持锁、`removing_workspaces` 守卫与运行中会话状态）；
- 不造跨厂商统一 `HarnPermissionMode` 枚举（Spike 2/4 已证明各家语义不可通约）；
- 不造 `trait AcpVendorAdapter` 包装 `acp/turn.rs` 内的防御性 JSON 字段兼容；
- 不强行把 Codex `QuotaBucket` 与 Agy `ModelQuotaGroup` 揉成有损通用配额 Trait；
- 不重写 Web 为 Redux 或多层 React Context（现有纯 TS 外部 store + `useSyncExternalStore` 已更轻更快）。

### 4.3 现阶段延后（待对应 Gate 或真实瓶颈出现再做）
- **未开工的路线图概念（Gate 3b / 3c / 4）**：SSH `Environment`、`Checkpoint`、`ArtifactStore`、`HandoffPacket`、`harn-preview` 均为规划内产品功能，但不提前建空 crate 或占位 Trait，待各 Gate 正式开工时直接落具体实现；
- **`turns` 数据库表与每线程 Actor**：现阶段从规范事件流投影 `Turn` 并由 `ThreadRuntime` 管并发已足够简单且无性能瓶颈；若未来出现全库级 Turn 聚合 SQL 需求或单机高并发线程锁竞争，再按需演进。

---

## 5. 执行顺序与验收门禁

**实施进度**：Tier 1（`R1`–`R4` ✅）与 Tier 2（`T2.1`–`T2.4` ✅）全部 9 个批次，以及 [Worker Dispatch Slice 1 / Slice 2](harn-worker-dispatch-design.md#8-垂直切片5-pr-实施计划与验收)（`W1` ✅ / `W2` ✅）均已完成。

每完成一个批次，必须全量通过 [AGENTS.md](../../AGENTS.md) 校验门禁（若修改 `harn-protocol` 先运行 `HARN_UPDATE_TS=1 cargo test -p harn-protocol`）：

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets -- -W clippy::pedantic -A clippy::too_many_lines -A clippy::assert_is_empty -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace
(cd apps/web && npm run typecheck && npm test && npm run build)
```
