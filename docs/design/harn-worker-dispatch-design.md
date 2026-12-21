# Harn 跨 Agent 异步 Worker 派发架构设计（Worker Dispatch）

> **日期**：2026-12-13（领域建模与契约终审修订：2026-12-15；现状与 PR 2 对齐：2026-12-17；`W2` 终稿定稿：2026-12-17；`W2` 落地同步：2026-12-18；Web 独立 `Workers` 设置页对齐：2026-12-20） · **代码基线**：`W1` Slice 1（`4a05db4`..`089eec3`）、PR 1 工作区生命周期（`5b70bd3`）、PR 2 空闲线程删除（`87ab4e3`）、`W2`（`5461f54` / `9b44df8`）及后续 Web 设置页拆分已合入（精确字段以 [harn-protocol](../../crates/harn-protocol/src/) 为准）
> **关联文档**：[全产品领域重构计划（前置 R1–R4）](harn-domain-refactor-plan.md) · [Spike 4 实测报告](../spikes/spike4-worker-dispatch.md) · [对话交互规格](harn-conversation-ux-spec.md) · [系统架构](harn-architecture.md) · [协议与 Schema 基线](harn-protocol-and-schema.md) · [工程规范](../../AGENTS.md)

---

## 1. 目标、范围与第一性原则

### 1.1 产品闭环
用户只需对当前主线程的任意 Agent 下达自然语言指令（例如 *“实现这个功能，并派 Codex 和 Qwen 帮我分别审查，有问题再让原 Codex 复审”*），或后续经 CLI / Diff 面板显式派发审查，Harn 自动完成：
1. **异步并行派发**：一次性派发 1 到 N 个异构 Worker，单事务落库并原子占用目标子线程后立即拿到回执，不阻塞、不超时；
2. **多轮同线程追问 / 复审**：按 `worker_thread_id` 向同一个 Worker 继续发新指令，复用原线程上下文、Provider 会话与工作区；
3. **可控汇聚与人工介入**：
   - **`Auto` 汇聚模式（Agent MCP 派发默认）**：子线程完成落 `Idle` 不打扰人类，整批终态后自动合并唤醒父线程一次；用户也可随时切入任意子线程围观轨迹、审批权限、手动提前 `Wake now` 或一键 `Stop all`；
   - **`Manual` 汇聚模式（面向 CLI / 后续 `#10` Diff 人工审查）**：不阻塞父线程 `Ready` 与队列，子线程完成亮 `Ready` 通知人类核对，再由用户显式 `Wake now` 全量回传或筛选意见发回原线程；
4. **Slice 2 扩展隔离开发**：支持 `new_child` 独立 Git worktree（同批钉死父工作区已提交 `HEAD` OID，无 `base_policy`）、有界终端变更摘要（`WorkerChangeReport`），以及 `harn worker` CLI。

### 1.2 五条刚性设计原则
1. **Worker 是一等公民 `Thread`，不是平行体系**：复用 `threads`、规范 `events` 流、`WorkRail`、Diff、审批、取消与跨重启续聊；用单列 `dispatch_depth` + Rust 带数据枚举 `ThreadRole` 表达身份与层级，不再双列冗余，也不靠可空 `parent_thread_id` 猜测来源。
2. **同构树模型 + MVP 硬锁深度 1 与明确预算护栏**：数据模型与状态机按任意深度树同构设计；MVP 锁定 `MAX_DISPATCH_DEPTH = 1`、单批扇出上限 `MAX_WORKERS_PER_BATCH = 8` 与唤醒上下文上限 `MAX_WAKE_PROMPT_BYTES = 64 KiB`（另含 `MAX_BRIEF_BYTES = 64 KiB`、`MAX_BRIEF_PREVIEW_BYTES = 256`、`MAX_PATHS_PER_TASK = 64`、`MAX_PATH_BYTES = 4096`、`MAX_RESULT_SUMMARY_BYTES = 16 KiB`；`W2` 新增变更摘要预算 `MAX_WORKER_CHANGED_FILES = 64`、`MAX_WORKER_DIFF_SUMMARY_BYTES = 16 KiB`、`MAX_WORKER_DIFF_UNAVAILABLE_BYTES = 1 KiB`、`MAX_WAKE_CHANGED_FILES = 32`、`MAX_WAKE_CHANGES_BYTES = 3 KiB`）。
3. **升级现有原语，不打补丁**：以预发布破兼容优势，彻底统一 `TurnInput`、由此派生的 `TurnOwnership`、唯一调度仲裁器 `schedule_next_turn_locked`，以及带原子 `WorkerCommitEffect` 的 `ThreadTransitionCommit`；**删除冗余的 `EventKind::WorkerCompleted`**，**禁止人工 `User` 消息隐式吞并 Worker 结果**。
4. **全面复用现有基础设施并守住锁序/帧上限不变量**：目录同步复用 `catalog.snapshot` / `catalog.changed` 与 `ProjectionHub` 单屏障组合锁序；队列与 Worker 批次维持独立有界帧（不塞进单帧 `CatalogSnapshot` 防超 `16 MiB`），以 `projection.snapshot_end` 实现 Web 无闪烁原子收口；目标发现复用 `HealthProbeCache`。
5. **权限与安全边界诚实透明**：[Spike 4](../spikes/spike4-worker-dispatch.md) 证实各家 ACP 权限语义天生不齐（`cursor-agent` `plan`/`ask` 在 ACP 下不拦截 `Shell`）。Harn 放弃虚假的“跨厂商强只读”承诺，提供 **Best-effort 默认权限模式 + 诚实 `WorkerProtectionNotes { read_only, read_write }` + MCP 工具面静态白名单隔离**（明确注明：同机同 UID 下若子进程有自由 Shell，MCP 白名单提供的是工具面隔离而非 OS 级物理沙箱；Git worktree 亦不提供 OS/shell 沙箱）。

---

## 2. 轻量 Rust 领域模型（SSOT）

遵循 [AGENTS.md](../../AGENTS.md) 与 [harn-domain-refactor-plan.md §1.1](harn-domain-refactor-plan.md#11-轻量领域建模准则rust-风格)，用带数据 `enum`、语义 newtype 与私有字段小结构体把非法状态封死在类型层：

### 2.1 协议与值对象（`crates/harn-protocol`）
- **语义 ID**：新增 `WorkerBatchId`、`WorkerRunId`（与 `ThreadId`/`TurnId` 同构校验，绝不用裸 `String`）。
- **线程角色 `ThreadRole`**（与可空 `parent_thread_id: Option<ThreadId>` 正交，`ts-rs 12.0.1` 原生将 `NonZeroU8` 导出为 `number`）：
  ```rust
  #[serde(tag = "kind", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum ThreadRole {
      /// 人工或 Tab Hand Off 根线程（隐含深度 0）。
      User,
      /// 派发出的 Worker 子线程（类型保证 dispatch_depth >= 1）。
      Worker { dispatch_depth: NonZeroU8 },
  }
  ```
- **派发任务规格 `WorkerTaskSpec` & `WorkerTaskTarget`（`W2` 含 `WorkerWorkspaceMode`）**（内部消灭 `XOR(provider_instance_id, worker_thread_id)` 运行期校验；MCP 工具边界保持对 LLM 友好的扁平 JSON 并在 `mcp_bridge.rs` 校验解码为 `WorkerTaskTarget`；`workspace` 在 `NewThread` 上为必填字段，无 `#[serde(default)]`）：
  ```rust
  pub struct WorkerTaskSpec {
      pub target: WorkerTaskTarget,
      pub brief: String,
      pub paths: Vec<String>,
      pub reasoning_effort: Option<String>,
  }

  #[serde(tag = "target", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerTaskTarget {
      NewThread {
          provider_instance_id: ProviderInstanceId,
          model_id: Option<String>,
          workspace: WorkerWorkspaceMode,
      },
      ExistingWorker {
          worker_thread_id: ThreadId,
      },
  }

  /// 使用空 struct variant（对齐 WorkspaceCreateMode），避免 Serde 静默吞掉
  /// `{"mode":"inherit","branch_name":"..."}` 等未知字段。
  #[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
  #[non_exhaustive]
  pub enum WorkerWorkspaceMode {
      Inherit {},
      NewChild {
          #[serde(default, skip_serializing_if = "Option::is_none")]
          #[ts(optional)]
          branch_name: Option<String>,
      },
  }

  /// 与工作区形态正交的写权限轴；W2 暂不暴露为 NewThread 入参，由服务端推导
  /// （Inherit -> ReadOnly，NewChild -> ReadWrite；ExistingWorker 继承子线程最近一次 run）。
  /// 显式携带于 WorkerRunSummary / WorkerDispatchedRun / WorkerBriefEvent。
  #[serde(rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerWriteAccess {
      ReadOnly,
      ReadWrite,
  }

  /// 共享于 WorkerRunSummary / WorkerDispatchedRun / WorkerBriefEvent / WorkerWakeItem 的工作区投影。
  #[serde(tag = "mode", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerRunWorkspace {
      Inherit,
      Isolated {
          workspace_id: Option<WorkspaceId>,
          branch_or_change: String,
          /// W2 中为派发时钉死的父工作区完整 HEAD commit OID。
          base_ref: String,
      },
  }
  ```
- **批次与控制值类型**：
  - `DispatchOrigin::{ AgentTurn { source_turn_id: TurnId }, Explicit }`
  - `WorkerWakeMode::{ Auto, Manual }`
  - `WorkerAccess::{ Enabled, Disabled }`（跨 crate/RPC 签名避免裸 `bool`）
  - `WorkerProviderSnapshot { instance_id: Option<ProviderInstanceId>, driver_kind: DriverKind, label: String }`（随 run 固化历史展示信息，与活跃 Provider 删除解耦）
  - `WorkerProtectionNotes { read_only: String, read_write: String }`（取代 `WorkerTarget.protection_note`）
- **子任务生命周期、变更摘要与投递状态机**（`child_turn_id: TurnId` 作为 `WorkerRun` 固有字段在结算后继续保留，便于审计与 UI 直跳子回合；`changes` 为 `Completed` 必填字段，无 `Option` / `#[serde(default)]`）：
  ```rust
  #[serde(tag = "state", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerRunStatus {
      Running,
      Settled {
          outcome: WorkerRunOutcome,
          settled_at_ms: i64,
          delivery: WorkerDeliveryState,
      },
  }

  #[serde(tag = "kind", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerRunOutcome {
      Completed {
          summary: WorkerResultSummary,
          usage: Option<WorkerTurnUsage>, // 由该 child_turn_id 已提交 UsageReported 增量汇总
          changes: WorkerChangeReport,
      },
      Failed { code: String, message: String },
      Cancelled { reason: WorkerCancelReason },
  }

  #[serde(tag = "kind", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerChangeReport {
      NotTracked,
      Summary(WorkerDiffSummary),
      Unavailable { reason: String },
  }

  pub struct WorkerDiffSummary {
      pub total_files: u32,
      pub total_additions: u32,
      pub total_deletions: u32,
      pub is_truncated: bool,
      pub files: Vec<WorkerChangedFile>,
  }

  pub struct WorkerChangedFile {
      pub status: DiffFileStatus,
      pub path: String, // 由 FileDiff::display_path() 填充（兼容 Deleted）
      #[serde(default, skip_serializing_if = "Option::is_none")]
      #[ts(optional)]
      pub old_path: Option<String>, // 仅 DiffFileStatus::Renamed 时填充
      pub additions: u32,
      pub deletions: u32,
      pub is_binary: bool,
  }

  #[serde(tag = "kind", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerResultSummary {
      Text { text: String, truncated: bool },
      EmptyAfterDenial { denied_tool_count: u32 },
      Empty,
  }

  #[serde(tag = "state", rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerDeliveryState {
      Pending,
      Claimed { parent_turn_id: TurnId },
      UncertainDelivery { parent_turn_id: TurnId },
      Submitted { parent_turn_id: TurnId },
  }

  #[serde(rename_all = "snake_case")]
  #[non_exhaustive]
  pub enum WorkerCancelReason {
      UserStopAll,
      WorkerCancel,
      WorkspaceRemoved,
      ParentRemoved, // 预留：当前 PR 2 仅允许删除空闲线程，harn-daemon 暂未构造
  }
  ```

### 2.2 Daemon 侧职责边界（不造无状态空壳 Struct）
- **`WorkerBridgeAuth`**（`runtime/workers/auth.rs`，私有字段结构体）：唯一持有可变鉴权状态（预分配代次、一次性 `bootstrap_token`、`PendingStartup` → `Active` 转换与撤销）。
- **`worker_policy`**（`runtime/workers/policy.rs`，纯模块函数）：4 家 `DriverKind` 的 `inherit` 评审默认模式与 `WorkerProtectionNotes`、硬上限常量、`WorkerBrief`/`WorkerWake` 确定性 prompt 装配，以及 `WorkerChangeReport` 两阶段序列化字节裁剪。
- **`turn_scheduler`**（`runtime/turn/scheduler.rs`，纯模块函数 + `DaemonRuntime` 方法）：`TurnInput`、由 `TurnInput` 派生的 `TurnOwnership` 与唯一仲裁器 `schedule_next_turn_locked`。

---

## 3. Turso 数据模型（直接合入 `0001_init.sql`）

> **预发布破兼容说明**：[turso_store/writer.rs](../../crates/harn-store/src/turso_store/writer.rs) 仅重放 `CREATE TABLE IF NOT EXISTS`，不会为既有表补列。更新 `0001_init.sql` 后，开发者本地旧 `~/.harn/state.db` 需清理重建。

### 3.1 现有表增量列
```sql
-- provider_instances 新增：是否允许作为被派发 Worker（默认开启，可在设置页按实例关闭）
allow_as_worker  INTEGER NOT NULL DEFAULT 1 CHECK (allow_as_worker IN (0, 1))

-- threads 新增：单列表达 ThreadRole（0 = User，>= 1 = Worker）与自动唤醒挂起标志
dispatch_depth   INTEGER NOT NULL DEFAULT 0 CHECK (dispatch_depth >= 0)
hold_auto_wake   INTEGER NOT NULL DEFAULT 0 CHECK (hold_auto_wake IN (0, 1))
```
- 人类新建线程及 Tab Hand Off 线程：`dispatch_depth = 0`（即使 Hand Off 设有 `parent_thread_id`）。
- 派发出的 Worker 线程：`dispatch_depth = parent.dispatch_depth + 1`、`parent_thread_id = parent.id`。即使父线程被删除触发 `ON DELETE SET NULL`，`dispatch_depth >= 1` 仍保持真实，不会被误判为根线程。

### 3.2 新增两张持久化表
```sql
-- 一次 worker_dispatch 调用形成的固定批次（1 batch = 1 join）
CREATE TABLE IF NOT EXISTS worker_batches (
    id                TEXT PRIMARY KEY,
    parent_thread_id  TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    source_turn_id    TEXT,                -- AgentTurn 时非空；Explicit (CLI/UI) 时为 NULL
    wake_mode         TEXT NOT NULL DEFAULT 'auto' CHECK (wake_mode IN ('auto', 'manual')),
    request_key       TEXT NOT NULL,       -- 幂等键（配合下方双部分唯一索引兼容 NULL）
    request_hash      TEXT NOT NULL,       -- 规范化参数摘要，用于同 key 参数冲突拒绝
    created_at_ms     INTEGER NOT NULL
) STRICT;

-- 批次内的单个子任务执行记录（parent_thread_id 由 worker_batches 推导，避免冗余列）
CREATE TABLE IF NOT EXISTS worker_runs (
    id                    TEXT PRIMARY KEY,
    batch_id              TEXT NOT NULL REFERENCES worker_batches(id) ON DELETE CASCADE,
    ordinal               INTEGER NOT NULL CHECK (ordinal >= 0),
    worker_thread_id      TEXT REFERENCES threads(id) ON DELETE SET NULL,
    child_turn_id         TEXT NOT NULL,   -- 派发单事务预留并在结算后保留的精确子回合 ID
    write_access          TEXT NOT NULL CHECK (write_access IN ('read_only', 'read_write')),
    workspace_mode        TEXT NOT NULL CHECK (workspace_mode IN ('inherit', 'isolated')),
    workspace_id          TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    workspace_json        TEXT,            -- inherit 为 NULL；isolated 为 {"branch_or_change","base_ref"}
    provider_instance_id  TEXT REFERENCES provider_instances(id) ON DELETE SET NULL,
    provider_driver_kind  TEXT NOT NULL CHECK (provider_driver_kind IN ('codex', 'agy', 'qwen', 'cursor')),
    provider_label        TEXT NOT NULL,
    brief                 TEXT NOT NULL,
    state                 TEXT NOT NULL CHECK (state IN ('running', 'completed', 'failed', 'cancelled')),
    outcome_json          TEXT,            -- 严格经 WorkerRunOutcome 编解码；running 时为 NULL
    delivery_state        TEXT NOT NULL DEFAULT 'pending'
                          CHECK (delivery_state IN ('pending', 'claimed', 'uncertain_delivery', 'submitted')),
    delivered_to_turn_id  TEXT,            -- delivery_state != 'pending' 时非空
    created_at_ms         INTEGER NOT NULL,
    settled_at_ms         INTEGER,
    UNIQUE (batch_id, ordinal),
    CHECK (
        (state = 'running' AND outcome_json IS NULL AND settled_at_ms IS NULL
            AND delivery_state = 'pending' AND delivered_to_turn_id IS NULL)
        OR
        (state IN ('completed', 'failed', 'cancelled') AND outcome_json IS NOT NULL AND settled_at_ms IS NOT NULL)
    ),
    CHECK (
        (delivery_state = 'pending' AND delivered_to_turn_id IS NULL)
        OR
        (delivery_state != 'pending' AND delivered_to_turn_id IS NOT NULL)
    ),
    CHECK (
        (workspace_mode = 'inherit' AND workspace_id IS NULL AND workspace_json IS NULL)
        OR
        (workspace_mode = 'isolated' AND workspace_json IS NOT NULL)
    )
) STRICT;

-- SQLite/Turso UNIQUE 中 NULL 互不相等，拆成两条部分唯一索引保证 AgentTurn 与 Explicit 幂等均可靠
CREATE UNIQUE INDEX IF NOT EXISTS idx_worker_batches_idempotency_turn
    ON worker_batches(parent_thread_id, source_turn_id, request_key)
    WHERE source_turn_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_worker_batches_idempotency_explicit
    ON worker_batches(parent_thread_id, request_key)
    WHERE source_turn_id IS NULL;

CREATE INDEX IF NOT EXISTS idx_worker_batches_parent
    ON worker_batches(parent_thread_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_worker_runs_delivery
    ON worker_runs(batch_id, state, delivery_state);

-- 同一子 Worker 线程同时最多只有 1 个 running run，从数据库约束杜绝并发追问踩踏
CREATE UNIQUE INDEX IF NOT EXISTS idx_worker_runs_active_child
    ON worker_runs(worker_thread_id)
    WHERE state = 'running' AND worker_thread_id IS NOT NULL;
```

### 3.3 纯查询推导与单事务不变量（零内存影子状态）
- **未消费终态结果**：`state IN ('completed', 'failed', 'cancelled') AND delivery_state = 'pending'`。
- **可自动唤醒的 `Auto` Batch**：`wake_mode = 'auto'`，该 `batch_id` 内不存在 `state = 'running'` 的行，且至少存在 1 条 `delivery_state = 'pending'` 的终态结果（存在 `uncertain_delivery` 的 batch 不自动重放，留待人工显式重试）。
- **手动部分唤醒（`worker.wake_now`）**：对指定 `batch_id`（任意模式）或缺省 `batch_id` 时限定 `WorkerStatusFilter::AutoOnly`（排除 `Manual` 批次）原子 claim 当前 `delivery_state = 'pending'`（或经 `retry_parent_turn_id` 显式确认重放指定 `uncertain_delivery` attempt 及同批 `pending`）的子集，并按 `MAX_WAKE_PROMPT_BYTES` 截断尾部留在 `pending`；仍在 `running` 的兄弟 run 保持原属 batch，后续全部终态后再自然处理。
- **单事务派发与原子占用（消除人类抢占缝隙）**：`dispatch_worker_batch` 在同一 `Immediate` 事务内完成：① 幂等键/参数哈希查重（命中同 key 同 hash 直接回放已有 batch，绝不重复拉起；同 key 异 hash 拒绝）；② 插入本次新建的 `new_workspaces`（复用 `writer/catalog.rs` 内部 `exec_create_workspace`）；③ 创建 `worker_batches`；④ 创建新建 child `threads`（各自指向显式 `workspace_id`）；⑤ 将所有目标 child `threads`（含跨工作区复用 `ExistingWorker`，移除 `AND workspace_id = ?5`）校验可启动并直接跃迁为 `Running { turn_id: child_turn_id }`；⑥ 为各子线程追加 `EventKind::WorkerBrief`；⑦ 插入全部 `worker_runs(state='running', child_turn_id, write_access, workspace_mode, workspace_id, workspace_json)`；⑧ 为父线程追加 `EventKind::WorkerDispatched`。任何人工发消息或队列出队在事务内因 `Running` CAS 检查必然被拒。

---

## 4. 协议、投影边界、鉴权与桥接

### 4.1 `harn-protocol` 增量契约
所有新增类型通过 `HARN_UPDATE_TS=1 cargo test -p harn-protocol` 同步生成 [protocol.ts](../../apps/web/src/generated/protocol.ts)：

1. **枚举与既有 DTO 扩展**
   - `Thread` 新增 `role: ThreadRole`、`hold_auto_wake: bool`；`ProviderInstance` 新增 `allow_as_worker: bool`。
   - `ClientKind` 为 `Desktop | Cli | Web`；`SystemHelloParams` 仅含 `protocol_version` 与 `client_kind`（`#[serde(deny_unknown_fields)]`）。Worker Bridge 握手下沉为 `harn-daemon` 内部私有的 `internal.worker_bridge_hello`（仅本机 Unix Socket 接受，携带 `protocol_version` 与一次性 `bootstrap_token`，不进入 `harn-protocol` 与 `protocol.ts`）。
   - `EventKind` 与强类型 `EventPayload` 新增 **3 个**规范事件变体（**不再定义 `WorkerCompleted`**，进度与终态统一以 `worker_batches` / `worker.batch_changed` 为单一真相源，消除双真相源与崩溃漏写窗口）：
     - `WorkerDispatched`（父线程）：`batch_id`、`wake_mode`、`runs[]`（含 `run_id`、`worker_thread_id`、`child_turn_id`、`workspace: WorkerRunWorkspace`、`write_access: WorkerWriteAccess`、`provider` 快照、`brief_preview`）
     - `WorkerBrief`（子线程回合起点）：`batch_id`、`run_id`、`parent_thread_id`、`brief`、`paths`、`workspace: WorkerRunWorkspace`、`write_access: WorkerWriteAccess`
     - `WorkerWake`（父线程唤醒回合起点）：`runs[]` 摘要列表（`batch_id`、`run_id`、`worker_thread_id`、`child_turn_id`、`workspace: WorkerRunWorkspace`、`outcome_kind`、`summary`、`changes: WorkerChangeReport`）
2. **复用并扩展投影通知（防爆帧 + 零闪烁）**
   - `CatalogChangedNotification` 新增：
     - `ProviderWorkerAccessUpdated { instance_id, allow_as_worker, updated_at_ms }`
     - `ThreadHoldAutoWakeUpdated { thread_id, workspace_id, hold_auto_wake, updated_at_ms }`
     - `ThreadRemoved { thread_id, workspace_id, detached_child_ids }`（PR 2 `thread.delete` 新增）
   - 子线程创建直接复用 `CatalogChangedNotification::ThreadUpserted`。
   - 新增独立有界推送通知 **`NOTIF_WORKER_BATCH_CHANGED`**（`worker.batch_changed`），载荷 `{ parent_thread_id, workspace_id, batch: WorkerBatchSummary }`（`workspace_id` 恒为**父线程所属工作区**，快照与实时路由统一按父工作区执行 `workspace_filter` 过滤）。
   - 新增 **`NOTIF_PROJECTION_SNAPSHOT_END`**（`projection.snapshot_end`）：队列单条上限已达 `12 MiB`（[queue.rs:14](../../crates/harn-daemon/src/runtime/queue.rs#L14)），绝不将多条队列或批次合并进单帧 `CatalogSnapshotNotification`（帧上限 `16 MiB`）；保持每条 `thread.queue_changed` 与每个 `worker.batch_changed` 为独立有界帧，在初始订阅与 live lag recovery 快照序列末尾发送 `projection.snapshot_end`，供前端在 lag recovery 期间暂存并一次性原子应用，彻底消除中间闪烁并保留 `workspace_filter` 行为。
3. **新增 RPC 方法**
   - `provider.set_worker_access`: 切换单个 `provider_instance_id` 的 `WorkerAccess::{Enabled, Disabled}`。
   - `worker.list_targets` / `worker.dispatch` / `worker.status` / `worker.cancel`: 同时供 MCP 桥接与 Slice 2 `harn worker` CLI 调用（`worker.status` 亦支持前端按 `batch_id` 按需加载历史批次）。
   - `worker.wake_now`: 供 Web UI / CLI 手动以当前未消费终态结果唤醒父线程（支持显式确认重放指定 `UncertainDelivery` attempt）。
   - `worker.stop_all`: 供 Web UI / CLI 在父线程回合中或回合间停止整组活跃 Worker。

### 4.2 `WorkerBridgeAuth` 预分配代次与 `ConnectionPhase::WorkerBridge`
[launch.rs](../../crates/harn-daemon/src/runtime/turn/launch.rs) 与 [thread_runtime.rs](../../crates/harn-daemon/src/runtime/thread_runtime.rs) 原本在 `driver.start_session` 返回后才分配 `session_generation`，但 Codex `startup_readiness="connection"` 要求桥接在 `start_session` **期间**就完成 `system.hello` 握手。因此鉴权状态机升级为三阶段：

1. **启动前预分配（`WorkerBridgeAuth::reserve`）**：仅当 `thread.role.can_dispatch_workers(MAX_DISPATCH_DEPTH)` 为真时，在调用 `driver.start_session` **之前**预先分配 `session_generation`，返回 `(token, BridgeLease)` 并在 `WorkerBridgeAuth` 登记 `PendingStartup` 代次与一次性高熵 `bootstrap_token`。
2. **启动期一次性兑换（`redeem_bootstrap`）**：`harnd mcp-worker-bridge` 仅经 Unix Socket（`TransportKind::Unix`，拒绝 WebSocket）连接 `harnd.sock` 发送内部首帧 `internal.worker_bridge_hello { protocol_version, bootstrap_token }`；`rpc/dispatch.rs` 原子消耗 token，允许 `PendingStartup` 与 `Active` 代次切入 `ConnectionPhase::WorkerBridge(BridgeIdentity)`并返回 `{}`（同时阻断 `WorkerBridge` 连接上的内联 `subscribe_events` 与握手重放）。
3. **安装激活与撤销（`activate_generation` / `revoke_generation`）**：`install_session` 写入预分配 `generation` 后将该代次切为 `Active`；若 `start_session` 失败、会话被替换或关闭，立即撤销对应代次。
4. **每次准入复验**：`rpc/dispatch.rs` 对 `ConnectionPhase::WorkerBridge` 在路由层静态限定仅能调用 `worker.{list_targets, dispatch, status, cancel}`（拒绝 `thread.resolve_approval` 等一切其他 RPC）；桥接请求仍携带由 `--thread-id` 填入的 `parent_thread_id` 并经 `identity.bind(...)` 校验匹配，且在每次变更准入时复验：代次仍为 `Active`、父线程处于活跃 `Running { turn_id }` 且未 `cancel_requested`、工作区未处于删除中（其中桥接调用 `worker_cancel` 限定 `AutoOnly`）。

### 4.3 `harnd mcp-worker-bridge` 与 4 工具契约
- **注入方式（零磁盘配置污染）**：经 `std::env::current_exe()` 获取绝对路径，仅对 `dispatch_depth < MAX_DISPATCH_DEPTH` 的活跃会话注入（绝不注入探测会话与子 Worker）：
  - **Codex**：`-c 'mcp_servers={"harn_workers"={command="<exe>", args=["mcp-worker-bridge", "--socket", "<sock>", "--thread-id", "<thread_id>"], env_vars=["HARN_WORKER_BOOTSTRAP"], required=true, startup_readiness="connection"}}'`（合并形式编码，见 `codex/config.rs`）+ 子进程专属 `.env("HARN_WORKER_BOOTSTRAP", token)`（`argv`/`stderr`/Debug 零明文；`--thread-id` 为 `mcp-worker-bridge` 必填参数）。
  - **ACP**：`acp::McpServer::Stdio` + `EnvVariable("HARN_WORKER_BOOTSTRAP", token)`。
- **协议细节**：对 `initialize` 前后的探测请求（如 Codex `0.177.3` 与 Agy `1.5.30` 首发的 `server/discover`）干净返回 JSON-RPC `-32601 Method not found`。

| MCP 工具 | MCP Annotations | 参数与行为契约 |
| :--- | :--- | :--- |
| `worker_list_targets` | `readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false` | 参数 `{}`。查 `allow_as_worker = 1` 实例，走 `HealthProbeCache(CachedOrProbe)` + `Quotas::availability()` 返回：`provider_instance_id`、`label`、`driver_kind`、`protection: { read_only, read_write }`、可用 `models`（含各自 effort 目录）、实时配额状态。 |
| `worker_dispatch` | `readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false` *(实测 Codex `ask`/`auto` 下 0 弹窗)* | 参数 `{ tasks: [...], idempotency_key? }`（单批数量受 `MAX_WORKERS_PER_BATCH` 限制）。`FlatTask` 接受可选 `workspace_mode: "inherit" \| "new_child"`（不加 `#[serde(default)]` 以保留缺省态）与 `branch_name`；在边界校验解码为 `WorkerTaskSpec`（校验 `provider_instance_id` XOR `worker_thread_id`；`worker_thread_id` 分支拒绝 `model_id`、`workspace_mode` 与 `branch_name`；`provider_instance_id` 分支缺省展开为 `Inherit {}`，非 `new_child` 拒绝 `branch_name`）。工具描述注明 `new_child` 从父工作区已提交 `HEAD` 派生且不提供 OS/shell 沙箱。由 daemon 填入活跃 `source_turn_id` 与 `wake_mode = Auto`；单事务落库并原子占用子线程后**立即返回**序列化后的 `WorkerDispatchResult`（`content[0].text` 顶层为 `{"batch": WorkerBatchSummary}`）。幂等键优先级：`idempotency_key` → `_meta.callId` → `next_worker_batch_id()`（`wbt_...`，仅对携带同键重试去重）。 |
| `worker_status` | `readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false` | 参数 `{ batch_id? }`。只读查询当前父线程的 **`Auto` 批次**（不混入人类发起的 `Manual` 批次）活跃/近期 `WorkerRunStatus` 与截断结果（不含子线程 `ThreadStatus` / `NeedsDecision`），**不消费唤醒**。 |
| `worker_cancel` | `readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false` | 参数 `{ run_id }`。按 `(run_id, child_turn_id)` 精确取消单个运行中子任务；对已终态 run 幂等返回当前终态。 |

---

## 5. 运行时核心引擎与并发不变量

### 5.1 统一 `TurnInput`、派生 `TurnOwnership` 与原子 `WorkerCommitEffect`
- **`TurnInput`**（取代 `launch.rs` 中硬编码的 `QueuedMessage`）：
  ```rust
  pub(in crate::runtime) enum TurnInput {
      /// 人工直发或 FIFO 队列出队；绝不隐式吞并或消费任何未投递 Worker 结果。
      User {
          message: QueuedMessage,
          source: UserTurnSource, // Direct | Dequeued(ThreadQueue)
      },
      /// 派发给 Worker 子线程的任务简报（dispatch 单事务已落库 Running + WorkerBrief）。
      WorkerBrief {
          brief: WorkerBriefEvent,
          wake_mode: WorkerWakeMode,
          reasoning_effort: Option<String>,
      },
      /// 一批或多批已就绪 Worker 结果汇总唤醒父线程（受 MAX_WAKE_PROMPT_BYTES 预算裁剪）。
      WorkerWake {
          runs: Vec<WorkerWakeItem>, // 构造保证非空
      },
  }
  ```
- **`TurnOwnership`** 直接从 `TurnInput` 派生并存入 `ActiveTurnState`，决定终态行为（不维护平行状态）。
- **原子提交与独立投递确认**：
  - `ThreadTransitionCommit` 携带可选 `worker_effect: Option<WorkerCommitEffect>`：
    - `ClaimWake { mode: WakeClaimMode, run_ids }`（`PendingOnly | RetryUncertain { attempt_turn_id }`）：父线程 `Idle/Ready -> Running { turn_id }` + 写 `WorkerWake` + 将目标 `Pending`（或指定 `UncertainDelivery`）run 置为 `Claimed { parent_turn_id }` 落在同一事务；
    - `SettleRun { run_id, expected_child_turn_id, outcome, settled_at_ms }`：子线程终态跃迁（`Completed`/`Cancelled`/`Failed`/`StoreError` 全覆盖）与 `worker_runs` 结算落在同一事务，彻底杜绝子线程已 `Idle` 而 run 仍 `running` 的崩溃分裂。
  - `Claimed -> Submitted` / `UncertainDelivery` / `Pending` 回滚走**独立存储操作**（因 `send_turn` 返回 `Ok(stream)` 时父线程保持 `Running`，不涉及线程状态 CAS）：
    - 确定未发送失败（`prepare_send_context`、`persist_turn_start_events`、`ensure_live_session`、`finish_launch_cancel_if_requested`）→ 回滚 `Claimed -> Pending` 并置 `hold_auto_wake = 1`（`ensure_live_session` 失败时父线程同时转 `Error`）；
    - `send_turn` 返回 `Ok(stream)` → 标记 `Submitted { parent_turn_id }`；
    - 进入 `send_turn` 后发生断连/错误（如 [codex/session.rs](../../crates/harn-agent/src/codex/session.rs) 写入 stdin 后报 `SessionClosed`）→ **禁止静默自动重放**，标为 `UncertainDelivery { parent_turn_id }` + 父线程 `Error` + `hold_auto_wake = 1`，留待用户显式重试（保留 [annotations.rs](../../crates/harn-daemon/src/annotations.rs) 对 `send_message_inner` 返回时机与 `user_event_seq` 的契约）。

### 5.2 关闭单事务 `Running` 启动缝隙与 `ProjectionHub` 防死锁
- **关闭取消竞态（[thread_runtime.rs](../../crates/harn-daemon/src/runtime/thread_runtime.rs)）**：`dispatch_worker_batch` 在单事务提交子线程 `Running { child_turn_id }` 后、释放派发屏障/锁之前，立即在 `ThreadRuntime` 中为全部子线程注册 `ActiveTurnPhase::Launching`（与现有 [launch.rs](../../crates/harn-daemon/src/runtime/turn/launch.rs) 一致），确保任何并发 `thread.cancel_turn` 或 `workspace.remove` 都确定性路由给 `CancelOwner::Launcher`，不会误落入 `CancelOwner::Caller`。子线程异步启动任务纳入 daemon-owned work 管理。
- **`ProjectionHub` 不可重入铁律**：`projection_barrier` 为写优先 `RwLock`，`worker_dispatch` 绝不可在已持 `catalog()`（`barrier.read()`）时重入 `append()`（再次 `barrier.read()`），亦不可在 `DispatchOrder` 下重入 `lock_catalog_mutation()`。在 `Publication<'_, DispatchOrder<'_>>` 提供单次 `barrier.read()` 下的组合锁序（`catalog_publish_lock` → `event_append_lock`）与窄方法 `publish_workspace`，一次性按 `WorkspaceUpserted` → `ThreadUpserted` → `ThreadStatusChanged` → `FocusCountsChanged` → `EventAppended`（各子 `WorkerBrief` 用自身 `workspace_id`，末尾 `WorkerDispatched` 用父 `workspace_id`）→ `worker.batch_changed` 广播。

### 5.3 唯一调度仲裁器 `schedule_next_turn_locked(thread_id)` 与同构终态规则
- **调用时机（3 处）**：① 线程到达 `CompletedCommitted`；② `Auto` 子 run 在**全部退出路径**（正常完成、启动失败、取消、EOF、存储兜底）结算并释放 `lock_thread(child)` 后再获取 `lock_thread(parent)`；③ 用户显式队列 `Resume`（存在活跃/就绪 auto worker 时；否则直接 `claim_queue_head_locked`）。手动 `worker.wake_now` 直接调用 `claim_wake_locked`（显式唤醒 `Auto` 批次且无剩余 `Pending`/`UncertainDelivery` `Auto` run 时自动清除 `hold_auto_wake`）。
- **锁顺序铁律**：任意代码路径**永不同时持有两把 `lock_thread`**；**绝不在持有 `lock_catalog_mutation()` 时获取 `lock_thread()`**。
- **仲裁优先级（确定性规则）**：
  1. 自动调度仅接受 `Idle | Ready`（`Error` 态排除在自动调度之外，仅允许人工显式 `Resume` 或 `wake_now` 重试）；若 `thread.hold_auto_wake == true`（且非显式 `wake_now`），返回 `None`；
  2. 查询所有就绪的 **`Auto`** batch（不含 `running`、不含 `uncertain_delivery`、至少 1 条 `pending`）：若非空，合并为 **1 次 `TurnInput::WorkerWake`** 并 claim；
  3. 否则，若当前**不存在任何 `running` 的 `Auto` 子 run**，且 `thread_queue` 未暂停且非空：弹出队首 claim **`TurnInput::User`**（保证 `Queue next` 自然排在活跃 `Auto` Worker 与自动汇总之后；`Manual` 批次绝不阻塞队列）；
  4. 否则返回 `None`。
- **同构 `TurnCompleted` 规则（保持 5 态 `ThreadStatus` 不变）**：
  1. 若本线程有未完结的 **`Auto` 子 run**（`running` 或 `pending`）→ 转入 **`Idle`**（不发假 `Ready`）；*(注：深度 ≥ 2 时“暂不向上交卷”尚未在 `runtime/turn.rs` 检查 `outstanding`，当前受 `MAX_DISPATCH_DEPTH = 1` 保护，待放开深度时补齐。)*
  2. 否则，若本次回合为 `WorkerRun`：
     - `wake_mode == Auto` → 子线程转入 **`Idle`**，单事务提交 `SettleRun`，释放子锁后锁父线程广播 `worker.batch_changed` 并调用 `schedule_next_turn_locked(parent)`；
     - `wake_mode == Manual` → 子线程转入 **`Ready`**（通知人类核对），单事务提交 `SettleRun`，释放子锁后广播 `worker.batch_changed`（不自动唤醒父线程）；
  3. 否则（人工直发 / 队列出队 / `WorkerWake` 最终汇总）→ 转入 **`Ready`**。

### 5.4 拒审空输出、取消、删除与无条件重启恢复
- **拒审空输出与完整结果采集**：`TurnStream.result`（`Option<WorkerResult>`）记录 `denied_tool_count: u32` 与本回合已提交的 `UsageReported` 增量；结果提取兼容 Codex `final_answer` 与无 phase 标记的 ACP 助手输出，按 `WorkerResultSummary::{Text, EmptyAfterDenial, Empty}` 明确落库。
- **`worker.stop_all`**：在 `lock_thread(parent)` 下，**仅**当父线程存在至少一条处于 `Running` / `Pending` / `Claimed` / `UncertainDelivery` 的 `Auto` run 时置 `AutoWakeHold::Hold`（并广播 `ThreadHoldAutoWakeUpdated`）；同时暂停父线程队列（即使父线程当前为 `Idle`）、取消父线程活跃回合（若有），收集其活跃子 run 后释放父锁，按 `(run_id, child_turn_id)` 经既有取消归属路径逐个取消子线程。
- **删除工作区（`workspace.remove` / `project.remove`，见 [workspace.rs](../../crates/harn-daemon/src/workspace.rs)）**：持 `project_guard` 后，**在立 `guard_removing` 与 `teardown_sessions_for_threads` 之前**，若待删父线程存在位于待删工作区集合之外的 `running` `worker_runs`（典型场景：`KeepChildren` 删除仍有运行中隔离 child 的父工作区），直接返回 `InvalidStateTransition` 拒绝（防止 `worker_runs` 被取消/级联删除后存活 child 终态回滚并永久卡在 `Running`/`NeedsDecision`；`RemoveChildren`、`project.remove` 与 idle `KeepChildren` 不受影响）。通过后再立 `guard_removing` 围栏 → 收集待删工作区的 `thread_ids`（避免与不持 `project_guard` 的 `thread.create` 竞态） → `teardown_sessions_for_threads` 停活跃会话 → **在可失败的磁盘删除之前**结算全部受影响残留 `running` run（若删磁盘/DB 失败，对有被取消 run 的本地父线程置 `AutoWakeHold::Hold`）→ 删磁盘 → 单事务 `delete_workspaces`（事务内收集并重载受 `worker_thread_id` / `workspace_id` 置空影响的存活父批次）→ 在 `CatalogOrder` 下推送这些受影响 `worker.batch_changed`（覆盖按父 `workspace_filter` 订阅的客户端）→ 释放锁后**仅**对本次新取消的 `settled_batches` 调用 `worker_settled`。
- **删除单个线程（`thread.delete`，PR 2 选项 B，见 [threads.rs](../../crates/harn-daemon/src/runtime/threads.rs) 与 [turso_store/writer/thread.rs](../../crates/harn-store/src/turso_store/writer/thread.rs)）**：**不**取消或结算活跃 run。按 `lock_project → lock_thread → lock_catalog_mutation` 锁序（不持 `annotation_locks`，极窄并发下由外键拒绝回写使批注安全保持 `open`），调用 `Store::delete_idle_thread` 在单次 `Immediate` 事务内校验：若线程为 `running`/`needs_decision`、队列非空、存在 `running`/`claimed` 子 run、`hold_auto_wake == false` 时存在 `pending`/`uncertain_delivery` `Auto` 子 run、或自身为运行中 worker，则直接返回 `-32002`（`InvalidStateTransition`）拒绝。允许删除空闲/`Ready`/`Error` 线程（含挂起 `Auto` 或已结算 `Manual` 批次），事务内清空 `diff_annotations.sent_turn_id`、级联删除 `worker_batches`、解绑存活子线程（返回排序 `detached_child_ids`）、置空存活父批次 `worker_thread_id` 并回读受影响批次；随后在 `catalog` 锁内撤销 `worker_auth`、摘除会话槽位、清 `StreamHub` 与 `UsageLedger` 并依次广播 `ThreadRemoved`、受影响 `worker.batch_changed` 与 `focus.counts_changed`；释放 `catalog` 锁后在 `project`+`thread` 锁下有界关闭空闲会话（`6s` 单次上限），再释放线程锁并移除锁表项。
- **无条件启动恢复（见 [turso_store/writer/thread.rs](../../crates/harn-store/src/turso_store/writer/thread.rs)）**：启动恢复**不得**在 `targets.is_empty()`（无活跃线程）时早退，必须无条件执行：① 将全部 `worker_runs WHERE state = 'running'` 结算为 `Failed(daemon_restarted)`；② 将全部 `delivery_state = 'claimed'` 转为 `UncertainDelivery`；③ 对存在未消费或不确定投递 `Auto` run 的父线程置 `hold_auto_wake = 1`，保留全部已完成结果供用户显式决定 `Wake now`，绝不静默重跑。

---

## 6. 驱动升级与默认权限策略

### 6.1 默认权限模式与诚实标签（4 家开箱可用）
| `DriverKind` | `inherit` 只读模式 | `new_child` 写入模式（复用 `resolve_default_permission_mode`） | `protection.read_only` | `protection.read_write` |
| :--- | :--- | :--- | :--- | :--- |
| `codex` | `read-only`（`on-request` × `read-only` × `user`） | 静态 `auto`（`on-request` × `workspace-write` × `auto_review`） | `Sandboxed read-only (prompts on escalation)` | `Workspace-write sandbox (auto-review on escalation)` |
| `qwen` | `dontAsk`（未声明退回 `default`） | 按声明偏好回退：`auto` → `acceptEdits` → `default` | `Blocks writes & shell (subject to saved Qwen rules)` | `Default edit mode (auto / acceptEdits / default by advertised support; no OS sandbox)` |
| `agy` | `default` | 按声明偏好回退：`auto` → `accept-edits` → `default` | `Prompts before edits & commands` | `Default edit mode (auto / accept-edits / default by advertised support; no OS sandbox)` |
| `cursor`（`cursor-agent`） | `plan` | 按声明偏好：`agent` | `Advisory read-only (no runtime shell block)` | `Agent mode (no OS/shell sandbox from worktree)` |

### 6.2 驱动升级清单
1. **Codex（[crates/harn-agent/src/codex/](../../crates/harn-agent/src/codex/)）— PR 2（`W1.2`）落地**：
   - `SessionStartSpec` 增加内部专属 `worker_bridge: Option<WorkerBridgeSpec>`，以合并格式 `-c 'mcp_servers={"harn_workers"={..., env_vars=["HARN_WORKER_BOOTSTRAP"], required=true, startup_readiness="connection"}}'` 编码并仅经子进程 `.env(...)` 传 token（`argv`/`stderr`/Debug 零明文）。
   - [translator/approvals.rs](../../crates/harn-agent/src/codex/translator/approvals.rs) 识别 `mcpServer/elicitation/request`（仅限 `mode == "form"`、`_meta.codex_approval_kind == "mcp_tool_call"` 且存在 `turnId` 或 `active_id`），使用独立 `PendingServerRequestKind::McpElicitation` 变体（不假定存在 `item_id`），按 `_meta.persist` 映射允许的持久化选项并正确编码 `{"action": "accept", "content": {}, ...}` / `{"action": "decline", "content": null}`；其他表单/URL elicitation 保持 `-32601`。
2. **ACP（[crates/harn-agent/src/acp/driver.rs](../../crates/harn-agent/src/acp/driver.rs)）**：
   - `session/set_config_option(Mode)` 优先 + 续聊重设模式 **✅ 已在 `R3` 完成**；
   - PR 2（`W1.2`）补齐将 `SessionStartSpec.worker_bridge` 转为 `acp::McpServer::Stdio` + `EnvVariable("HARN_WORKER_BOOTSTRAP", token)` 注入。

---

## 7. Web 前端状态与交互

1. **状态与无闪烁原子同步（[catalogReducer.ts](../../apps/web/src/state/catalogReducer.ts) & [workbenchController.ts](../../apps/web/src/state/workbenchController.ts)）**
   - `CatalogState` 新增 `workerBatches: Record<ThreadId, WorkerBatchSummary[]>`（与 `queues` 同构），删除项目/工作区/线程同步 `omitKeys`（收到 `thread_removed` 时同步不可变解绑子线程与 `worker_thread_id`；`W2` 收到 `workspaces_removed` / `project_removed` 时同步将存活线程被删父线程的 `parent_thread_id` 置 `null`，并对存活 `workerBatches` 按 `threadIds` 清 `worker_thread_id`、按 `workspaceIds` 清 `workspace.workspace_id`，保留 `branch_or_change`/`base_ref` 快照），插入 `Worker` 子线程不抢占 `activeThreadByWs`。
   - 保留独立有界 `thread.queue_changed` 与 `worker.batch_changed` 帧，在 live lag recovery 收到 `catalog.snapshot` 后缓存后续投影直到 **`projection.snapshot_end`** 再一次性原子提交，消灭中间闪烁。
   - **Diff 刷新修正**：`NOTIF_EVENT_APPENDED` 收到 `turn_completed` 且匹配当前活跃工作区即触发静默 Diff 刷新（不再只依赖 `ThreadStatus::Ready`）。
2. **对话舞台与导航体验**
   - **独立 Worker Batch 卡片（放在 `WorkRail` 外部！）**：[TimelineStream.tsx](../../apps/web/src/components/stage/TimelineStream.tsx) 在回合完成后会自动折叠 `WorkRail`，因此 `WorkerDispatched` 对应的 Worker Batch 卡片**必须渲染在 `WorkRail` 外部**（与 `HandoffCard` 同级），按 `batch_id` 实时合并 `workerBatches`（历史 batch 按需经 `worker.status` 加载），逐行展示目标实例、brief 摘要、实时状态（运行中 / `Needs approval → Open worker` / 完成 / 失败 / `EmptyAfterDenial`），`W2` 增加分支/change 标签与 `N files (+A / -D)`（`is_truncated` 标出截断/部分统计，`Unavailable` 显示 `Changes unavailable`；`Completed` 下即使 `summary` 为 `empty` 或 `empty_after_denial` 也渲染 `changes`），点击直达对应子线程与精确 `child_turn_id`（`worker_thread_id != null` 时可用）；手工分组标题为 `Manual workers`。
   - **时间线事件样式**：`WorkerBrief` 渲染为子线程顶部简洁任务标头（附返回父线程链接、`Read-only`/`Isolated write` 徽章、隔离分支标签与 `paths` 胶囊）；`WorkerWake` 渲染为父线程可折叠分隔条（展开项同步展示隔离分支标签与 `WorkerChanges` 变更摘要；`UncertainDelivery` 显式重试提示位于 `WorkerBatchCard` 与 `WorkerStatusBar`）。
   - **单槽 Live Status 条（`WorkerStatusBar`）**：父线程 `Idle` 或 `Error` 且存在活跃/挂起 `Auto` run 或待重试投递时，分别展示 `Waiting for workers (m/n)`（含 `Stop all`，当有待唤醒结果或需重试时显示 `Wake now` / `Retry wake`）、`Worker wake needs retry`（`Retry wake`）或 `Workers ready (n)`（`Wake now`，挂起态标 `held`）；`Queue next` 项显示 `After workers` 标签。
   - **线程栏 1 层分组与快捷键**：同工作区（`inherit`）`Worker` 子线程在顶部横向标签栏紧贴父线程右侧以缩进图标（`CornerDownRight`）展示并同步更新数字快捷键映射；`W2` 隔离工作区（`new_child`）子线程归属各自子工作区标签栏；子线程 `NeedsDecision` 仅由子线程计入 `FocusCounts` 冒泡至 `Mod+J`/`Mod+K`。
   - **设置页（`Settings → Workers`）**：独立的 [WorkersSettingsSection.tsx](../../apps/web/src/components/modals/settings/WorkersSettingsSection.tsx) 按驱动分组展示启用计数与带标签的 `Read-only` / `Isolated write` 两条诚实说明（`WorkerProtectionNotes`），每条账号行提供 `Allow as worker` 开关（经 `WorkerAccess`）。

---

## 8. 垂直切片（5-PR 实施计划）与验收

### Slice 1（`W1`）：同工作区并行评审 & 多轮同线程 Re-review（5 个独立全绿 PR · ✅ 已合并至 `main`）

| PR | 范围 | 核心交付 | 验收门禁 |
| :--- | :--- | :--- | :--- |
| **`W1.1`** | `harn-protocol` + `harn-store`（+ 全仓最小编译适配） | 锁定 §2 全部领域类型（`WorkerBatchId`/`WorkerRunId`/`ThreadRole`/`WorkerTaskSpec`/`WorkerTaskTarget`/`DispatchOrigin`/`WorkerWakeMode`/`WorkerAccess`/`WorkerProviderSnapshot`/`WorkerRunStatus`/`WorkerRunOutcome`/`WorkerResultSummary`/`WorkerTurnUsage`/`WorkerDeliveryState`/`WorkerCancelReason`、3 个事件变体、`worker.batch_changed`/`projection.snapshot_end`/`ThreadHoldAutoWakeUpdated`、`worker.*` RPC）与 `protocol.ts`；落地 §3 `0001_init.sql`、双部分唯一索引、`turso_store/writer/worker.rs` 单事务派发与原子 `ThreadTransitionCommit + WorkerCommitEffect`、独立投递状态更新与无条件重启恢复 | `harn-protocol` 往返 + TS 零漂移；`harn-store` 单测覆盖 Turso `NULL`/non-`NULL` 幂等唯一索引、同子线程并发唯一约束、单事务派发+回滚、部分 `wake_now` claim、重启恢复早退修复；全仓 CI 全绿 |
| **`W1.2`** | `harn-agent` | `SessionStartSpec.worker_bridge`、Codex bridge overlay + 脱敏、Codex `PendingServerRequestKind::McpElicitation`（`mcp_tool_call`）、ACP `stdio` bridge 注入 | Codex 配置脱敏/编码单测、`mcp_tool_call` elicitation 回放/mock 集成测试（批准/拒绝/非 `mcp_tool_call` 回 `-32601`）、ACP stdio bridge 注入测试；CI 全绿 |
| **`W1.3`** | `harn-daemon`（调度器与编排核心） | `runtime/workers/policy.rs`、`runtime/turn/scheduler.rs`（`TurnInput` + 派生 `TurnOwnership` + `schedule_next_turn_locked`）、`workers.rs`、`ProjectionHub` 单屏障组合锁序 + `projection.snapshot_end`、`ActiveTurnPhase::Launching` 原子注册、`workspace.rs` 删除围栏与结算顺序、无条件启动恢复接线 | `FakeAgentDriver` 全套确定性集成测试：并行快慢 + 审批冒泡 + `wake_now` 部分唤醒与延迟 sibling 再唤醒 + 同线程 Re-review + `stop_all`（含暂停空闲队列）+ `Queue next` 顺序 + `Manual` 不阻塞父线程 + 拒审空输出 + 删子/删父清理 + Turso 重启恢复与不确定投递不重放 |
| **`W1.4`** | `harn-daemon`（安全鉴权与 MCP 桥接） | `WorkerBridgeAuth` 预分配代次（`PendingStartup` → `Active` → `revoke`）、`ConnectionPhase::WorkerBridge` 静态白名单与准入复验、`harnd mcp-worker-bridge` 子命令（4 工具 + `server/discover` `-32601`） | token 防重放/启动期握手/代次失效/越权 RPC 拒绝/深度 1 不注入集成测试 + `mcp-worker-bridge` stdio 端到端测试 + 真机 Codex/Agy 跨模型派发与二轮复审实测 |
| **`W1.5`** | `apps/web` | `catalogReducer` `workerBatches` + `projection.snapshot_end` 原子收口、`turn_completed` Diff 静默刷新、独立于 `WorkRail` 的 Worker Batch 卡片、`WorkerBrief`/`WorkerWake` 时间线样式、`Waiting for workers` 控制条、线程栏 1 层分组与快捷键、设置页 `Allow as worker` + 写保护说明（后续演进为独立 `Workers` 设置页与 `WorkerProtectionNotes` 双说明） | Vitest（`catalogReducer`、`timelineProjection`、`liveMode`、`conversationUx`）全绿 + 浏览器连真实 `harnd` 全流程验收 |

### Slice 2（`W2`）：隔离并行开发（`new_child` Worktree）与 `harn worker` CLI（已完成）

#### 核心裁决（已与 Codex 只读审查对齐）
1. **无 `base_policy`**：`new_child` 固定从父工作区已提交 `HEAD` OID 派生（每批钉死一次），不检查脏树、不复制或 stash 未提交改动；`preflight_worktree_create(..., Child { parent_workspace_path, base_ref_override: Some("HEAD") })` 仅 `Ready` 放行，其余全部变体（非 Git、`ParentNotInRepository`、`UnbornRepository`、orphan `HEAD` 返回的 `BaseRefNotFound` 等）映射为 `InvalidParams`（`-32602`），子进程/IO 错误经 `map_vcs_error` 保留区分。
2. **可选分支名与混合批次**：`NewChild.branch_name` trim 后拒绝空白及同批显式重名，缺省自动生成 `harn-<WorkspaceId 末 10 位>` 并沿用 `MAX_AUTO_BRANCH_RETRIES = 8` 重试；单批允许混用 `Inherit`、`NewChild`、`ExistingWorker`。
3. **两段式幂等与锁边界**（避免持锁等待可能耗时 30s 的 `probe_single_instance`）：
   - `normalize_dispatch` → 鉴权 `(parent, origin)` → 检查 `can_dispatch_workers` → 在生成随机分支名与解析 `HEAD` 前计算规范化 `request_hash`；
   - 若 `idempotency_key` 非空，先做一次**无锁快路径**查重（与 `reserve_batch` 共用 `source_turn_id IS ?2` SQL 与 hash 校验），命中直接返回 `Replayed` 或冲突错误，避免已删子线程/已删 provider 阻断合法重放；
   - **锁外**仅解析 `NewThread` 的 provider 与 `permission_mode`（`resolve_default_permission_mode` 改为 `pub(super)`），不预构造 `contexts`；
   - 进入 `run_owned`，按 `project_guard -> ensure_not_removing(parent_ws) -> lock_thread(&parent)` 加锁，复查 bridge/parent 与幂等键，再锁内解析 `ExistingWorker`（校验子工作区未处于移除中，按 `worker_thread_id + parent_thread_id` 查询最新 `worker_runs` 恢复 `workspace` 与 `write_access`，含 `manual`）→ 单次 preflight 钉死 `base_oid` → 单次读取 `next_workspace_sort_order` 并按任务序 `saturating_add` 递增 → 逐个创建磁盘 worktree → `catalog_and_append()` 下提交 `reserve_workers`（保留事务内查重）→ 释放锁后对全部 `ClaimedTurn` 传 `context: None` 调用 `spawn_launch`（复用 `launch_turn -> prepare_send_context` 独立结算，避免提交后提前 `?` 卡死兄弟）。
4. **纯磁盘创建与 CAS 回滚**：
   - 删除死代码 `provision_child_worktree` / `provision_child_worktree_locked` / `ChildWorktreeProvisionRequest`，抽取 `workspace.create` 与 `worker_dispatch_with_origin` 共用的纯磁盘创建 helper。
   - `WorkspaceVcs` 新增必填 `delete_local_branch_at_oid(repo_root, branch_name, expected_oid)`（底层 `git update-ref -d refs/heads/<branch_name> <expected_oid>`，仅用于回滚新建分支，不在 W2 预埋未使用的 `Safe | Force`）。
   - `GitVcs::create_new_worktree_new_branch` 负责自身部分失败清理（如 `post-checkout` hook 返回 1 或 `resolve_commit_oid("HEAD")` 失败）：`worktree add` 前解析 `start_point` OID，失败后仅当 `normalize_path(&target_dir)` 已注册且 `wt.branch() == Some(&branch_name)` 时强制移除并在移除成功后 `delete_local_branch_at_oid`，绝不误删同名既有分支。
   - 调用方在 `create_child_workspace` 返回 `Ok` 后立即入栈再做 `path_to_utf8`；任一后续创建或 `reserve_workers` 失败时逆序回滚（`rollback_created_worktree` 返回 `bool`，仅 `true` 时删分支，ref 已移动仅 `warn` 保留）；**DB 提交成功后不再执行磁盘回滚**。
5. **终端 Diff 摘要与预算**：
   - `WorkerResult` 携带 `diff_target: Option<{ workspace_path, base_ref }>` 与 `changes: WorkerChangeReport`（默认 `NotTracked`）。`TurnCompleted` 时仅在 `restart_session_after_interrupt && cancel_requested`（会被改写为 `Cancelled`）或非 streaming 时跳过，在加 `lock_thread(&child)` **前**调用 `vcs.diff(workspace_path, AgainstBase { base_ref }, DiffDetail::Summary)`（失败映射 `Unavailable { reason }`，不将 `Completed` 改为 `Failed`），加锁后沿用既有检查。
   - 语义：沿用 `AgainstBase`，即 `merge-base(base_ref, HEAD)` 的累计差异（与 `workspace.diff` 一致；含复用 `ExistingWorker` 的历史改动；`reset` 到 `base_ref` 祖先且工作树干净时会报 0）。裁剪前记录 `total_files = diff.files.len()`、复用 `diff.total_additions`/`diff.total_deletions`，两阶段透传 `is_truncated`（含上游 `MAX_DIFF_FILES = 1_000` 与超大未跟踪文件）。
   - 预算：持久化 `<= 64` 条、`WorkerChangeReport` 整段序列化 JSON `<= 16 KiB`、`Unavailable.reason` 转义后 `<= 1 KiB`；`bound_wake_items` 在测 `overhead` 前将每条 `changes` 裁剪至 `<= 32` 条且整段序列化 JSON `<= 3 KiB`（8 路并行约占 24 KiB，在 64 KiB 内保留 `summary` 空间且不会因单条超限截空）。
6. **CLI 边界（`W2.2`）**：新增 `harn worker list | dispatch | status | cancel`（全部支持 `--json`；暂不加 `wake` / `stop-all`）。`dispatch` 支持 `--parent`、`--wake-mode manual|auto`（默认 `manual`）、`--idempotency-key`，单任务参数（`--provider` / `--worker-thread` 互斥、`--brief`、`--workspace-mode inherit|new-child`、`--branch`、`--model`、`--effort`、`--path`）与 `--tasks-file <path|->` 互斥；`--tasks-file` 采用规范 **`WorkerTaskSpec[]`**（与 `worker.dispatch` RPC 1:1 一致，`-` 读 stdin）。`status` 支持 `--parent`、`--batch`；`cancel` 支持 `--parent`、`--run`。
7. **明确延后**：`worker.status` 无 `batch_id` 时的跨批次分页（W1 既有 16 MiB 限制，后续可在 `WorkerStatusParams`/`Result` 纯增量加可选 `limit`/`cursor`，并保持 `worker_wake_now` 内部查询不分页）；`base_ref` 覆盖、`new_top_level`、`existing_workspace`、`JjWorkspace`、显式 `write_access`、`setup` hook 与 `RemoveWorkspaceModal` 预检提示。

| Slice | 范围 | 核心交付 | 验收门禁 |
| :--- | :--- | :--- | :--- |
| **`W2.1`** ✅ | `harn-protocol` + `harn-vcs` + `harn-store` + `harn-daemon` + `mcp_bridge` + `apps/web` + 本文档 | 协议类型（单次 `protocol.ts` 同步）、`delete_local_branch_at_oid` 与 `create_new_worktree_new_branch` 部分失败清理、`0001_init.sql` 原地加列 + `delete_workspaces` 回读受影响批次 + 幂等/复用/跨工作区运行检查、`worker_dispatch_with_origin` 两段式幂等与混合批次隔离派发、`KeepChildren` 拒绝保护、`DispatchOrder::publish_workspace`、`TurnStream` 锁前 diff 摘要与两阶段字节预算、`mcp_bridge` `FlatTask` 校验、Web（`WorkerBatchCard`/`WorkerBrief`/`WorkerWake` 分支与 diff 展示、独立 `WorkersSettingsSection` 双说明与开关、`catalogReducer` 清理两类链接与 `parent_thread_id`、`mockTransport` 同步） | `HARN_UPDATE_TS=1 cargo test -p harn-protocol`、`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo doc --workspace --no-deps`、`cargo test --workspace`、`(cd apps/web && npm run typecheck && npm test && npm run build)` 全绿 |
| **`W2.2`** ✅ | `harn-cli` + 集成测试 + `harn-roadmap-and-agents-guide.md` | `harn worker list \| dispatch \| status \| cancel`（含 `--json` 与 `WorkerTaskSpec[]` `--tasks-file <path\|->`）、CLI 互斥/参数与端到端集成测试、路线图状态更新 | 上述 Rust 全仓门禁全绿 |

---

## 9. 未来扩展与开放讨论项

### 9.1 深度 ≥ 2 预留清单（明确不在 MVP 内）

由于 `threads.dispatch_depth` 已在 MVP 落地，未来放开 `MAX_DISPATCH_DEPTH > 1` 时需在 `runtime/turn.rs` 补齐“无未完结 `Auto` 子 run 才向上交卷”的 `outstanding` 检查，并增量补齐以下 3 项治理能力：
1. **整树预算护栏**：增加 `root_thread_id` 与整棵树的最大总 run 数 / 总并发上限，防止多层扇出指数消耗配额；
2. **递归级联取消**：`worker.stop_all` 沿 `parent_thread_id` 递归取消整棵子树；
3. **多层树 UI 与审批面包屑**：将标签栏 1 层缩进升级为可折叠树或独立编排面板，注意力跳转（`Mod+K` / 审批项）展示完整祖先路径（如 `Root → Impl → Reviewer`）。

### 9.2 开放讨论项：多平台共存时的宿主工具路由（暂缓）
- **观察现象**：真机试用中，当宿主机 `~/.agents/skills/` 同时装有其他编排平台（如 `orca-cli` / `orchestration`）的全局 skill 时，即使 `harnd` 已成功注入 `harn_workers` MCP 桥，用户在 Harn 内以自然语言要求 Codex “派发 agy 评论这个项目”，模型仍可能优先命中全局 skill 而非 `harn_workers`（当前 `mcp_bridge.rs` 的 `initialize` 未返回 `instructions`，且工具描述偏泛）。
- **暂缓原因与待议点**：同一开发环境内往往并存多个 Agent 编排平台，不宜贸然用强硬系统指令压制宿主其他工具；后续再统一讨论合理边界（例如仅补齐清晰的 MCP `initialize.instructions` 与跨 Agent 工具描述、提供显式 `@worker` / 快捷入口，还是按宿主/环境做可配置引导）。
