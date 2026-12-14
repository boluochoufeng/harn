# Harn 全产品领域抽象与重构计划（Domain Refactor Plan）

> **更新日期**：2026-12-14 · **代码基线**：`ab2a09f`（`R1` `a0466ee`、`6abe9e7`；`R2` `94ed6c5`；`R3` `9bf70d0`；`R3.5` `ab2a09f`）
> **前置定位**：Worker Dispatch（Slice 1 / Slice 2）实施前的轻量地基重构
> **关联文档**：[系统架构](harn-architecture.md) · [跨 Agent Worker 派发设计](harn-worker-dispatch-design.md) · [Spike 4 实测报告](../spikes/spike4-worker-dispatch.md) · [对话交互规格](harn-conversation-ux-spec.md) · [工程规范](../../AGENTS.md)

---

## 1. 重构原则与 Crate 边界结论

### 1.1 轻量领域建模准则（Rust 风格）

当前底层能力 crate（`harn-protocol`、`harn-vcs`、`harn-store`、`harn-ledger`、`harn-agent` 核心边界）与 Web `catalogReducer.ts` 封装质量良好；剩余技术债集中在**应用编排层**的大文件与裸状态（[runtime.rs](../../crates/harn-daemon/src/runtime.rs) 3,721 行 / 16 字段，R2 前为 4,445 行 / 25 字段、[diff_annotations.rs](../../crates/harn-daemon/src/diff_annotations.rs) 2,240 行、[workspace_lifecycle.rs](../../crates/harn-daemon/src/workspace_lifecycle.rs) 1,034 行、[workbenchController.ts](../../apps/web/src/state/workbenchController.ts) 2,161 行、[DiffPane.tsx](../../apps/web/src/components/panel/DiffPane.tsx) 2,138 行）与 Workspace 领域职责分散。

本次重构遵循 Rust 社区共识的**轻量领域建模**（对齐 *Effective Rust*、*Rust API Guidelines*、*Microsoft Pragmatic Rust Guidelines* 与 [AGENTS.md](../../AGENTS.md)），**拒绝 Java 式的 OOP 抽象膨胀**：

1. **让非法状态无法表示（Make invalid states unrepresentable）**：优先使用带数据 `enum`、语义 newtype 与一次性校验构造器，消灭跨端 `serde_json::Value`、`""` 哨兵和松散平行 `Option`。
2. **私有字段 + 小结构体收口不变量（Encapsulate invariants by ownership）**：像现有 [HealthProbeCache](../../crates/harn-daemon/src/runtime/health_cache.rs) 与 [AccountHomes](../../crates/harn-ledger/src/isolation.rs) 一样，将必须协同加锁、校验与清理的状态收进独立小 `struct`（如 `ThreadRuntime`、`ProjectionHub`、`Quotas`、`WorkspaceGuards`、`WorktreePaths`），利用 Rust 模块私有性与借用检查器守住边界，不裸挂到 `DaemonRuntime`。
3. **单一真相源（SSOT）**：线协议与纯状态跃迁/谓词归 `harn-protocol`，持久化状态归 `harn-store`，厂商能力与模式映射归 `harn-agent`，前端与 CLI 只做渲染与交互，不在内存建影子状态也不在多端重复业务判断。
4. **应用代码偏向具体类型，不造虚 Trait**：只为真正的多态后端（如 `AgentDriver`、`WorkspaceVcs`、`Store`）定义 Trait；编排与领域模块全部使用具体结构体与纯函数，避免 `*Service` / `*Manager` / `*Factory` 伪抽象。

### 1.2 Crate 边界结论（保持当前 7 个 Crate，重整 `harn-daemon` 内部模块）

当前 Cargo workspace 的 7 个 crate 依赖图扁平且无循环：

```text
                       harn-protocol (纯线协议 DTO / 值类型 / opt-in framing)
            ┌──────────────┬──────────────┬──────────────┬──────────────┐
            ▼              ▼              ▼              ▼              ▼
       harn-ledger     harn-store     harn-vcs       harn-cli       apps/web (ts-rs)
            │              │              │
            ▼              │              │
        harn-agent         │              │
            └──────┬───────┴──────┬───────┘
                   ▼              ▼
                  harn-daemon (组合根与运行时编排)
```

- **保持 7 个 crate 不增不减**：底层能力 crate 职责清晰且编译快；直到未来引入独立外部子系统（如 `harn-preview` 预览进程管理或独立 SSH 隧道传输）前，不再拆分新 crate。
- **`harn-protocol` 中的 `project` / `workspace` / `thread` 本质是线协议契约**：供 `harnd`、`harn` CLI 与 `apps/web` 三端共享，天然保持为无 IO 的薄 DTO + 纯值谓词（如 `ThreadStatus` 跃迁、`VcsKind::is_managed_worktree()`）。
- **核心整改在 `harn-daemon/src/` 内部**：将占 daemon 62% 代码量的 3 个大文件按领域拆成私有封装清晰的子模块：
  - `runtime/`（`thread_runtime.rs`、`projection_hub.rs`、`quotas.rs`、`health_cache.rs`、`queue.rs`）—— R2 ✅ 已落地；
  - `workspace/`（`paths.rs`、`removal.rs`、`guards.rs`、`fs.rs` + `workspace.rs`）—— R4 落地（**不单拆 `harn-workspace` crate**，避免跨 `store`/`vcs`/`agent`/`EventBus` 强造回调 Trait）；
  - `annotations/`（`anchor.rs`、`batch_prompt.rs` + `annotations.rs`）—— Tier 2 落地。
- **已知轻量 crate 错位（留到 Tier 2 顺手收口）**：`harn-ledger/src/isolation.rs` 使 `harn-agent` 仅为了 `IsolatedLaunchSpec` 依赖整个 `harn-ledger`；后续统一账号隔离实现时将其归位以切断该边。

---

## 2. Tier 1：Worker Dispatch 前置地基重构（5 个独立可验证批次）

| 批次 | 主题 | 状态 | 基线提交 |
| --- | --- | --- | --- |
| **R1** | 规范事件载荷强类型化 & 共享 `BoundedLineReader` | ✅ 已完成 | `a0466ee`（另 `6abe9e7` 完成去里程碑测试命名与 pedantic 清理） |
| **R2** | `DaemonRuntime` 核心状态拆解 & `harn-store` 写路径硬化 | ✅ 已完成 | `94ed6c5` |
| **R3** | 厂商能力单一真相、5 个线上 Bug 修复与底层安全硬化 | ✅ 已完成 | `9bf70d0` |
| **R3.5** | 一等 `DriverKind::{Codex, Agy, Qwen, Cursor}` 枚举收口（移除 `Custom ACP` 与 `acp_registry_id`） | ✅ 已完成 | `ab2a09f` |
| **R4** | `Workspace` 领域模块收口（路径、删除计划、并发守卫、Diff/FS 与可复用创建原语） | ⏳ 待实施 | — |

### 批次 R1 ✅ · 规范事件载荷强类型化 & 跨 Crate 帧读取收口（已完成）
- **`harn-protocol`**：提升 `ToolCallKind` / `CommandAction` / `ToolCallStatus` / `ToolCallInput`；新增 [event.rs](../../crates/harn-protocol/src/event.rs) 定义 17-variant tagged `EventPayload` 并 flatten 到 `ThreadEvent` / `EventAppendedNotification`，统一 `ErrorEvent`、`ApprovalResolvedEvent`（`User` / `Provider`）及必填 `QuestionAskedEvent.is_blocking`；新增 opt-in feature `framing`（正常依赖严格仅含 `tokio/io-util`）提供 cancel-safe `BoundedLineReader<R>`（[framing.rs](../../crates/harn-protocol/src/framing.rs)），删除 3 份重复实现。
- **`harn-store` / `harn-daemon`**：存储边界按 `EventPayload` 编解码校验，消除 `runtime.rs` 中事件 `json!({})` 拼装与自解析 JSON；`BroadcastEnvelope.message` 包装为 `Arc<BroadcastMessage>` 减少扇出拷贝。
- **`harn-cli` & `apps/web`**：CLI 全面切换强类型渲染（完整展示权限审批 `requested`/`cwd`/`grant_root`、提问 `id`/选项/标记及按 `turn_id` 去重的工具输出），补齐 `follow_stop_outcome` 与格式化单测；Web 删除 `eventPayloads.ts`（494 行）并切换生成的 [protocol.ts](../../apps/web/src/generated/protocol.ts)。

### 批次 R2 ✅ · `DaemonRuntime` 核心状态拆解 & `harn-store` 写路径硬化（已完成）
- **`harn-protocol`**：将 `ThreadStatus` 合法跃迁表及谓词（`as_str`、`is_launchable`、`active_turn_id`、`validate_transition`、`ThreadTransitionError`）提升至 [harn-protocol/src/domain.rs](../../crates/harn-protocol/src/domain.rs) 作为单一真相源。
- **`harn-store`**：引入 `ThreadTransitionCommit` 统一状态+事件+队列的原子提交接口；将 [writer.rs](../../crates/harn-store/src/writer.rs#L39-L172) 的 `WriteCommand` 拆分为嵌套穷尽子枚举（`CatalogWrite` / `ThreadWrite` / `AnnotationWrite`），零 catch-all 分支。
- **`harn-agent`**：新增共享 `CodexDriver::probe` 与轻量 3 帧 `CodexDriver::refresh_quota`（`initialize` → `initialized` → `account/rateLimits/read`）及回归测试。
- **`harn-daemon`**：
  - 拆分 [thread_runtime.rs](../../crates/harn-daemon/src/runtime/thread_runtime.rs)（`ThreadRuntime` + 强类型 `ActiveTurnPhase::Launching { launch_done } | Streaming { decisions: PendingDecisionQueue }`）、[projection_hub.rs](../../crates/harn-daemon/src/runtime/projection_hub.rs)（`ProjectionHub` + 按持锁类型特化的 `Publication<'a, Order>`）与 [quotas.rs](../../crates/harn-daemon/src/runtime/quotas.rs)（`Quotas` + `join_all` 并发刷新与 ticket 保序）；
  - 移除 `Idle | Error` 跃迁时的隐藏自动暂停副作用，改为显式 `QueueMutation::{Unchanged, Replace(ThreadQueue), Pause}`，并清零 `runtime.rs` 全部 5 处 `#[expect(clippy::too_many_arguments)]`。

### 批次 R3 ✅ · 厂商能力单一真相、5 个线上 Bug 修复与底层安全硬化（已完成）
- **厂商预设与能力表收口（`harn-agent` → `harn-protocol` → `harn-daemon` / `apps/web`）**：
  - 在 [crates/harn-agent/src/acp/config.rs](../../crates/harn-agent/src/acp/config.rs) 收口唯一 `AcpVendorPreset` 表，在 `AgentDriver` 暴露同步的 `DriverInstanceProfile`（删除 0 生产调用的 `AgentDriver::capabilities()` / `DriverCapabilities`），彻底清零 `harn-daemon/src/` 中的 `"agy"` 与 `DriverKind` 业务分支；
  - 在 [crates/harn-protocol/src/provider.rs](../../crates/harn-protocol/src/provider.rs) 新增 `ProviderQuotaSupport`（`None` / `IncludedInHealthProbe` / `Independent`）并在 `DriverHealth` / `ProviderHealthStatus::Healthy` 暴露 `quota_support`、`supports_per_model_effort_probe` 与 `supports_system_prompt_append`，重新生成 [protocol.ts](../../apps/web/src/generated/protocol.ts)，驱动 [ProvidersSettingsSection.tsx](../../apps/web/src/components/modals/settings/ProvidersSettingsSection.tsx) 与 [WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx) 移除所有 `"agy"` 业务分支。
- **5 个线上 Bug 全部修复并补齐回归测试**：
  1. [crates/harn-agent/src/acp/driver.rs](../../crates/harn-agent/src/acp/driver.rs)：优先调用同步确认的 ACP v1 `session/set_config_option(Mode)`（响应缺失 `configOptions` 时 fail-closed），未声明时回退 `session/set_mode`，`SessionStartKind::Resumed`（`resume`/`load`）后无条件重设并验证模式；
  2. [crates/harn-agent/src/acp/turn.rs](../../crates/harn-agent/src/acp/turn.rs#L42-L43)：`ApprovalDecision::AllowSession` 仅匹配 `AllowSession` → `AllowOnce`，绝不提权映射到持久化 `AllowAlways`；
  3. [WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx#L225-L226) 与 [HandOffModal.tsx](../../apps/web/src/components/modals/HandOffModal.tsx#L44-L49)：移除前端对 Codex 默认模式硬改 `"ask"` 的覆盖，统一以 driver 声明的 `default_permission_mode` 为准；
  4. [InlineDecisionCard.tsx](../../apps/web/src/components/stage/InlineDecisionCard.tsx#L29-L36)、[timelineProjection.ts](../../apps/web/src/state/timelineProjection.ts#L383-L388)、[WorkRail.tsx](../../apps/web/src/components/stage/WorkRail.tsx#L587) 与 [approval.ts](../../apps/web/src/lib/approval.ts)：`deny_always` / `cancel_turn` 保留原 `option_id`，依据 `ApprovalOption.kind` + `label` 归类审计结果与拒绝提示（跨分页缺失原请求时诚实显示 `unknown`）；
  5. [threadAttention.ts](../../apps/web/src/lib/threadAttention.ts) 与 [workbenchController.ts](../../apps/web/src/state/workbenchController.ts#L454-L461)：抽离纯函数 `nextAttentionThread` 修复 `Mod+J` 仅在 2 个线程间乒乓循环的 Bug。
- **进程组、Translator 与 MCP 凭据硬化**：
  - 将 `ProcessGroupChild`（`WNOWAIT` PGID 锁定 + 子孙进程清扫）提升至 [crates/harn-agent/src/io.rs](../../crates/harn-agent/src/io.rs) 并由 ACP [transport.rs](../../crates/harn-agent/src/acp/transport.rs) 复用（补齐 Linux 子进程清扫测试）；
  - 将 `CodexTranslator` 9 个单回合字段归组为 `TurnTranslationState`（随 `turn/completed` 重置，保留会话级 `synthetic_compaction_seq`）；
  - 新增统一前置校验 [crates/harn-agent/src/mcp.rs](../../crates/harn-agent/src/mcp.rs)，Codex stdio MCP 密钥改由子进程 `.env(...)` + `env_vars=[...]` 传递（无条件保留 `CODEX_HOME` 禁止覆盖），`load_project_mcp_servers` 对损坏的 `projects.shared_config_json` 记录脱敏 warning（仅记 `classify()`/行列号）。

### 批次 R3.5 ✅ · 一等 `DriverKind::{Codex, Agy, Qwen, Cursor}` 枚举收口（已完成）
- **产品决策**：取消通用 `Custom ACP` 逃生舱与未实测的 `OpenCode` 预设，对每个受支持 Agent 做显式一等适配；ACP 下沉为 `harn-agent` 内部共享传输与状态机底座。
- **`harn-protocol` / `harn-store` / `harn-ledger`**：`DriverKind` 升级为 `{ Codex, Agy, Qwen, Cursor }`，彻底删除 `DriverKind::Acp` 与 `acp_registry_id` 字段/数据库列，收紧 `provider_instances.driver_kind` CHECK 约束，并将 `Agy | Qwen | Cursor` 显式接入 `HOME`/`XDG_*` 账号隔离与跨驱动配额隔离。
- **`harn-agent` / `harn-daemon` / `harn-cli`**：新增 ACP 专用枚举 `AcpAgent::{Agy, Qwen, Cursor}` 让非法 `AcpDriver` 不可构造；`AcpVendorPreset::for_agent` 改为穷尽 `const fn`，移除 `shell-words` 直接依赖与 CLI `--acp-id` 参数；`DriverRegistry::default_live` 显式挂载 4 个一等驱动。
- **`apps/web`**：新增 [driver.ts](../../apps/web/src/lib/driver.ts) 统一展示名与协议特性，清理 [AddProviderView.tsx](../../apps/web/src/components/modals/settings/AddProviderView.tsx) 中的 `Custom ACP`/`OpenCode` 及命令输入框，保留 `Agy`/`Qwen`/`Cursor` 的 XDG 登录前缀与会话级 effort 继承。

### 批次 R4 ⏳ · `Workspace` 领域模块收口（`harn-daemon/src/workspace/`）
**解决痛点**：Workspace 缺乏领域收口，规则与状态散落在 3 个文件——[workspace_lifecycle.rs](../../crates/harn-daemon/src/workspace_lifecycle.rs)（1,034 行，`project_remove` 未按叶子优先删 worktree、`workspace_remove` 漏清理空项目目录、`0o700` 目录创建在全库复制了 5 份，且子 worktree 创建被锁死在 RPC handler 内无法被 Worker Dispatch Slice 2 复用）、[runtime.rs:133-152](../../crates/harn-daemon/src/runtime.rs#L133-L152)（`worktrees_dir`、`project_locks`、`removing_workspaces`、`annotation_locks` 4 个裸字段平铺，导致调用方手工漏检 `is_workspace_removing`）、[diff_annotations.rs](../../crates/harn-daemon/src/diff_annotations.rs)（`workspace.diff`、`.git` 根校验与受限文本读取寄生在批注文件里）。

- **`harn-protocol`**：
  - 在 [domain.rs](../../crates/harn-protocol/src/domain.rs) 新增 `VcsKind::is_managed_worktree()`，替代散落各处的 `== VcsKind::GitWorktree` 判断。
- **`harn-vcs`**：
  - 将 [diff_annotations.rs:878-897](../../crates/harn-daemon/src/diff_annotations.rs#L878-L897) 的 `.git` 根校验（`ensure_workspace_is_git_root`）归还 `WorkspaceVcs` 实现，消除 daemon 层直接探测 `.git` 内部布局的越界耦合。
- **`harn-daemon/src/workspace/`（替代 `workspace_lifecycle.rs`，按 Rust 模块私有性拆小结构体）**：
  - **`workspace/paths.rs`（`WorktreePaths`）**：效仿 `harn-ledger::AccountHomes`，私有封装 `worktrees_dir`、路径安全分段校验、branch slug 化、`0o700` 私有目录创建与空项目 worktrees 目录回收；
  - **`workspace/removal.rs`（`WorkspaceRemovalPlan`）**：纯值对象，一次性计算叶子优先删除序列、`removed_workspace_ids`、`detached_child_ids` 与待删受管 worktree 列表，由 `workspace.remove` 和 `project.remove` 共用（根治两者删除顺序和空目录回收漂移）；
  - **`workspace/guards.rs`（`WorkspaceGuards`）**：私有封装原 `DaemonRuntime` 上裸挂的 `project_locks`、`removing_workspaces`、`annotation_locks` 及其 RAII guard 与 prune；提供统一入口（如“校验非 removing 状态并加载工作区”），同时补齐 `annotation_update`（[L365](../../crates/harn-daemon/src/diff_annotations.rs#L365)）与 `annotation_delete`（[L458](../../crates/harn-daemon/src/diff_annotations.rs#L458)）缺失的 `is_workspace_removing` 守卫；
  - **`workspace/fs.rs`（`WorkspaceFs`）**：从 [diff_annotations.rs](../../crates/harn-daemon/src/diff_annotations.rs) 迁出 `workspace_diff`（[L205](../../crates/harn-daemon/src/diff_annotations.rs#L205)）、`vcs_diff_scope`（[L998](../../crates/harn-daemon/src/diff_annotations.rs#L998)）与受限文本读取器 `read_workspace_text_lines_contained`（[L1179](../../crates/harn-daemon/src/diff_annotations.rs#L1179)），让 Diff 与工作区受限文件读取归属 `workspace` 领域；
  - **`workspace.rs`**：承载 `project.*` / `workspace.*` 生命周期编排，并抽出可复用的 `provision_child_worktree(...)`（支持外部传入锁定 `base_ref_override`），供 `workspace.create` 与 Worker Dispatch Slice 2（`workspace_mode = "new_child"`）共享加锁、回滚与 `CatalogChanged` 发布逻辑。

---

## 3. Tier 2：里程碑后渐进清理清单（触碰驱动，不单独阻塞）

以下项目有清晰结构价值，但**不阻塞 Worker Dispatch Slice 1**，按“改到对应区域时顺手收掉”推进：

1. **拆分批注模块 [diff_annotations.rs](../../crates/harn-daemon/src/diff_annotations.rs)（R4 移出 `workspace/fs.rs` 后收口纯批注职责）**：
   - 拆为 `annotations.rs` + `annotations/{anchor.rs, batch_prompt.rs}`；
   - 引入 `LineRange` / `RepoRelativePath` / `AnchorTarget` / 具名 `OldSideCandidate` 结构体，消除 2 处 `#[expect(clippy::too_many_arguments)]` 与 5 元组；
   - 删除只写不读的 `AnnotationAnchor.scope`；把 `AnnotationStatus` 跃迁校验移入 `harn-store`。
2. **Web 客户端剩余大文件瘦身**：
   - 从 [workbenchController.ts](../../apps/web/src/state/workbenchController.ts)（2,161 行）抽离 `ProviderHealthStore` 与乐观发消息状态机（归还 `ThreadStreamStore`），由 `catalogReducer` 直接返回被删 ID 集合消除双份计算；
   - 将 `pendingScrollRestore` / `pendingTurnJump` 从 `DiffAnnotationsStore` 挪出；拆小 [DiffPane.tsx](../../apps/web/src/components/panel/DiffPane.tsx)（2,138 行）与 [WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx)（1,436 行）；
   - 去掉 `ComposerChip` 这层纯 camelCase 镜像（直接消费 `PromptAttachment`），并在 Gate 3c Design Mode 启动前将 `PromptAttachment` 收敛为带类型的 tagged enum。
3. **协议 DTO、隔离归位与卫生项**：
   - `ModelInfo` 三个 effort 字段改为 `ReasoningEffortCatalog::{RequiresModelProbe, Unsupported, Supported { .. }}`；
   - `Thread.{model_id, permission_mode}` 去掉 `""` 哨兵改 `Option<String>`；
   - 统一账号目录隔离（合并 `runtime.rs` 的 `prepare_custom_account_home` 到 `AccountHomes::prepare_isolation`，补齐 symlink TOCTOU 检查、清理 Codex 重复隔离常量，并顺手将 `IsolatedLaunchSpec` 归位以消除 `harn-agent -> harn-ledger` 单点依赖）；
   - 抽出纯函数 `ThreadQueue` 编辑/校验逻辑、统一 `KeyedAsyncLocks<K>`、强类型化 `ProjectSharedConfig`、将 `QuotaTracker` 限流计算结果直接透传给前端（退役 `apps/web/src/lib/quota.ts` 重复逻辑）、给 `AcpSession` 事件通道加界、按 `{ socket, format, action }` 整理 `harn-cli` 消除 4 处 `unreachable!()`。

---

## 4. Tier 3：保持现状、设计反模式与现阶段延后项

### 4.1 现状良好，直接保留并作为模板
- `crates/harn-protocol/{event.rs, framing.rs}`（强类型 `EventPayload` 与 opt-in `tokio/io-util` cancel-safe `BoundedLineReader`）
- `crates/harn-vcs`（`WorkspaceVcs` / `GitVcs` / `porcelain.rs` / `diff.rs`）
- `crates/harn-ledger`（`QuotaTracker` / `UsageLedger` / `AccountHomes` 路径 containment）
- `crates/harn-agent` 核心边界（object-safe `AgentDriver` / `AgentSession`、`AcpAgent` / `AcpVendorPreset`、`DriverInstanceProfile`、共享 `ProcessGroupChild` 与 `validate_mcp_servers`、`CodexPermissionMode` / `CodexExpectedPermissions`、`TurnTranslationState`、`ToolAutoReview`、`ApprovalOption`、`SecretRedactor`、`StderrDrainer`、`watch::Receiver` 模型推送）
- `crates/harn-daemon` 现有小结构体（`ThreadRuntime`、`ProjectionHub`、`Quotas`、`HealthProbeCache` + `ProbeFlightToken`、`DriverRegistry`、`EventBus`、`ConnectionSubscription`、`ConnectionPhase`、`DaemonConfig`、`fs_browse.rs`）
- `crates/harn-store`（SQL 派生 `FocusCounts`、5 态 `ThreadStatus` 与 5 列编解码、`New*`/`*Record` 与 DTO 分离）
- `crates/harn-cli`（具体 `DaemonClient`、超时分层、clap newtype 参数、强类型 `format.rs`）
- `apps/web`（`catalogReducer.ts`、`driver.ts`、`threadAttention.ts`、`approval.ts`、`useSidePanes.ts`、`wsTransport.ts`、`TimelineProjectionCache` CoW、`toolSummary.ts`、`workTrace.ts`、`capturedPatch.ts`、`diffTarget.ts`、`ToolReviewNote.tsx`、`LiveStatusBar.tsx`）

### 4.2 设计反模式（原则上不引入）
- 不单拆 `harn-workspace` crate，也不造 `WorkspaceManager` / `WorkspaceService` / `ProjectService` / `ReconcileStrategy` / `DaemonClient` 等单实现虚 Trait（除非未来真正出现第二个实现）；
- 不在内存中建 `Workspace` 或 `FocusManager` 影子状态对象（SQLite 为唯一真相源，内存仅持锁、`removing_workspaces` 守卫与运行中会话状态）；
- 不造跨厂商统一 `HarnPermissionMode` 枚举（Spike 2/4 已证明各家语义不可通约）；
- 不造 `trait AcpVendorAdapter` 包装 `acp/turn.rs` 内的防御性 JSON 字段兼容；
- 不强行把 Codex `QuotaBucket` 与 Agy `ModelQuotaGroup` 揉成有损通用配额 Trait；
- 不重写 Web 为 Redux 或多层 React Context（现有纯 TS 外部 store + `useSyncExternalStore` 已更轻更快）。

### 4.3 现阶段延后（待对应 Gate 或真实瓶颈出现再做）
- **未开工的路线图概念（Gate 3b / 3c / 4）**：SSH `Environment`、`Checkpoint`、`ArtifactStore`、`HandoffPacket`、`harn-preview` 均为规划内产品功能，但不提前建空 crate 或占位 Trait，待各 Gate 正式开工时直接落具体实现；
- **`turns` 数据库表与每线程 Actor**：现阶段从规范事件流投影 `Turn` 并由 `ThreadRuntime` 管并发已足够简单且无性能瓶颈；若未来出现全库级 Turn 聚合 SQL 需求或单机高并发线程锁竞争，再按需演进。

---

## 5. 执行顺序与验收门禁

**推荐实施顺序**：`R1` ✅ → `R2` ✅ → `R3` ✅ → `R3.5` ✅ → `R4` → [Worker Dispatch Slice 1](harn-worker-dispatch-design.md#7-垂直切片拆解与验收) → `Worker Dispatch Slice 2`（R4 收口 `workspace/` 后，`workspace.remove` / `project.remove` 顺序 Bug、批注漏检 `is_workspace_removing` 以及 Slice 2 子 worktree 复用可一并到位）。

每完成一个批次，必须全量通过 [AGENTS.md](../../AGENTS.md) 校验门禁（若修改 `harn-protocol` 先运行 `HARN_UPDATE_TS=1 cargo test -p harn-protocol`）：

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets -- -W clippy::pedantic -A clippy::too_many_lines -A clippy::assert_is_empty -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace
(cd apps/web && npm run typecheck && npm test && npm run build)
```
