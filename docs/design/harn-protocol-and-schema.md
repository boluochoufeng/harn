# Harn 接口契约、数据库 Schema 与状态机详设（Protocol & Schema Spec）

> **关联文档**：[harn-architecture.md](harn-architecture.md) · [harn-mvp-spec.md](harn-mvp-spec.md) · [harn-roadmap-and-agents-guide.md](harn-roadmap-and-agents-guide.md)
> **版本与定位**：v1.1（**开局参考草图 / Starting Baseline** · 2026-12-03；经 [Spike 1](../spikes/spike1-codex-app-server.md)、[Spike 2](../spikes/spike2-acp-agents.md)、[Spike 3](../spikes/spike3-turso-storage.md) 实测校准）
> **真相源边界（2026-12-20 校准）**：本文档为开局参考草图，**仅保留高稳定性架构不变量**，不再手工同步全文字段表与 DDL。现行唯一真相源（SSOT）为：[0001_init.sql](../../crates/harn-store/migrations/0001_init.sql)（已演进至 14 张 `STRICT` 表 + 15 条索引）、[crates/harn-protocol/src/](../../crates/harn-protocol/src/)（`ts-rs` 导出 [protocol.ts](../../apps/web/src/generated/protocol.ts)，已增可选回环 WS、13 个 RPC、8 个通知、`-32012`/`-32013` 错误码）与 [store.rs](../../crates/harn-store/src/store.rs)（`delete_thread` 已直接替换为 `delete_idle_thread`）。驱动模型已收敛为一等 `DriverKind::{Codex, Agy, Qwen, Cursor}`。

---

## 1. 设计约束与工程不变量

### 1.1 嵌入式 Turso（`turso` `0.8.4`）存储约束
依据 `tursodatabase/turso` `COMPAT.md` 与 [Spike 3](../spikes/spike3-turso-storage.md) 实测结果，本 Schema 严格遵守以下 5 条底线：
0. **禁用默认 `fts` 特性**：在 `Cargo.toml` 中必须使用 `turso = { version = "0.8.4", default-features = false, features = ["pure-rust-crypto"] }`（默认 `fts` 在 `rustc 1.100.0` 下触发上游编译错误）。
1. **单进程独占**：仅由当前主机的唯一 `harnd` 进程打开 `~/.harn/state.db`（禁止外部进程混用原生 `sqlite3` 并发写入）。
2. **禁止同一连接上重叠写语句**：Turso 在异步 I/O 挂起期间不支持单连接并发写（第二条写会返回 `SQLITE_BUSY`），`harn-store` 通过**独立串行写通道（Single Writer Actor）+ 只读连接池**隔离读写。
3. **禁止 `WITHOUT ROWID`**：Turso 当前对 `WITHOUT ROWID` 仅为实验性只写插入，所有表均使用标准带 `ROWID` 的 `STRICT` 表（`CREATE TABLE ... STRICT` 已完整支持）。
4. **严格 UTF-8**：所有 `TEXT` 列在写入前确保合法 UTF-8；可能含原始非 UTF-8 字节的命令输出在入库前做 `String::from_utf8_lossy` 清洗，原始二进制一律存 `BLOB` 或独立文件。

### 1.2 Rust 2024 接口约定
- **语义 Newtype ID**：所有实体主键使用独立 Newtype（如 `WorkspaceId`、`ThreadId`），杜绝跨实体传错字符串。
- **公共签名零 `bool` 参数**：用语义枚举（如 `RemoveMode::Safe | RemoveMode::Force`、`ApprovalDecision`）替代布尔开关。
- **非法状态不可表示**：用带数据的枚举替代“当 A 为 true 时 B 才有效”的隐式注释约束。
- **可对象安全（Object-Safe）**：`AgentDriver`、`WorkspaceVcs`、`Store` 需支持 `Arc<dyn Trait>` 异构分发，异步方法统一返回 `BoxFuture<'_, Result<T, E>>`。

---

## 2. Turso 数据库 DDL 与索引设计

### 2.1 连接初始化 PRAGMA
每次 `harnd` 打开 `~/.harn/state.db`（文件权限 `0600`）时执行（均已核验 Turso `0.8.4` 支持）：

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
```

### 2.2 完整建表 DDL（Migration `0001_init.sql`）

```sql
-- 迁移版本记录
CREATE TABLE IF NOT EXISTS schema_migrations (
    version         INTEGER PRIMARY KEY,
    name            TEXT NOT NULL,
    applied_at_ms   INTEGER NOT NULL
) STRICT;

-- 1. 运行环境（本机记录恒有一条 id='local'；SSH 记录保存在桌面端本地库用于管理隧道）
CREATE TABLE IF NOT EXISTS environments (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('local', 'ssh')),
    label           TEXT NOT NULL,
    ssh_alias       TEXT,                    -- kind='ssh' 时对应 ~/.ssh/config Host
    ssh_target      TEXT,                    -- 可选 user@host:port
    remote_arch     TEXT,                    -- x86_64 | aarch64
    harnd_version   TEXT,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL
) STRICT;

-- 2. Git 仓库项目
CREATE TABLE IF NOT EXISTS projects (
    id                  TEXT PRIMARY KEY,
    environment_id      TEXT NOT NULL REFERENCES environments(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    root_path           TEXT NOT NULL,
    default_base_ref    TEXT NOT NULL,
    shared_config_json  TEXT NOT NULL DEFAULT '{}', -- 共享 MCP、项目级补充指令
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL,
    UNIQUE (environment_id, root_path)
) STRICT;

-- 3. 空间工作区（支持父子 Worktree 树形谱系）
CREATE TABLE IF NOT EXISTS workspaces (
    id                  TEXT PRIMARY KEY,
    project_id          TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    parent_workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    name                TEXT NOT NULL,
    vcs_kind            TEXT NOT NULL CHECK (vcs_kind IN ('project_folder', 'git_worktree', 'jj_workspace')), -- 原 git_branch 已替换为 project_folder；完整约束与 idx_workspaces_project_root 见 0001_init.sql
    path                TEXT NOT NULL,
    branch_or_change    TEXT NOT NULL,
    base_ref            TEXT NOT NULL,
    preview_port        INTEGER,
    memory_limit_mb     INTEGER,             -- Linux cgroups v2 内存上限，NULL 表示使用全局默认
    sort_order          INTEGER NOT NULL DEFAULT 0,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL,
    UNIQUE (project_id, path)
) STRICT;

-- 4. Provider 账号实例（按实例隔离凭据目录，与协议解耦；MVP 仅启用 codex / acp，V1 扩展 claude 等）
CREATE TABLE IF NOT EXISTS provider_instances (
    id                  TEXT PRIMARY KEY,
    driver_kind         TEXT NOT NULL CHECK (driver_kind IN ('codex', 'acp')),
    acp_registry_id     TEXT,                -- driver_kind='acp' 时记录 Registry ID 或本地命令名
    label               TEXT NOT NULL,
    isolated_home_dir   TEXT,                -- NULL 表示沿用宿主默认配置目录
    quota_snapshot_json TEXT,                -- 最新配额/重置时间快照
    quota_updated_at_ms INTEGER,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL
) STRICT;

-- 5. 对话线程（1 Worktree : N Threads；预埋 parent_thread_id 与解耦的 provider_session_id）
CREATE TABLE IF NOT EXISTS threads (
    id                      TEXT PRIMARY KEY,
    workspace_id            TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    parent_thread_id        TEXT REFERENCES threads(id) ON DELETE SET NULL,
    provider_instance_id    TEXT NOT NULL REFERENCES provider_instances(id) ON DELETE RESTRICT,
    model_id                TEXT NOT NULL,
    permission_mode         TEXT NOT NULL,   -- 驱动原生权限模式名（Codex 四档显式模式，默认 'auto'，ACP 各驱动默认对应受控自动审批档位；只读评审 Worker / Hand Off 强制降级 'read-only'/'default'）
    provider_session_id     TEXT,            -- 作用域外键；与 threads.id 解耦，预留 V1/V2 同线程切 Agent
    title                   TEXT NOT NULL,
    status                  TEXT NOT NULL CHECK (status IN ('idle', 'running', 'needs_decision', 'ready', 'error')),
    active_turn_id          TEXT,
    pending_approval_id     TEXT,            -- status='needs_decision' 时非空
    error_code              TEXT,            -- status='error' 时记录结构化错误码
    error_message           TEXT,
    total_input_tokens      INTEGER NOT NULL DEFAULT 0,
    total_output_tokens     INTEGER NOT NULL DEFAULT 0,
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
) STRICT;

-- 6. 规范只追加事件流（全局单调递增 seq 作为 SSH 断线重连与前端投影游标）
CREATE TABLE IF NOT EXISTS events (
    seq             INTEGER PRIMARY KEY,     -- 全局单调递增游标（由 event_seq_state 事务分配，删行永不复用）
    thread_id       TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    turn_id         TEXT,
    kind            TEXT NOT NULL CHECK (kind IN (
                        'user_message',
                        'assistant_message',
                        'reasoning',
                        'tool_call',
                        'tool_result',
                        'approval_requested',
                        'approval_resolved',
                        'question_asked',
                        'question_answered',
                        'turn_started',
                        'turn_completed',
                        'turn_cancelled',
                        'handoff_in',
                        'usage_reported',
                        'error'
                    )),
    payload_json    TEXT NOT NULL,           -- 严格合法 UTF-8 JSON
    created_at_ms   INTEGER NOT NULL
) STRICT;

-- 全局单调事件游标高水位（单行表，防止级联删行或重启后复用已删除的 seq）
CREATE TABLE IF NOT EXISTS event_seq_state (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    last_seq        INTEGER NOT NULL CHECK (last_seq >= 0)
) STRICT;

-- 7. Diff 行级 / 多行批注
CREATE TABLE IF NOT EXISTS diff_annotations (
    id                  TEXT PRIMARY KEY,
    workspace_id        TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    file_path           TEXT NOT NULL,
    start_line          INTEGER NOT NULL,
    end_line            INTEGER NOT NULL,
    hunk_fingerprint    TEXT NOT NULL,       -- 用于代码微调后的行号重锚定
    body_md             TEXT NOT NULL,
    status              TEXT NOT NULL CHECK (status IN ('open', 'sent', 'detached', 'resolved')),
    sent_thread_id      TEXT REFERENCES threads(id) ON DELETE SET NULL,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL
) STRICT;

-- 8. 轻量 VCS Checkpoint
CREATE TABLE IF NOT EXISTS checkpoints (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    thread_id       TEXT REFERENCES threads(id) ON DELETE SET NULL,
    event_seq       INTEGER REFERENCES events(seq) ON DELETE SET NULL,
    vcs_ref         TEXT NOT NULL,           -- Git tree/commit OID 或 V1 jj operation_id
    label           TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL
) STRICT;

-- 9. 共享工件与交接只读快照索引
CREATE TABLE IF NOT EXISTS artifacts (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    thread_id       TEXT REFERENCES threads(id) ON DELETE SET NULL,
    kind            TEXT NOT NULL CHECK (kind IN ('handoff_snapshot', 'report', 'attachment')),
    title           TEXT NOT NULL,
    file_path       TEXT NOT NULL,           -- 如 ~/.harn/snapshots/<id>.md
    byte_len        INTEGER NOT NULL,
    created_at_ms   INTEGER NOT NULL
) STRICT;

-- 核心查询索引
CREATE INDEX IF NOT EXISTS idx_workspaces_project ON workspaces(project_id, sort_order);
CREATE INDEX IF NOT EXISTS idx_workspaces_parent  ON workspaces(parent_workspace_id);
CREATE INDEX IF NOT EXISTS idx_threads_workspace  ON threads(workspace_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_threads_focus      ON threads(status, updated_at_ms)
    WHERE status IN ('needs_decision', 'ready', 'error');
CREATE INDEX IF NOT EXISTS idx_events_thread_seq  ON events(thread_id, seq);
CREATE INDEX IF NOT EXISTS idx_annotations_ws     ON diff_annotations(workspace_id, status, file_path);
CREATE INDEX IF NOT EXISTS idx_checkpoints_ws     ON checkpoints(workspace_id, created_at_ms DESC);
```

*(V1 演进说明：未来新增 `execution_runs`、`dag_nodes`、`dag_edges` 表时，直接通过外键引用 `workspaces(id)` 与 `threads(id)`，无需改动上述任何表。)*

---

## 3. 核心状态机规格

### 3.1 `ThreadStatus` 确定性状态机

```mermaid
stateDiagram-v2
    [*] --> idle : thread.create / hand_off
    idle --> running : thread.send_message
    ready --> idle : thread.mark_read (user opens & views)
    ready --> running : thread.send_message
    error --> running : thread.send_message (retry)
    error --> idle : thread.clear_error / mark_read

    running --> needs_decision : ApprovalRequested / QuestionAsked
    needs_decision --> running : ApprovalResolved / QuestionAnswered
    needs_decision --> idle : thread.cancel_turn

    running --> ready : TurnCompleted (not focused by UI)
    running --> idle : TurnCompleted (focused & read) / TurnCancelled
    running --> error : RateLimited / CgroupOom / DriverCrashed
```

### 3.2 状态流转约束表（拒绝非法流转返回 `invalid_state_transition`）

| 当前状态 | 触发事件 / 命令 | 目标状态 | 关键副作用 |
| :--- | :--- | :--- | :--- |
| `idle` / `ready` / `error` | `thread.send_message` | `running` | 创建新 `turn_id`、写 Checkpoint、追加 `user_message` + `turn_started`、清除旧 `error_code` |
| `running` | `thread.send_message` | *(拒绝)* | MVP 返回 `invalid_state_transition`（防止并发双写同一 Turn） |
| `running` | 驱动发出 `ApprovalRequested` / `QuestionAsked` | `needs_decision` | 记录 `pending_approval_id`、推送 `focus.counts_changed`（**绝不视为完成**） |
| `needs_decision` | `thread.resolve_approval`（允许或拒绝） | `running` | 清空 `pending_approval_id`、追加 `approval_resolved`、把决策回写给驱动 |
| `running` / `needs_decision` | `thread.cancel_turn` | `idle` | 向驱动发送中断信号、若涉及子进程树清理则回收、追加 `turn_cancelled` |
| `running` | 驱动发出 `TurnCompleted`（无待决提问） | `ready`（未聚焦）或 `idle`（已聚焦） | 清空 `active_turn_id`、更新 Token 累计、推送 `focus.counts_changed` |
| `running` | `RateLimited` / `CgroupOom` / `DriverCrashed` | `error` | 写入 `error_code`/`error_message`、回收子进程、推送异常提醒至 Focus Bar |
| `ready` | `thread.mark_read` | `idle` | Focus Bar `ready` 计数减 1，左侧栏不重排 |

### 3.3 SSH 远端环境连接状态机
- **`disconnected` → `bootstrapping`**（检测架构、按需上传静态 `harnd` 并校验 SHA-256、拉起远端守护进程与 Socket 转发）→ **`connected`**。
- **`connected` → `reconnecting`**（SSH 隧道断开；远端 `harnd` 与 Agent 进程继续运行；指数退避 `1s → 2s → 4s → 8s → max 30s`）→ **`connected`**（重连后桌面端携带最后已收到的 `last_seq` 调用 `system.subscribe_events`，增量补齐全部漏收事件与当前状态）。
- 认证失败或架构不支持直接进入 **`failed`**，附精确阶段与 stderr 摘要，停止自动重试并等待用户操作。

---

## 4. 线缆协议规格（`harnd` ↔ Desktop / Web / CLI）

> §4.2–§4.4 保留开局草图。现行协议以 [Rust 定义](../../crates/harn-protocol/src/lib.rs) 与自动生成的 TS 绑定为准，订阅顺序见[多客户端架构](harn-client-architecture.md)。

### 4.1 传输与帧格式
- **Unix Socket** 使用 NDJSON，每行一个 UTF-8 JSON-RPC 2.0 帧。CLI 默认连接 `~/.harn/run/harnd.sock`（权限 `0600`）。规划中的 GPUI 客户端复用同一接口，远端 Linux 计划通过 SSH 转发 Unix Socket。
- **Web** 通过可选的回环 WebSocket 连接，每条文本消息承载一个 JSON-RPC 帧。两种传输均遵守 `MAX_FRAME_BYTES`（16 MiB）。
- **版本握手** 首帧必须发送 `system.hello`，携带 `protocol_version` 与 `client_kind`（`desktop`、`cli`、`web`）。版本不匹配时服务端拒绝连接。`harnd mcp-worker-bridge` 在本机 Unix Socket 上改用 `harn-daemon` 内部私有的 `internal.worker_bridge_hello`（携带 `protocol_version` 与一次性 `bootstrap_token`），不暴露在公共协议与 Web TypeScript 绑定中。

```json
// Request
{"jsonrpc":"2.0","id":1,"method":"thread.send_message","params":{"thread_id":"thr_01J...","text":"修复 token 刷新竞态","context_chips":[]}}

// Response (Success)
{"jsonrpc":"2.0","id":1,"result":{"turn_id":"trn_01J...","event_seq":482}}

// Response (Error)
{"jsonrpc":"2.0","id":1,"error":{"code":-32010,"message":"workspace has uncommitted changes","data":{"kind":"dirty_workspace","dirty_files":3}}}

// Server Push Notification (no "id")
{"jsonrpc":"2.0","method":"event.appended","params":{"seq":483,"thread_id":"thr_01J...","event":{"kind":"assistant_message","text":"..."}}}
```

### 4.2 MVP RPC 方法总表

| 命名空间 | 方法名 | 核心入参 | 返回摘要 |
| :--- | :--- | :--- | :--- |
| **`system`** | `system.hello` | `protocol_version`, `client_kind` | `harnd_version`, `host_arch`, `host_os`, `latest_event_seq` |
| | `system.status` | — | `focus_counts`, `active_turns`, `memory_rss_bytes`, `cgroup_available` |
| | `system.subscribe_events` | `after_seq`, `workspace_id?` | 开始在当前连接推送实时通知流（自动先补发 `> after_seq` 增量） |
| **`project`** | `project.list` / `add` / `remove` | `root_path`, `name?` | `Project` 列表 / 创建结果 |
| **`workspace`** | `workspace.list` | `project_id?` | `Workspace` 树（含 `parent_workspace_id` 与聚合状态） |
| | `workspace.create` | `project_id`, `mode` (`NewWorktree` \| `ExistingBranchWorktree`；原 `ExistingBranch` 已废弃，`parent_workspace_id` 嵌套于 `NewWorktree`) | 新建 linked worktree `Workspace`（不自动建默认 Thread） |
| | `workspace.remove` | `workspace_id`, `remove_mode` (`Safe` \| `Force`), `child_policy`（`RemoveChildren` 含 `expected_descendant_ids`） | 删除回执（禁止删 `project_folder`；`project.remove` 另含 `expected_workspace_ids`） |
| | `workspace.diff` | `workspace_id`, `scope` (`WorkingTree` \| `AgainstBase`) | 文件级 `FileDiff[]`（含 hunk 与行号） |
| | `workspace.checkpoints` / `restore_checkpoint` | `workspace_id`, `checkpoint_id` | Checkpoint 列表 / 恢复结果 |
| | `workspace.set_memory_limit` | `workspace_id`, `limit_mb: Option<u32>` | 更新后的 `Workspace` |
| **`provider`** | `provider.list_instances` / `add_instance` | `driver_kind`, `label`, `isolated_home_dir?` | `ProviderInstance[]` |
| | `provider.probe_health` | `instance_id?` | 各驱动可执行性、CLI 版本、登录状态、支持的模型与原生权限模式 |
| | `provider.refresh_quota` | `instance_id?` | 最新 `QuotaSnapshot` |
| **`thread`** | `thread.list` / `create` | `workspace_id`, `provider_instance_id`, `model_id`, `permission_mode` | `Thread` |
| | `thread.send_message` | `thread_id`, `text`, `context_chips[]` | `turn_id`, `event_seq` |
| | `thread.cancel_turn` / `mark_read` | `thread_id` | `{ ok: true }` |
| | `thread.resolve_approval` | `thread_id`, `approval_id`, `decision` (`AllowOnce` \| `AllowSession` \| `SelectOption` \| `Deny`) | `{ ok: true }` |
| | `thread.hand_off` | `source_thread_id`, `target_workspace` (`SameWorkspace` \| `NewChildWorktree`), `target_provider_instance_id`, `target_model_id`, `instruction?` | 新 `Thread` + `snapshot_file_path`（权限强制降为目标驱动交互确认模式，不继承 `full-access`/`auto`/`yolo`） |
| | `thread.events` | `thread_id`, `after_seq?`, `limit` | 分页 `StoredEvent[]` |
| **`annotation`** | `annotation.list` / `create` / `update` / `delete` | `workspace_id`, `file_path`, `line_range`, `hunk_fingerprint`, `body_md` | `DiffAnnotation` |
| | `annotation.send_batch` | `workspace_id`, `annotation_ids[]`, `target_thread_id`, `extra_note?` | `turn_id`, `sent_count`（自动标为 `sent`） |
| **`preview`** | `preview.list_ports` / `start_proxy` / `stop_proxy` | `workspace_id`, `target_port` | 本地反代 URL（含注入 DOM Picker 标记） |
| **`shell`** | `shell.open` / `write` / `resize` / `close` | `workspace_id`, `shell_id`, `cols`, `rows`, `data_b64` | `shell_id`（独立普通 PTY，与 Agent 零耦合） |

SSH 主机管理与隧道属后续规划。连接建立后，桌面端和 CLI 将通过转发的 Socket 访问远端 `harnd` 的同一套 RPC。

### 4.3 服务端推送通知（Notifications）
- `event.appended`：单条规范事件实时增量推送（含全局 `seq`）。
- `thread.status_changed`：`{ thread_id, workspace_id, status, pending_approval_id?, error_code? }`。
- `focus.counts_changed`：`{ needs_decision, ready, error }`（驱动顶部 Focus Bar 即时刷新）。
- `quota.updated`：`{ provider_instance_id, quota_snapshot }`。
- `shell.output`：`{ shell_id, data_b64 }`（仅推送给订阅该附属终端的连接）。

### 4.4 标准应用错误码（`error.data.kind`）

| JSON-RPC Code | `kind` | 触发场景与前端处理 |
| :--- | :--- | :--- |
| `-32001` | `not_found` | 实体 ID 不存在 |
| `-32002` | `invalid_state_transition` | 如向 `running` 线程重复发消息、审批已过期 |
| `-32010` | `dirty_workspace` | `RemoveMode::Safe` 删除含未提交改动的工作区（`data` 含 `dirty_files` / `dirty_workspace_ids`；含子工作区不报此错） |
| `-32011` | `branch_in_use` | 目标分支已被另一 Worktree 检出（`data.conflict_path` 附冲突路径） |
| `-32020` | `driver_unavailable` | 未安装 CLI 或未完成登录（`data.install_hint`） |
| `-32021` | `rate_limited` | 驱动触发限流（`data.reset_at_ms` 附预计重置时间） |
| `-32022` | `cgroup_oom` | Linux `cgroups v2` 触发内存封顶 OOM（`data.limit_mb`） |
| `-32030` | `ssh_bootstrap_failed` | SSH 握手、架构检测或上传静态 `harnd` 失败（`data.stage`, `data.stderr`） |

---

## 5. 核心 Rust 2024 类型与 Trait 签名

以下签名可直接作为 `crates/harn-protocol`、`crates/harn-agent`、`crates/harn-vcs`、`crates/harn-store` 的初始骨架。

### 5.1 领域 Newtype、强枚举与交接包（`harn-protocol`）

```rust
use std::path::PathBuf;
use serde::{Deserialize, Serialize};

macro_rules! define_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

define_id!(EnvironmentId);
define_id!(ProjectId);
define_id!(WorkspaceId);
define_id!(ProviderInstanceId);
define_id!(ThreadId);
define_id!(TurnId);
define_id!(ApprovalId);
define_id!(AnnotationId);
define_id!(CheckpointId);
define_id!(ArtifactId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventSeq(pub i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DriverKind {
    Codex,
    Acp,
    // V1 按需扩展 Claude 等原生驱动（#[non_exhaustive] 保证非破坏性演进）
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ThreadStatus {
    Idle,
    Running { turn_id: TurnId },
    NeedsDecision { turn_id: TurnId, approval_id: ApprovalId },
    Ready,
    Error { code: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalDecision {
    AllowOnce,
    AllowSession,
    SelectOption { option_id: String },
    Deny { reason: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoveMode {
    Safe,
    Force,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextChip {
    File { path: PathBuf, line_range: Option<(u32, u32)> },
    DomElement { selector: String, outer_html: String, computed_styles: String, note: Option<String> },
    DiffAnnotationBatch { annotation_ids: Vec<AnnotationId> },
}

/// 确定性交接包：零内置回溯 MCP，凭磁盘只读快照路径供新 Agent 原生读文件回溯。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPacket {
    pub source_driver: DriverKind,
    pub source_thread_id: ThreadId,
    pub origin_goal: String,
    pub vcs_snapshot: VcsSnapshotFacts,
    pub recent_excerpt: String,
    pub snapshot_file_path: PathBuf,
    pub artifact_refs: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsSnapshotFacts {
    pub branch_or_change: String,
    pub head_commit: String,
    pub diff_stat: String,
    pub modified_files: Vec<String>,
}
```

### 5.2 异构驱动 Trait（`harn-agent`，对象安全）

```rust
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type EventStream = Pin<Box<dyn futures_core::Stream<Item = Result<DriverEvent, DriverError>> + Send>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverCapabilities {
    pub native_permission_modes: Vec<PermissionModeOption>,
    pub supports_plan_mode: bool,
    pub supports_reasoning_stream: bool,
    pub supports_usage_reporting: bool,
}

#[derive(Debug, Clone)]
pub struct SessionStartSpec {
    pub thread_id: ThreadId,
    pub workspace_path: PathBuf,
    pub model_id: Option<String>,
    pub permission_mode: String,
    pub isolated_home_dir: Option<PathBuf>,
    pub existing_session_id: Option<String>,
    pub shared_mcp_servers: Vec<McpServerSpec>,
    pub sandbox_scope: SandboxLaunchPolicy,
}

/// 所有异构 Agent（MVP：原生 Codex app-server / 通用 ACP；V1 扩展其他原生驱动）的统一驱动边界。
pub trait AgentDriver: Send + Sync {
    fn kind(&self) -> DriverKind;
    fn capabilities(&self) -> DriverCapabilities;

    fn probe_health(&self, isolated_home: Option<&std::path::Path>)
        -> BoxFuture<'_, Result<DriverHealth, DriverError>>;

    fn start_session(&self, spec: SessionStartSpec)
        -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>>;
}

/// 单个活跃 Agent 会话句柄；严禁在 Drop 中阻塞，优雅退出通过 close() 完成。
pub trait AgentSession: Send + Sync {
    fn provider_session_id(&self) -> Option<&str>;
    fn send_turn(&mut self, turn_id: TurnId, prompt: String)
        -> BoxFuture<'_, Result<EventStream, DriverError>>;
    fn resolve_approval(&self, approval_id: &ApprovalId, decision: ApprovalDecision)
        -> BoxFuture<'_, Result<(), DriverError>>;
    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>>;
    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>>;
}
```

### 5.3 VCS 抽象 Trait（`harn-vcs`，MVP 实现 `GitVcs`、V1 插拔 `JjVcs`）

```rust
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceCreateSpec {
    NewWorktree {
        branch_name: String,
        base_ref: String,
        target_dir: PathBuf,
    },
    ExistingBranch {
        branch_name: String,
    },
}

pub trait WorkspaceVcs: Send + Sync {
    fn create_workspace(&self, repo_root: &Path, spec: WorkspaceCreateSpec)
        -> BoxFuture<'_, Result<CreatedWorkspace, VcsError>>;

    fn snapshot_facts(&self, workspace_path: &Path, base_ref: &str)
        -> BoxFuture<'_, Result<VcsSnapshotFacts, VcsError>>;

    fn diff(&self, workspace_path: &Path, scope: DiffScope)
        -> BoxFuture<'_, Result<Vec<FileDiff>, VcsError>>;

    fn create_checkpoint(&self, workspace_path: &Path, label: &str)
        -> BoxFuture<'_, Result<String, VcsError>>;

    fn restore_checkpoint(&self, workspace_path: &Path, vcs_ref: &str)
        -> BoxFuture<'_, Result<(), VcsError>>;

    fn remove_workspace(&self, repo_root: &Path, workspace_path: &Path, mode: RemoveMode)
        -> BoxFuture<'_, Result<(), VcsError>>;
}
```

### 5.4 存储抽象 Trait（`harn-store`，将 `turso` `0.8.4` 完全隔离在实现层）

```rust
/// 内部由 TursoStore 实现：读走连接池，写经单写者 Actor 串行落盘以避开同连接并发写冲突。
pub trait Store: Send + Sync {
    fn migrate(&self) -> BoxFuture<'_, Result<(), StoreError>>;
    fn append_event(&self, event: NewEvent) -> BoxFuture<'_, Result<EventSeq, StoreError>>;
    fn list_events_after(&self, after: EventSeq, limit: usize)
        -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>>;
    fn transition_thread_status(
        &self,
        thread_id: &ThreadId,
        expected: &ThreadStatus,
        next: ThreadStatus,
    ) -> BoxFuture<'_, Result<(), StoreError>>;
    fn focus_counts(&self) -> BoxFuture<'_, Result<FocusCounts, StoreError>>;
    // 其余 Project / Workspace / ProviderInstance / Annotation / Checkpoint / Artifact CRUD 同风格
}
```

### 5.5 规范库错误类型原则
各库 crate（`harn-store`、`harn-agent`、`harn-vcs`、`harn-sandbox`）均使用 `thiserror` 定义各自作用域内的强类型错误枚举（实现 `std::error::Error + Send + Sync + 'static`，严禁在库公共 API 暴露 `anyhow::Error`），仅在顶层二进制 `harn-daemon` 与 `harn-cli` 中统一映射为 §4.4 的 JSON-RPC 结构化错误码。
