# Harn 全产品领域抽象与重构计划（Domain Refactor Plan）

> **日期**：2026-12-13 · **代码基线**：`a3d8ebf` · **前置定位**：Worker Dispatch（Slice 1 / Slice 2）实施前的轻量地基重构
> **关联文档**：[系统架构](harn-architecture.md) · [跨 Agent Worker 派发设计](harn-worker-dispatch-design.md) · [Spike 4 实测报告](../spikes/spike4-worker-dispatch.md) · [对话交互规格](harn-conversation-ux-spec.md) · [工程规范](../../AGENTS.md)

---

## 1. 为什么做这次重构，以及 Rust 风格的领域建模准则

基线 `a3d8ebf` 的全产品审计表明：Harn 的底层库 crate（`harn-vcs`、`harn-store`、`harn-ledger`、`harn-agent` 核心边界）和刚重构的 Web `catalogReducer.ts` 封装质量很高；技术债集中在**协议载荷层**与**应用编排层**（`DaemonRuntime` 4,500 行 / 25 字段、`diff_annotations.rs` 2,242 行、`workspace_lifecycle.rs` 1,035 行、`workbenchController.ts` 2,175 行、`DiffPane.tsx` 2,138 行，以及无类型 `EventKind + payload: Value`），并已诱发 5 个真实的跨端漂移 Bug。

本次重构遵循 Rust 社区共识的**轻量领域建模**（对齐 *Effective Rust*、*Rust API Guidelines*、*Microsoft Pragmatic Rust Guidelines* 与 [AGENTS.md](../../AGENTS.md)），**拒绝 Java 式的 OOP 抽象膨胀**：

1. **让非法状态无法表示（Make invalid states unrepresentable）**：优先使用带数据 `enum`、语义 newtype 与一次性校验构造器，消灭跨端 `serde_json::Value`、`""` 哨兵和松散平行 `Option`。
2. **私有字段 + 小结构体收口不变量（Encapsulate invariants by ownership）**：像现有 [HealthProbeCache](../../crates/harn-daemon/src/runtime/health_cache.rs) 一样，将必须协同加锁与清理的状态收进独立小 `struct`（如 `ThreadRuntime`、`ProjectionHub`、`WorktreePaths`、`WorkerBridgeAuth`），利用 Rust 模块私有性与借用检查器守住边界，不裸挂到 `DaemonRuntime`。
3. **单一真相源（SSOT）**：状态跃迁谓词归 `harn-protocol`，厂商能力与模式映射归 `harn-agent`，前端与 CLI 只做渲染与交互，不再各自重写业务判断。
4. **应用代码偏向具体类型，不造虚 Trait**：只为真正的多态后端（如 `AgentDriver`、`WorkspaceVcs`、`Store`）定义 Trait；编排与业务模块全部使用具体结构体与纯函数，避免 `*Service` / `*Manager` / `*Factory` 伪抽象。

---

## 2. Tier 1：Worker Dispatch 前置地基重构（4 个独立可验证批次）

R1–R4 按依赖顺序拆分，每一批都可独立编译、独立跑全量测试并单独合入。

### 批次 R1 · 规范事件载荷强类型化 & 跨 Crate 帧读取收口
**解决痛点**：`ThreadEvent` / `EventAppendedNotification` 使用无类型 `kind + payload: Value`（[thread.rs](../../crates/harn-protocol/src/thread.rs#L321)），已造成 4 种不兼容 `Error` JSON 格式、2 种 `ApprovalResolved` 格式、Web/CLI `QuestionAsked.is_blocking` 默认值分裂（`true` vs `false`），并迫使 Web 维护 494 行手写解析器 [eventPayloads.ts](../../apps/web/src/rpc/eventPayloads.ts)。趁新增 4 个 Worker 事件前一次性收口，收益最高。

- **`harn-protocol`**：
  - 定义强类型 tagged `EventPayload` 枚举（覆盖现有全部规范事件，经 `ts-rs` 导出到 `apps/web/src/generated/protocol.ts`）；
  - 统一 `Error`（结构化 `code` / `message` / `details`）与 `ApprovalResolved`（`approval_id` / `decision` / `resolved_by_provider`）唯一载荷结构，明确 `QuestionAsked.is_blocking: bool` 无隐式默认值分歧；
  - 新增可选 feature `framing`（仅启用 `tokio/io-util`，保持默认零异步依赖），收纳跨 3 个 crate 复制 3 份的 `BoundedLineReader<R>`（`harn-daemon/src/framing.rs`、`harn-cli/src/client.rs`、`harn-agent/src/io.rs`）。
- **`harn-store` / `harn-daemon`**：
  - 存储边界按 `EventPayload` 编解码校验，消除 `runtime.rs` 中 `DriverEvent -> json!({})` 手工拼装及自解析 JSON 的脆弱路径。
- **`harn-cli` & `apps/web`**：
  - 删除 [eventPayloads.ts](../../apps/web/src/rpc/eventPayloads.ts)（494 行）及 `threadStreamStore.ts` 中绕过解析器的裸字段嗅探；
  - 统一 `harn-cli/src/{main.rs, format.rs}` 消费强类型 `EventPayload`，消除 `follow_turn` 打印裸 JSON 与 `is_blocking` 漂移，补齐 `follow_stop_outcome` 单测。

### 批次 R2 · `DaemonRuntime` 核心状态拆解 & `harn-store` 写路径硬化
**解决痛点**：[runtime.rs](../../crates/harn-daemon/src/runtime.rs) 达 4,500 行 / 25 字段，线程运行时分散在 4 张平行 `HashMap`，`Idle|Error` 跃迁藏有隐式暂停队列的副作用（直接破坏 Worker Dispatch 的 `Running -> Idle`），`writer.rs` 的 `WriteCommand` 外层 catch-all 存在漏写 `reply` 隐患。

- **`harn-protocol`**：
  - 将 `ThreadStatus` 合法跃迁表及常用谓词（如 `is_launchable()`、`active_turn_id()`）从 `harn-store/src/models.rs` 提升到 `harn-protocol/src/domain.rs`，消除 daemon / store / web 4 处重复判断。
- **`harn-store`**：
  - 引入 `ThreadTransitionCommit` 参数结构体统一 `transition_thread_status_with_event`（为后续 Worker 的 `delivered_run_ids` / `hold_auto_wake` 原子提交留出干净入口，避免参数汤）；
  - 将 [writer.rs](../../crates/harn-store/src/writer.rs#L180-L381) 的 `WriteCommand` 拆分为嵌套穷尽子枚举（`CatalogWrite` / `ThreadWrite` / `AnnotationWrite`，后续直接并入 `WorkerWrite`），由编译器强制穷尽匹配，彻底消灭 catch-all + 手工 `=> {}` 漏发风险。
- **`harn-daemon`（小结构体组合，效仿 `HealthProbeCache`）**：
  - **`runtime/thread_runtime.rs`（`ThreadRuntime`）**：私有封装 `thread_locks`、`sessions` + `session_generation`、`active_turns`、`turn_tasks` 及统一清理逻辑；将扁平 `ActiveTurnState` 改为强类型 `ActiveTurnPhase::Launching { launch_done } | Streaming { decisions: PendingDecisionQueue, denied_tool_count }`；
  - **`runtime/projection_hub.rs`（`ProjectionHub`）**：收拢 `EventBus`、`projection_barrier`、`catalog_publish_lock`、`focus_publish_lock` 及唯一发布方法；
  - **`runtime/quotas.rs`（`Quotas`）**：收拢 `quota_tracker`、`next_quota_ticket`、`quota_update_lock`；同时在 `harn-agent` 补齐轻量的 `CodexDriver::refresh_quota` 并在 `provider.refresh_quota` 用 `join_all` 并发刷新（告别串行完整健康探测）；
  - **清理隐式副作用**：移除 [runtime.rs](../../crates/harn-daemon/src/runtime.rs#L3520-L3524) 在 `Idle|Error` 跃迁时自动暂停队列的隐藏行为，改为显式 `QueueMutation::{Unchanged, Replace(ThreadQueue), Pause}`，为 Worker Dispatch 的 `TurnInput` 与 `schedule_next_turn_locked` 扫清道路。

### 批次 R3 · 厂商能力单一真相、5 个线上 Bug 修复与底层安全硬化
**解决痛点**：`"agy"` 与 `DriverKind` 硬编码穿透 4 层，违背 [harn-architecture.md](harn-architecture.md#L175-L176)；ACP 缺少进程组子孙收割；审计实测发现 5 个权限/审批/焦点真实 Bug。

- **厂商预设与能力表收口（`harn-agent` → `harn-protocol` → `harn-daemon` / `apps/web`）**：
  - 在 [crates/harn-agent/src/acp/config.rs](../../crates/harn-agent/src/acp/config.rs) 建立唯一的 ACP 厂商预设/能力表，并通过 `DriverHealth` / `ProviderHealthStatus::Healthy` 暴露能力标志（`supports_system_prompt_append`、`supports_quota_refresh`、`supports_per_model_effort_probe` 等，供 Worker Dispatch 直接挂载 `review_default_mode` 与 `protection_note`）；
  - 移除 `runtime.rs`（`:930`/`:970`/`:1318`）与 Web（`ProvidersSettingsSection.tsx`、`WorkspaceStage.tsx`）中所有 `"agy"` / `DriverKind` 业务分支；删除 0 生产调用的死方法 `AgentDriver::capabilities()`。
- **修复 5 个已验证线上 Bug**：
  1. `crates/harn-agent/src/acp/driver.rs`：遵循 ACP v1 标准，切换模式优先调用同步返回 `configOptions` 的 `session/set_config_option(Mode)`（`agy`/`qwen`/`cursor-agent` 三家已实测通过），未声明时才回退 `session/set_mode`，且 `resume`/`load` 后必重设；
  2. `crates/harn-agent/src/acp/turn.rs:41-42`：停止将 `ApprovalDecision::AllowSession` 误映射为会落盘持久化的 `PermissionOptionKind::AllowAlways`；
  3. `apps/web/src/components/stage/WorkspaceStage.tsx:227-235`（及 `HandOffModal.tsx:45`）：移除前端对 Codex 默认模式硬改 `"ask"` 的覆盖，统一以 daemon/driver 默认值（`"own"`）为准；
  4. `apps/web/src/components/stage/InlineDecisionCard.tsx:28-35` & `timelineProjection.ts:358-366`：`deny_always` / `cancel_turn` 保留原 `option_id`（不再压扁成普通 `deny`），`summarizeDecision` 依据 `ApprovalOption.kind` + `label` 判断而非字符串子串猜测；
  5. `apps/web/src/state/workbenchController.ts:467-471`：修复 `jumpNextFocus`（`Mod+J`）因 `candidates.find(c => c.id !== activeThreadId)` 导致 `focusCycleIdx` 失效、仅在 2 个线程间乒乓循环的 Bug，并抽出轻量的纯函数模块 `apps/web/src/lib/threadAttention.ts`。
- **进程组与 MCP 凭据硬化（直连 Worker Dispatch 前置要求）**：
  - 将 `ProcessGroupChild`（`WNOWAIT` 进程组首领锁定 + `SIGCHLD` 子孙进程清理）从 [codex/io.rs](../../crates/harn-agent/src/codex/io.rs#L16-L38) 提升到 `harn-agent/src/io.rs`，由 `acp/transport.rs` 复用，防止 ACP 拉起 MCP 桥接后留下孤儿子进程；
  - 将 `CodexTranslator` 中 9 个单回合临时字段归组为 `TurnTranslationState`（随回合 `Default` 重置），降低后续接入 `mcpServer/elicitation/request` 的状态漏清风险；
  - 将 Codex 共享 stdio MCP 密钥从 `-c` `argv` 迁到子进程 `.env(...)` + `env_vars=[...]`（对齐 [Spike 4 §3.1](../spikes/spike4-worker-dispatch.md#31-spike-1--codex-01773-config-flags-token-hygiene--serverdiscover)），统一 MCP 校验与 SSE 拒绝策略，对损坏的 `projects.shared_config_json` 记 warning 而非静默吞错。

### 批次 R4 · `workspace_lifecycle.rs` 领域原语提取
**解决痛点**：[workspace_lifecycle.rs](../../crates/harn-daemon/src/workspace_lifecycle.rs)（1,035 行）重复实现了移除规划（`project_remove` 未按叶子优先删 worktree 且漏清理空项目目录），`0o700` 目录创建在全库复制了 5 份，且子 worktree 创建被锁死在 RPC handler 内无法被 Worker Dispatch Slice 2 复用。

- 抽出 `WorktreePaths` 结构体（效仿 `harn-ledger::AccountHomes`）：统一管理 `worktrees_dir`、路径安全分段、slug 化、`0o700` 目录创建与空项目目录回收；
- 抽出纯值对象 `WorkspaceRemovalPlan`：统一计算叶子优先删除顺序、`removed_workspace_ids`、`detached_child_ids` 与待删 worktree 列表，由 `workspace_remove` 和 `project_remove` 共用；
- 新增 `VcsKind::is_managed_worktree()` 替代 6 处 `== VcsKind::GitWorktree` 散落判断；
- 抽出可复用的 `provision_child_worktree(...)`（支持外部传入锁定 `base_ref_override`），供 `workspace.create` 与 Worker Dispatch Slice 2（`workspace_mode = "new_child"`）共享加锁、回滚与 `CatalogChanged` 发布逻辑。

---

## 3. Tier 2：里程碑后渐进清理清单（触碰驱动，不单独阻塞）

以下项目有清晰结构价值，但**不阻塞 Worker Dispatch Slice 1**，按“改到对应区域时顺手收掉”推进：

1. **拆分 [diff_annotations.rs](../../crates/harn-daemon/src/diff_annotations.rs)（2,242 行、7 个职责）**：
   - 拆为 `annotations.rs` + `annotations/{anchor.rs, batch_prompt.rs}` + `workspace_fs.rs`（挪出 `workspace.diff` 与受限文本读取器）；
   - 引入 `LineRange` / `RepoRelativePath` / `AnchorTarget` / 具名 `OldSideCandidate` 结构体，消除 2 处 `too_many_arguments` 与 5 元组；删除只写不读的 `AnnotationAnchor.scope`；把 `AnnotationStatus` 跃迁校验移入 `harn-store`；给 `annotation_update`/`delete` 补缺失的 `is_workspace_removing` 守卫；把 `.git` 根校验归还 `WorkspaceVcs`。
2. **Web 客户端剩余大文件瘦身**：
   - 从 [workbenchController.ts](../../apps/web/src/state/workbenchController.ts)（2,175 行）抽离 `ProviderHealthStore` 与乐观发消息状态机（归还 `ThreadStreamStore`），由 `catalogReducer` 直接返回被删 ID 集合消除双份计算；
   - 将 `pendingScrollRestore` / `pendingTurnJump` 从 `DiffAnnotationsStore` 挪出；拆小 `DiffPane.tsx`（2,138 行）与 `WorkspaceStage.tsx`（1,449 行）；
   - 去掉 `ComposerChip` 这层纯 camelCase 镜像（直接消费 `PromptAttachment`），并在 Gate 3c Design Mode 启动前将 `PromptAttachment` 收敛为带类型的 tagged enum。
3. **协议 DTO 与卫生项**：
   - `ModelInfo` 三个 effort 字段改为 `ReasoningEffortCatalog::{RequiresModelProbe, Unsupported, Supported { .. }}`；
   - `Thread.{model_id, permission_mode}` 去掉 `""` 哨兵改 `Option<String>`；
   - 抽出纯函数 `ThreadQueue` 编辑/校验逻辑、统一 `KeyedAsyncLocks<K>`、合并 `runtime.rs` 的 `prepare_custom_account_home` 到 `AccountHomes::prepare_isolation`（补齐 symlink TOCTOU 检查并清理 Codex 重复隔离常量）、校验 `provider.add_instance` 的 `driver_kind`↔`acp_registry_id` 合法性、强类型化 `ProjectSharedConfig`、将 `QuotaTracker` 限流计算结果直接透传给前端（退役 `apps/web/src/lib/quota.ts` 重复逻辑）、给 `AcpSession` 事件通道加界、按 `{ socket, format, action }` 整理 `harn-cli` 消除 4 处 `unreachable!()`。

---

## 4. Tier 3：保持现状、设计反模式与现阶段延后项

### 4.1 现状良好，直接保留并作为模板
- `crates/harn-vcs`（`WorkspaceVcs` / `GitVcs` / `porcelain.rs` / `diff.rs`）
- `crates/harn-ledger`（`AccountHomes` 路径 containment / `QuotaTracker` / `UsageLedger`）
- `crates/harn-agent` 核心边界（object-safe `AgentDriver` / `AgentSession`、`CodexPermissionMode` / `CodexExpectedPermissions`、`ToolAutoReview`、`ApprovalOption`、`SecretRedactor`、`StderrDrainer`、`watch::Receiver` 模型推送）
- `crates/harn-daemon` 现有小结构体（`HealthProbeCache` + `ProbeFlightToken`、`DriverRegistry`、`EventBus`、`ConnectionSubscription`、`ConnectionPhase`、`DaemonConfig`、`fs_browse.rs`）
- `crates/harn-store`（SQL 派生 `FocusCounts`、5 态 `ThreadStatus` 与 5 列编解码、`New*`/`*Record` 与 DTO 分离）
- `crates/harn-cli`（具体 `DaemonClient`、超时分层、clap newtype 参数）
- `apps/web`（`catalogReducer.ts`、`useSidePanes.ts`、`wsTransport.ts`、`TimelineProjectionCache` CoW、`toolSummary.ts`、`workTrace.ts`、`capturedPatch.ts`、`diffTarget.ts`、`ToolReviewNote.tsx`、`LiveStatusBar.tsx`）

### 4.2 设计反模式（原则上不引入）
- 不造跨厂商统一 `HarnPermissionMode` 枚举（Spike 2/4 已证明各家语义不可通约）；
- 不造 `trait AcpVendorAdapter` 包装 `acp/turn.rs` 内的防御性 JSON 字段兼容；
- 不强行把 Codex `QuotaBucket` 与 Agy `ModelQuotaGroup` 揉成有损通用配额 Trait；
- 不建内存影子 `FocusManager`（SQL 部分索引 `idx_threads_focus` 已是单一真相源，多一层内存计数只会带来同步漂移）；
- 不造 `ReconcileStrategy` / `ProjectService` / `DaemonClient` 等单实现虚 Trait（除非未来真正出现第二个实现）；
- 不重写 Web 为 Redux 或多层 React Context（现有纯 TS 外部 store + `useSyncExternalStore` 已更轻更快）。

### 4.3 现阶段延后（待对应 Gate 或真实瓶颈出现再做）
- **未开工的路线图概念（Gate 3b / 3c / 4）**：SSH `Environment`、`Checkpoint`、`ArtifactStore`、`HandoffPacket`、`harn-preview` 均为规划内产品功能，但不提前建空 crate 或占位 Trait，待各 Gate 正式开工时直接落具体实现；
- **`turns` 数据库表与每线程 Actor**：现阶段从规范事件流投影 `Turn` 并由 `ThreadRuntime` 管并发已足够简单且无性能瓶颈；若未来出现全库级 Turn 聚合 SQL 需求或单机高并发线程锁竞争，再按需演进。

---

## 5. 执行顺序与验收门禁

**推荐实施顺序**：`R1` → `R2` → `R3` → `R4` → [Worker Dispatch Slice 1](harn-worker-dispatch-design.md#7-垂直切片拆解与验收) → `Worker Dispatch Slice 2`（R4 也可延后到 Slice 2 前执行，但提前收掉可顺手修复 `project_remove` 顺序 Bug）。

每完成一个批次，必须全量通过 [AGENTS.md](../../AGENTS.md) 校验门禁（若修改 `harn-protocol` 先运行 `HARN_UPDATE_TS=1 cargo test -p harn-protocol`）：
```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps
cargo test --workspace
(cd apps/web && npm run typecheck && npm test && npm run build)
```
