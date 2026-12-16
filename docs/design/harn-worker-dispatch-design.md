# Harn 跨 Agent 异步 Worker 派发架构设计（Worker Dispatch）

> **日期**：2026-12-13（基线同步：2026-12-15） · **代码基线**：`add78d6`（已完成 Catalog 同步、纯 TS 外部 Store、HealthProbeCache、并发 RPC、Domain Refactor Tier 1 `R1`–`R4` / Tier 2 `T2.1`–`T2.4`，以及 Rust 模块拆分、Turso 存储优化、`StreamHub` 流式解耦与 commit-first 回合持久化）
> **关联文档**：[全产品领域重构计划（前置 R1–R4）](harn-domain-refactor-plan.md) · [Spike 4 实测报告](../spikes/spike4-worker-dispatch.md) · [对话交互规格](harn-conversation-ux-spec.md) · [系统架构](harn-architecture.md) · [协议与 Schema 基线](harn-protocol-and-schema.md) · [工程规范](../../AGENTS.md)

---

## 1. 目标、范围与第一性原则

### 1.1 产品闭环
用户只需对当前主线程的任意 Agent 下达自然语言指令（例如 *“实现这个功能，并派 Codex 和 Qwen 帮我分别审查，有问题再让原 Codex 复审”*），Harn 自动完成：
1. **异步并行派发**：主 Agent 一次性派发 1 到 N 个异构 Worker，立即拿到回执并结束当前回合，不阻塞、不超时；
2. **多轮同线程追问 / 复审**：主 Agent 后续可按 `worker_thread_id` 向同一个 Worker 继续发新指令，复用原线程上下文、Provider 会话与工作区；
3. **自动聚合唤醒与可控介入**：每个 Worker 完成即更新卡片；整批终态后自动合并唤醒父线程一次；用户也可随时切入任意 Worker 围观流式轨迹、批准/拒绝权限、手动提前 `Wake now` 或回合间 `Stop all`；
4. **Slice 2 扩展隔离开发**：支持 `workspace_mode = "new_child"` 为并行改代码任务自动创建独立 Git worktree（同批锁定同一父 `HEAD` OID），交卷附带变更文件统计，保留分支供人工 Diff 审阅与合并。

### 1.2 五条刚性设计原则
1. **Worker 是一等公民 `Thread`，不是平行体系**：直接复用 Harn 的 `threads`、规范 `events` 流、`WorkRail`、Diff、审批、取消与跨重启续聊，用显式 `kind` 与 `dispatch_depth` 表达身份与层级，不再用可空 `parent_thread_id` 猜测来源。
2. **同构树模型 + MVP 硬锁深度 1**：表结构与调度状态机按任意深度树同构设计，MVP 用常量 `const MAX_DISPATCH_DEPTH: u8 = 1` 硬锁 1 层派发；未来放开深度 ≥ 2 无需重构数据库与状态机。
3. **升级现有原语，不打补丁**：以预发布破兼容优势，直接用 `TurnInput` 枚举与唯一调度仲裁器 `schedule_next_turn_locked` 替代现有 `runtime/turn.rs` 与 `runtime/turn/{launch,stream}.rs` 中硬编码的 `UserMessage` / `Ready` / 队列续跑分支。
4. **全面复用 `main` 现有基础设施**：子线程与子工作区同步复用 `catalog.snapshot` / `catalog.changed` 与 `lock_catalog_mutation()`；目标发现复用 `HealthProbeCache`；连接鉴权复用并发 `rpc.rs` 的 `ConnectionPhase`；前端状态并入 `catalogReducer.ts`。
5. **权限诚实分档，不做虚假“跨厂商强只读”承诺**：[Spike 4](../spikes/spike4-worker-dispatch.md) 证实各家 ACP 权限语义天生不齐（`cursor-agent` `plan`/`ask` 在 ACP 下不拦截 `Shell`）。Harn 放弃不可兑现的跨厂商只读门禁，改为 **Best-effort 安全默认模式 + 诚实保护标签 + 两条硬底线（深度上限 & 父 Agent 物理无法代批子线程）**；需要硬隔离时直接走 Slice 2 `new_child` worktree。

---

## 2. 数据模型（直接合入 `0001_init.sql`）

遵循 pre-release 不保留历史增量迁移策略，直接更新 [0001_init.sql](../../crates/harn-store/migrations/0001_init.sql)：

### 2.1 现有表增量列
```sql
-- provider_instances 新增：是否允许作为被派发 Worker（默认开启，可在设置页按实例关闭）
allow_as_worker  INTEGER NOT NULL DEFAULT 1 CHECK (allow_as_worker IN (0, 1))

-- threads 新增：显式角色、派发深度与自动唤醒挂起标志
kind             TEXT    NOT NULL DEFAULT 'user' CHECK (kind IN ('user', 'worker'))
dispatch_depth   INTEGER NOT NULL DEFAULT 0      CHECK (dispatch_depth >= 0)
hold_auto_wake   INTEGER NOT NULL DEFAULT 0      CHECK (hold_auto_wake IN (0, 1))
```
- 人类新建线程及 Tab Hand Off 线程：`kind = 'user'`、`dispatch_depth = 0`（即使 Hand Off 设有 `parent_thread_id`）。
- 派发出的 Worker 线程：`kind = 'worker'`、`dispatch_depth = parent.dispatch_depth + 1`、`parent_thread_id = parent.id`。即使父线程被删除触发 `ON DELETE SET NULL`，`kind = 'worker'` 与 `dispatch_depth` 仍保持真实，不会被误判为根线程。

### 2.2 新增两张持久化表
```sql
-- 一次 worker_dispatch 调用形成的固定批次（1 batch = 1 join）
CREATE TABLE IF NOT EXISTS worker_batches (
    id                TEXT PRIMARY KEY,
    parent_thread_id  TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    source_turn_id    TEXT NOT NULL,
    request_key       TEXT NOT NULL,     -- 作用域 (parent_thread_id, source_turn_id) 幂等键
    request_hash      TEXT NOT NULL,     -- 规范化参数摘要，用于同 key 参数冲突拒绝
    created_at_ms     INTEGER NOT NULL,
    UNIQUE (parent_thread_id, source_turn_id, request_key)
) STRICT;

-- 批次内的单个子任务执行记录
CREATE TABLE IF NOT EXISTS worker_runs (
    id                    TEXT PRIMARY KEY,
    batch_id              TEXT NOT NULL REFERENCES worker_batches(id) ON DELETE CASCADE,
    ordinal               INTEGER NOT NULL CHECK (ordinal >= 0),
    parent_thread_id      TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    worker_thread_id      TEXT REFERENCES threads(id) ON DELETE SET NULL,
    provider_instance_id  TEXT NOT NULL REFERENCES provider_instances(id) ON DELETE RESTRICT,
    workspace_mode        TEXT NOT NULL CHECK (workspace_mode IN ('inherit', 'new_child')),
    base_oid              TEXT,          -- Slice 2 new_child 锁定的父 HEAD OID
    brief                 TEXT NOT NULL,
    state                 TEXT NOT NULL CHECK (state IN ('running', 'completed', 'failed', 'cancelled')),
    result_text           TEXT,          -- 终态截断结果文本；未终态或无输出为 NULL
    outcome_json          TEXT,          -- 结构化附加结果：usage、changed_files、empty_after_denial、error_code
    delivered_to_turn_id  TEXT,          -- NULL 表示尚未被父线程消费；消费时与父回合启动同事务原子写入
    created_at_ms         INTEGER NOT NULL,
    settled_at_ms         INTEGER,
    UNIQUE (batch_id, ordinal)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_worker_batches_parent ON worker_batches(parent_thread_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_worker_runs_parent    ON worker_runs(parent_thread_id, state, delivered_to_turn_id);
CREATE INDEX IF NOT EXISTS idx_worker_runs_batch     ON worker_runs(batch_id, ordinal);
-- 同一子 Worker 线程同时最多只有 1 个 running run，从数据库约束杜绝并发追问踩踏
CREATE UNIQUE INDEX IF NOT EXISTS idx_worker_runs_active_child
    ON worker_runs(worker_thread_id)
    WHERE state = 'running' AND worker_thread_id IS NOT NULL;
```

### 2.3 纯查询推导规则（零内存影子状态）
- **未投递终态结果**：`state IN ('completed', 'failed', 'cancelled') AND delivered_to_turn_id IS NULL`。
- **可自动唤醒的 Batch**：该 `batch_id` 内不存在 `state = 'running'` 的行，且至少存在 1 条未投递终态结果。
- **手动部分唤醒（`worker.wake_now`）**：仅原子 claim 当前已终态且 `delivered_to_turn_id IS NULL` 的子集，仍在 `running` 的兄弟 run 保持原属 batch，后续全部终态后再自然唤醒一次。
- **单事务落库**：`worker_dispatch` 在拉起任何子 Provider 之前，必须在同一事务内创建 `worker_batches` + 全部 `worker_runs` + 新建的 child `threads`，防止快失败/重启导致 batch 成员缺失。

---

## 3. 协议、桥接与连接鉴权

### 3.1 `harn-protocol` 增量契约
所有新增类型通过 `HARN_UPDATE_TS=1 cargo test -p harn-protocol` 同步生成 [protocol.ts](../../apps/web/src/generated/protocol.ts)：

1. **枚举与既有 DTO 扩展**
   - `ThreadKind`: `User | Worker`（`#[non_exhaustive]`），`Thread` 新增 `kind: ThreadKind`、`dispatch_depth: u8`、`hold_auto_wake: bool`。
   - `ProviderInstance` 新增 `allow_as_worker: bool`。
   - `EventKind` 与强类型 `EventPayload` 新增 4 个规范事件变体（不再用伪造 `UserMessage`）：
     - `WorkerDispatched`（父线程发起 turn）：记录 `batch_id`、`runs[]`（含 `run_id`、`worker_thread_id`、`workspace_id`、`provider_instance_id`、`brief_preview`、`workspace_mode`）
     - `WorkerCompleted`（父线程事件流）：单个子 run 进入终态时追加，携带 `batch_id`、`run_id`、`worker_thread_id`、`workspace_id`、`state`、`empty_after_denial`、`result_preview`
     - `WorkerBrief`（子线程回合起点）：记录 `batch_id`、`run_id`、`parent_thread_id`、`brief`、`paths`、`readonly_hint`
     - `WorkerWake`（父线程唤醒回合起点）：记录被消费的 `runs[]` 摘要列表（`batch_id`、`run_id`、`worker_thread_id`、`state`、`summary`）
2. **复用并扩展 `CatalogChangedNotification` 与投影推送**
   - 新增 `CatalogChangedNotification::ProviderWorkerAccessUpdated { instance_id, allow_as_worker, updated_at_ms }`（效仿 `ProviderSystemPromptUpdated`，避免覆盖实时 `quota_snapshot`）。
   - 子线程与子工作区创建**直接复用**现有 `CatalogChangedNotification::ThreadUpserted` 与 `WorkspaceUpserted`（在 `lock_catalog_mutation()` 下提交并广播）。
   - 新增 1 个与 `thread.queue_changed` 同构的投影通知 **`NOTIF_WORKER_BATCH_CHANGED`**（`worker.batch_changed`），载荷 `{ parent_thread_id, workspace_id, batch: WorkerBatchSummary }`；纳入 `snapshot_projections_at_boundary`（在 `catalog.snapshot` 之后随初始订阅/lag 恢复下发）。
3. **新增 RPC 方法**
   - `provider.set_worker_access`: 切换单个 `provider_instance_id` 的 `allow_as_worker`。
   - `worker.list_targets` / `worker.dispatch` / `worker.status` / `worker.cancel`: 同时供 MCP 桥接与 Slice 2 `harn worker` CLI 调用。
   - `worker.wake_now`: 供 Web UI / CLI 手动以当前已终态结果唤醒父线程。
   - `worker.stop_all`: 供 Web UI / CLI 在父线程回合中或回合间停止整组活跃 Worker。

### 3.2 `rpc.rs` / `rpc/dispatch.rs` 并发安全的 `ConnectionPhase::WorkerBridge`
`rpc.rs` 已升级为每连接 `JoinSet<RpcResponse>` 并发派发（基线 `0a435bc`），帧路由已拆至 `rpc/dispatch.rs`（`d0bed2d`），连接级鉴权仍必须位于连接循环状态而非子 task 内：

```rust
enum ConnectionPhase {
    AwaitingHello,
    Ready { client_kind: ClientKind },
    WorkerBridge {
        parent_thread_id: ThreadId,
        session_generation: u64,
    },
}
```
- **一次性 Bootstrap 兑换（[Spike 4 §3.1](../spikes/spike4-worker-dispatch.md#31-spike-1--codex-01773-config-flags-token-hygiene--serverdiscover) 实测验证）**：
  - `harnd` 仅在为 `thread.dispatch_depth < MAX_DISPATCH_DEPTH` 的会话拉起/恢复 Provider 进程时，于内存生成高熵随机 `bootstrap_token`，登记 `bootstrap_tokens: Mutex<HashMap<String, BridgeBinding { parent_thread_id, session_generation }>>`。
  - 桥接进程 `harnd mcp-worker-bridge --socket <path>` 在首轮 prompt 前连接 `harnd.sock`，发送 `system.hello { client_kind: ClientKind::WorkerBridge, bootstrap_token }`；`harnd` 在连接循环内原子 `remove(token)` 并校验 `session_generation` 仍为该线程当前活跃代次，成功即切入 `ConnectionPhase::WorkerBridge`。
  - **两重安全收益**：① 即使 Codex 默认 `shell_environment_policy` 将环境变量泄露给 shell 命令，token 在首轮 prompt 前就已作废；② 处于 `ConnectionPhase::WorkerBridge` 的连接**在 RPC 路由器层静态限定仅能调用 `worker.list_targets` / `worker.dispatch` / `worker.status` / `worker.cancel`**，物理阻断其调用 `thread.resolve_approval`（杜绝自批）或其他管理接口。
  - 当父线程会话关闭或替换（`session_generation` 递增）时，旧 `WorkerBridge` 连接后续请求校验代次失败即拒绝。

### 3.3 `harnd mcp-worker-bridge` 与 4 工具契约
- **注入方式（零磁盘配置污染）**：通过 `std::env::current_exe()` 获取绝对路径（兼容未来 SSH 远端无 `harn` CLI 环境），仅在活跃根会话注入，绝不注入探测会话和 `dispatch_depth >= MAX_DISPATCH_DEPTH` 的会话：
  - **Codex**：`-c 'mcp_servers.harn_workers={command="<exe>", args=["mcp-worker-bridge", "--socket", "<sock>"], env_vars=["HARN_WORKER_BOOTSTRAP"], required=true, startup_readiness="connection"}'` + 子进程专属 `.env("HARN_WORKER_BOOTSTRAP", token)`（`argv` 与 `stderr` 零明文，且不修改用户 `shell_environment_policy`）。
  - **ACP**：`acp::McpServer::Stdio` + `EnvVariable("HARN_WORKER_BOOTSTRAP", token)`。
- **协议细节**：对 `initialize` 前的探测请求（如 Codex `0.177.3` 与 Agy `1.5.30` 首发的 `server/discover`）干净返回 JSON-RPC `-32601 Method not found`。

| MCP 工具 | MCP Annotations | 参数与行为契约 |
| :--- | :--- | :--- |
| `worker_list_targets` | `readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false` | 参数 `{}`。查 `allow_as_worker = 1` 实例，直接走 `HealthProbeCache(CachedOrProbe)` + `Quotas::availability()` 返回：`provider_instance_id`、`label`、`driver_kind`、`protection_note`、可用 `models`/`efforts`、实时配额状态。 |
| `worker_dispatch` | `readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false` *(实测 Codex `ask`/`auto` 下 0 弹窗)* | 参数 `{ tasks: [...], idempotency_key? }`。每个 task 必含 `brief` 且 XOR(`provider_instance_id`, `worker_thread_id`)；新建可指定 `model`、`effort`、`paths[]`（Slice 2 增加 `workspace_mode: "inherit" \| "new_child"` 默认 `"inherit"`、`base_policy: "require_clean" \| "committed_only"` 默认 `"require_clean"`）。单事务落库并校验（拒绝未知实例、禁用实例、非己方/busy/重复 `worker_thread_id`）后**立即返回** `{ batch_id, runs: [{ run_id, worker_thread_id, status: "running" }] }`。幂等键优先级：`idempotency_key` → `_meta.callId`（Codex 自带）→ 桥接单次调用 UUID。 |
| `worker_status` | `readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false` | 参数 `{ batch_id? }`。只读查询当前父线程的活跃/近期 batch、各 run 状态、是否处于 `NeedsDecision` 及截断结果，**不消费唤醒**。 |
| `worker_cancel` | `readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false` | 参数 `{ run_id }`。精确取消单个 `run_id`（防止旧取消误杀同线程后续复审）；对已终态 run 幂等返回当前终态。 |

---

## 4. 运行时核心引擎重构

### 4.1 强类型 `TurnInput` 替代硬编码 `UserMessage`
`DaemonRuntime::claim_thread_for_launch_locked`（位于 [runtime/turn/launch.rs](../../crates/harn-daemon/src/runtime/turn/launch.rs#L231)）改为接收 `TurnInput`（并携带可选 `ThreadQueue` 与需原子标记消费的 `Vec<WorkerRunId>`）：

```rust
pub(crate) enum TurnInput {
    /// 人工直接发送或从 thread_queues 弹出的消息；若父线程处于 Idle 且有未投递的
    /// 已终态 Worker 结果，则一并作为结构化上下文注入本次 prompt 并原子标记已消费。
    User {
        message: QueuedMessage,
        attached_worker_runs: Vec<WorkerRunDigest>,
    },
    /// 派发给 Worker 子线程的任务简报（写入 EventKind::WorkerBrief）。
    WorkerBrief {
        batch_id: WorkerBatchId,
        run_id: WorkerRunId,
        parent_thread_id: ThreadId,
        brief: String,
        paths: Vec<String>,
        readonly_hint: bool,
    },
    /// 一批或多批已就绪 Worker 结果汇总唤醒父线程（写入 EventKind::WorkerWake）。
    WorkerWake {
        runs: Vec<WorkerRunDigest>,
    },
}
```
- `WorkerBrief` 构造发给 Provider 的实际 prompt 时，包含结构化任务头、聚焦路径列表与（`inherit` 模式下）简短只读约束；时间线仅展示简洁 `WorkerBrief` 事件，不伪造用户气泡。
- `WorkerWake` 在同一存储事务内完成：① 父线程状态跃迁 `Idle/Ready -> Running { turn_id }`；② 写入 `EventKind::WorkerWake`；③ 将本次携带的全部 `run_id` 更新 `delivered_to_turn_id = turn_id`。确保崩溃恢复不会丢失或重复投递已消费结果。

### 4.2 唯一调度仲裁器 `schedule_next_turn_locked(thread_id)`
取代分散在 `runtime/turn/stream.rs`、`runtime/turn/launch.rs` 与 `runtime/queue.rs` 的多处续跑逻辑（队列 `Resume` 与 `worker.wake_now` 也统一走此路径）：

**调用时机（仅 3 处）**：
1. 线程正常到达 `TurnCompleted`；
2. 任意子 run 落入终态（完成/失败/取消/被删）——**先释放 `lock_thread(child)`，再获取 `lock_thread(parent)`**；
3. 用户点击队列 `Resume` 或手动 `worker.wake_now`。

**锁顺序铁律（结构上杜绝死锁）**：
- 任意代码路径**永不同时持有两把 `lock_thread`**；
- **绝不在持有 `lock_catalog_mutation()` 时获取 `lock_thread()`**（`workspace.rs` 等目录删除路径必须先处理线程/run，再获取 `lock_catalog_mutation()` 提交删除并广播）。

**仲裁优先级（确定性规则）**：
1. 若线程状态不在 `{Idle, Ready}`，或 `thread.hold_auto_wake == true`（除非本次是显式 `wake_now` / 人工发送清除挂起），直接返回 `None`；
2. 查询该线程所有**可自动唤醒的 batch**（或 `wake_now` 指定的已终态子集）：若非空，将所有就绪且 `delivered_to_turn_id IS NULL` 的 run 合并为 **1 次 `TurnInput::WorkerWake`** 并 claim；
3. 否则，若该线程当前**不存在任何 `state = 'running'` 的子 run**，且 `thread_queue` 未暂停且非空：弹出队首 claim **`TurnInput::User`**（保证人类 `Queue next` 自然排在所有等待中的 Worker 与父线程汇总之后）；
4. 否则返回 `None`。

### 4.3 同构 `TurnCompleted` 终态规则（保持 5 态 `ThreadStatus` 不变）
在 [runtime/turn.rs](../../crates/harn-daemon/src/runtime/turn.rs#L158-L226) 的 `commit_terminal_locked`（`TurnEnd::Completed`）及 [runtime/turn/stream.rs](../../crates/harn-daemon/src/runtime/turn/stream.rs#L94-L99) 的 `TurnStep::CompletedCommitted` 续跑路径中按统一规则判定目标状态与交卷时机（继续遵守 `3df95ae` 确立的 commit-first 原子落盘不变量）：
1. 检查当前线程是否有**未完结的子 run**（`running` 或已就绪未投递）：
   - **有** → 本线程转入 **`ThreadStatus::Idle`**（不发假 `Ready` 通知，UI 派生显示 `Waiting for workers (m/n)`）；若本线程自身也是某个上级 `worker_run` 的执行者，**暂不向上级交卷**（为未来深度 ≥ 2 保持完全同构！）。
   - **无** →
     - 若本次回合是由 `TurnInput::WorkerBrief` 驱动的：转入 **`ThreadStatus::Idle`**（不触发未读完成提醒），提交该 `worker_run` 终态，释放 `lock_thread(child)` 后再锁父线程追加 `EventKind::WorkerCompleted`、广播 `worker.batch_changed` 并调用 `schedule_next_turn_locked(parent)`；
     - 否则（人工直接发起的根线程或人工直接对子线程追问的回合）：转入 **`ThreadStatus::Ready`**。
2. 历史队列副作用已于 `R2`（`94ed6c5`）收口为显式 `QueueMutation::{Unchanged, Replace, Pause}`，仅在显式取消（`TurnCancelled`）、错误（`TurnFailed`）或重启中断时暂停 `thread_queue`，正常 `Running -> Idle` 保持队列不变。

### 4.4 拒审空输出、取消、删除与重启恢复
- **拒审空输出识别（[Spike 4 §3.4](../spikes/spike4-worker-dispatch.md#34-spike-4--write-protection-reality-check)）**：在 [thread_runtime.rs](../../crates/harn-daemon/src/runtime/thread_runtime.rs) 的 `ActiveTurnState` 记录 `denied_tool_count: u32`。若 `WorkerBrief` 回合正常结束但 `final_text` 为空且 `denied_tool_count > 0`（如 `agy` 拒审后 0 字结束），在 `outcome_json` 写入 `empty_after_denial: true`，并在 `WorkerWake` 摘要中显式告知父线程 *“Worker ended without output after a tool permission was denied”*，绝不误报为评审通过。
- **回合间 `worker.stop_all`**：在 `lock_thread(parent)` 下置 `hold_auto_wake = 1`（先立围栏阻止新唤醒），取消父线程活跃回合（若有），收集其全部 `running` 子 run 后释放父锁，逐个取消对应子线程（含阻塞在 `NeedsDecision` 的回合），并将子 run 落为 `cancelled`。下次用户主动发消息或点 `Wake now` 时自动清除 `hold_auto_wake`。
- **删除工作区/线程清理（对齐 [workspace.rs](../../crates/harn-daemon/src/workspace.rs#L695-L721) 与 [`teardown_workspaces`](../../crates/harn-daemon/src/workspace.rs#L748-L769)）**：在 `teardown_sessions_for_threads(&thread_ids)` 之后、`lock_catalog_mutation()` 之前执行 Worker 清理：
  - 若被删线程包含活跃子 Worker：先将其 `running` run 置为 `cancelled (worker_removed)`，释放后唤醒父线程 join，避免父 batch 永久挂死；
  - 若被删线程包含父线程（含 `KeepChildren` 场景）：先置 `hold_auto_wake = 1` 并取消其活跃子 run，再由 SQLite 删除与 `ON DELETE SET NULL` 解除关联。
- **Daemon 重启恢复**：启动恢复阶段扫描 `worker_runs WHERE state = 'running'`，统一标记为 `failed (daemon_restarted)`；对所有存在未投递结果或中断 run 的父线程置 `hold_auto_wake = 1`，保留全部已完成的结果在数据库与 UI 卡片中，由用户决定是否点 `Wake now` 继续汇总，绝不静默重跑带副作用的操作。

---

## 5. 驱动升级与默认权限策略

### 5.1 评审默认模式与诚实标签（4 家开箱可用）
Slice 1 `workspace_mode = "inherit"` 自动按目标实例探测到的可用模式选择最克制默认值，并在 `worker_list_targets` 与设置页展示诚实说明：

| `DriverKind` | `inherit` 默认模式 | `protection_note` 诚实标签 |
| :--- | :--- | :--- |
| `codex` | `ask`（`on-request` × `read-only` × `user`） | `Sandboxed read-only (prompts on escalation)` |
| `qwen` | `dontAsk`（未声明则退回 `default`） | `Blocks writes & shell (subject to saved Qwen rules)` |
| `agy` | `default` | `Prompts before edits & commands` |
| `cursor`（`cursor-agent`） | `plan` | `Advisory read-only (no runtime shell block)` |
| 未来新增 ACP 驱动 | 若声明 `"default"` 则用之，否则沿用安全默认 | `Provider-managed permissions` |

Slice 2 `workspace_mode = "new_child"` 沿用该实例默认工作模式，绝不静默提升至 `full-access` / `yolo`。

### 5.2 两项驱动小升级（基于 Spike 4 实测）
1. **Codex（[crates/harn-agent/src/codex/](../../crates/harn-agent/src/codex/)）**：**待 Slice 1 落地**
   - 在 `SessionStartSpec` 增加内部专属字段（如 `worker_bridge: Option<WorkerBridgeSpec>`），由 Codex 启动器编码为 `-c mcp_servers.harn_workers={..., env_vars=[...], required=true, startup_readiness="connection"}` 并仅向子进程注入 env（避免破坏公共 `McpServerSpec` 语义）。
   - 在 [translator/approvals.rs](../../crates/harn-agent/src/codex/translator/approvals.rs#L134-L167) 识别 `mcpServer/elicitation/request`：当 `mode == "form"` 且 `_meta.codex_approval_kind == "mcp_tool_call"` 时，映射为现有 `ApprovalAction::ToolCall` + `ApprovalRequested`（提取 `serverName`、`_meta.tool_name`、`_meta.tool_params`、`message`，按 `_meta.persist` 暴露 `AllowOnce` / `AllowForSession` / `Decline`）；回复 `{"action": "accept", "content": {}, ...}` 或 `{"action": "decline", "content": null}`；其他非 `mcp_tool_call` 表单/URL elicitation 暂保持 `-32601`。
2. **ACP（[crates/harn-agent/src/acp/driver.rs](../../crates/harn-agent/src/acp/driver.rs#L346-L428)）**：**✅ 已在 Batch R3（`9bf70d0`）落地**
   - `configure_session` 切换权限模式时，已优先调用 ACP v1 标准的 `session/set_config_option(category=Mode)`（响应缺失 `configOptions` 时 fail-closed），仅当驱动未声明 `Mode` config option 时回退 `session/set_mode`；
   - 无论新建还是 `session/resume` / `session/load`，均统一重新执行并校验目标模式（修复 `qwen` 续聊后静默回退 `"auto"`）。

---

## 6. Web 前端状态与交互（对齐 `1e641a9` 纯 TS 外部 Store）

1. **状态与同步（[catalogReducer.ts](../../apps/web/src/state/catalogReducer.ts) & [workbenchController.ts](../../apps/web/src/state/workbenchController.ts)）**
   - `CatalogState` 新增 `workerBatches: Record<ThreadId, WorkerBatchSummary[]>`（与 `queues` 同构）：
     - `applyCatalogSnapshot` 重置为 `{}`，由紧随其后（且在 `subscribe_events` `RpcResponse` 之前送达）的 `worker.batch_changed` 批量水合；
     - `project_removed` 与 `workspaces_removed` 同步执行 `omitKeys(state.workerBatches, removedThreadIds)`；
     - 收到 `CatalogChangedNotification::ThreadUpserted` 插入新子线程时，不抢占当前 `activeThreadByWs` 焦点。
   - **Diff 刷新修正**：在 `workbenchController.ts` 的 `NOTIF_EVENT_APPENDED` 分支中，当 `kind === "turn_completed"` 且 `workspace_id === this.activeWorkspaceId` 时即触发静默 Diff 刷新（不再只依赖 `ThreadStatus::Ready`）。
2. **对话舞台与导航体验**
   - **父线程 `WorkRail`**：`WorkerDispatched` / `WorkerCompleted`（与活跃 `workerBatches` 实时合并）渲染紧凑的 **Worker Batch 卡片**，逐行显示目标实例、brief 摘要、实时状态（运行中 / 待审批 / 完成 / 失败 / 拒审空输出），点击直达对应子线程（Slice 2 支持跨工作区跳转）。
   - **时间线事件样式**：`WorkerBrief` 渲染为子线程顶部的简洁任务标头（附可点击返回父线程链接）；`WorkerWake` 渲染为父线程内的可折叠分隔条（如 `2 workers finished · View summaries`），不占人工对话气泡视觉权重。
   - **单槽 Live Status 条**：父线程在 `Idle` 且存在活跃子 run（或 `hold_auto_wake` 且有未消费结果）时显示 `Waiting for workers (1/2)`，附 **`Wake now (1 ready)`** 与 **`Stop all`** 操作；人类 `Queue next` 列表展示 `After workers` 标签。
   - **线程栏 1 层分组**：`kind === "worker"` 线程按 `parent_thread_id` 紧贴父线程下方缩进展示（带紧凑状态点）；用户切入后可正常审批、查看轨迹或直接人工追问。
   - **注意力计数与跳转（`FocusCounts` / `Mod+J` / `Mod+K`）**：子线程 `NeedsDecision` 仅由子线程计入 `FocusCounts` 并冒泡至 `Mod+J` 轮询与 `Mod+K`（Search & Jump）置顶列表，父线程卡片镜像显示 `Needs approval → Open worker` 深链；子线程交卷落 `Idle`，仅父线程最终交付亮 `Ready`。
   - **设置页**：每个 Provider 实例展示 `Allow as worker` 开关与一行诚实的 `protection_note`。

---

## 7. 垂直切片拆解与验收

> **前置基础**：[全产品领域重构计划](harn-domain-refactor-plan.md) 的 Tier 1（`R1`–`R4`）与 Tier 2（`T2.1`–`T2.4`）以及后续模块拆分、流式解耦与 commit-first 收敛已全部完成（基线 `add78d6`，`runtime.rs` 已拆出 `runtime/turn/{launch,decisions,stream}.rs` 与 `runtime/stream_hub.rs`），可直接进入 Slice 1。Worker 自身的新增代码按自包含模块落地：`runtime/worker_auth.rs`（`WorkerBridgeAuth`）、`runtime/worker_policy.rs`、`runtime/turn_scheduler.rs`（`TurnInput` + 唯一仲裁器，对接 `runtime/turn/` 与 `TurnStep`）、`runtime/workers.rs`，不向 `runtime.rs` 继续裸塞状态。

### Slice 1：同工作区并行评审 & 多轮同线程 Re-review（MVP 核心闭环）
1. **Store & Protocol**：更新 `0001_init.sql`、`harn-store` 事务 CRUD（含 `claim_worker_wake` 与启动恢复）、`harn-protocol` DTO/通知并执行 `HARN_UPDATE_TS=1 cargo test -p harn-protocol`。
2. **Agent 驱动**：落地 Codex 私有 bridge overlay + `mcp_tool_call` elicitation（ACP `set_config_option(Mode)` 优先 + resume 模式重设已在 `R3` 完成）。
3. **Daemon 运行时与桥接**：落地 `TurnInput`、`schedule_next_turn_locked`、`denied_tool_count`、`ConnectionPhase::WorkerBridge`、`harnd mcp-worker-bridge`、`worker.*` RPC、`worker.batch_changed` 投影、删除与重启恢复。
4. **Web UI**：落地 `catalogReducer` + `workbenchController` Diff 刷新修正 + `WorkRail` Worker 卡片 + 线程栏分组 + `Waiting` 控制条 + 设置页开关。
5. **验收标准**：
   - 确定性集成测试：并行 2 Worker 一快一慢 + 1 阻塞审批 + 手动 `Wake now` + 延迟 sibling 再次唤醒 + 同线程 Re-review + `Stop all` + `Queue next` 顺序 + 删子线程解除阻塞 + Turso 重启恢复（`hold_auto_wake` 不重跑）；
   - 真机端到端验证：主线程（Codex / Agy）并行派发 Codex + Qwen/Agy 评审，验证无多余弹窗、审批冒泡、自动汇总与二轮同线程复审。

### Slice 2：隔离并行开发（`new_child` Worktree）与 `harn worker` CLI
1. **`workspace_mode = "new_child"`**：
   - 单次 `worker_dispatch` 对整个 batch 捕获同一父 `HEAD` OID（拒绝 unborn HEAD），传 `base_ref_override` 创建子 worktree；
   - 支持 `base_policy: require_clean | committed_only`（默认 `require_clean`，脏工作区返回有界脏文件列表样本与总数）；
   - 同 `worker_thread_id` follow-up 复用原 worktree；交卷后保留分支与工作区供人工 Diff/合并，不自动 merge/删除。
2. **变更统计**：Worker 终态时复用 `harn-vcs` 轻量 summary diff 路径计算相对锁定 `base_oid` 的 `changed_files` 写入 `outcome_json`。
3. **CLI**：在 `harn-cli` 新增 `harn worker list | dispatch | status | cancel`，直连 `harnd` 同一套 `worker.*` RPC。

---

## 8. 未来扩展深度 ≥ 2 预留清单（明确不在 MVP 内）

由于 `threads.dispatch_depth` 与“无未完结子 run 才向上交卷”的同构规则已在 MVP 落地，未来放开 `MAX_DISPATCH_DEPTH > 1` 时仅需增量补齐以下 3 项治理能力：
1. **整树预算护栏**：增加 `root_thread_id` 与整棵树的最大总 run 数 / 总并发上限，防止多层扇出指数消耗配额；
2. **递归级联取消**：`worker.stop_all` 沿 `parent_thread_id` 递归取消整棵子树；
3. **多层树 UI 与审批面包屑**：将标签栏 1 层缩进升级为可折叠树或独立编排面板，注意力跳转（`Mod+K` / 审批项）展示完整祖先路径（如 `Root → Impl → Reviewer`）。
