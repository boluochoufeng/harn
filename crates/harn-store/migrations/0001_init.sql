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

-- 2. 项目（Git 仓库或普通目录）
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
    vcs_kind            TEXT NOT NULL CHECK (vcs_kind IN ('project_folder', 'plain_directory', 'git_worktree', 'jj_workspace')),
    path                TEXT NOT NULL,
    branch_or_change    TEXT NOT NULL,
    base_ref            TEXT NOT NULL,
    preview_port        INTEGER,
    memory_limit_mb     INTEGER,             -- Linux cgroups v2 内存上限，NULL 表示使用全局默认
    sort_order          INTEGER NOT NULL DEFAULT 0,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL,
    CHECK (vcs_kind NOT IN ('project_folder', 'plain_directory') OR parent_workspace_id IS NULL),
    UNIQUE (project_id, path)
) STRICT;

-- 4. Provider 账号实例（按实例隔离凭据目录，驱动类型标识具体代理）
CREATE TABLE IF NOT EXISTS provider_instances (
    id                    TEXT PRIMARY KEY,
    driver_kind           TEXT NOT NULL CHECK (driver_kind IN ('codex', 'agy', 'qwen', 'cursor')),
    isolation             TEXT NOT NULL CHECK (isolation IN ('host_default', 'managed')),
    label                 TEXT NOT NULL CHECK (length(trim(label)) > 0),
    system_prompt         TEXT,
    worker_access         TEXT NOT NULL CHECK (worker_access IN ('enabled', 'disabled')),
    revision              INTEGER NOT NULL CHECK (revision >= 1),
    created_at_ms         INTEGER NOT NULL,
    updated_at_ms         INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS provider_quotas (
    instance_id        TEXT PRIMARY KEY REFERENCES provider_instances(id) ON DELETE CASCADE,
    snapshot_json      TEXT,
    snapshot_at_ms     INTEGER,
    limited_at_ms      INTEGER,
    limit_reset_at_ms  INTEGER,
    CHECK ((snapshot_json IS NULL) = (snapshot_at_ms IS NULL)),
    CHECK (limited_at_ms IS NOT NULL OR limit_reset_at_ms IS NULL),
    CHECK (snapshot_json IS NOT NULL OR limited_at_ms IS NOT NULL)
) STRICT;

-- 5. 对话线程（1 Worktree : N Threads；预埋 parent_thread_id 与解耦的 provider_session_id）
CREATE TABLE IF NOT EXISTS threads (
    id                      TEXT PRIMARY KEY,
    workspace_id            TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    dispatch_depth          INTEGER NOT NULL DEFAULT 0 CHECK (dispatch_depth >= 0),
    hold_auto_wake          INTEGER NOT NULL DEFAULT 0 CHECK (hold_auto_wake IN (0, 1)),
    parent_thread_id        TEXT REFERENCES threads(id) ON DELETE SET NULL,
    provider_instance_id    TEXT NOT NULL REFERENCES provider_instances(id) ON DELETE RESTRICT,
    model_id                TEXT CHECK (model_id IS NULL OR length(trim(model_id)) > 0),
    permission_mode         TEXT CHECK (permission_mode IS NULL OR length(trim(permission_mode)) > 0),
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

-- 5b. 线程持久化后续消息队列（清空后仍保留 revision，防止过期编辑命中新提示）
CREATE TABLE IF NOT EXISTS thread_queues (
    thread_id   TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    revision    INTEGER NOT NULL,
    paused      INTEGER NOT NULL CHECK (paused IN (0, 1)),
    items_json  TEXT NOT NULL
) STRICT;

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
    provider_instance_id  TEXT NOT NULL,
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

-- 6. 规范只追加事件流（全局单调递增 seq 作为 SSH 断线重连与前端投影游标）
CREATE TABLE IF NOT EXISTS events (
    seq             INTEGER PRIMARY KEY,     -- 全局单调递增游标（由 event_seq_state 事务分配，删行永不复用）
    thread_id       TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    turn_id         TEXT,
    kind            TEXT NOT NULL,           -- 事件类型由 Rust EventKind 枚举在应用边界校验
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
    side                TEXT NOT NULL CHECK (side IN ('old', 'new')),
    scope               TEXT NOT NULL CHECK (scope IN ('working_tree', 'against_base')),
    start_line          INTEGER NOT NULL CHECK (start_line >= 1),
    end_line            INTEGER NOT NULL CHECK (end_line >= start_line),
    hunk_fingerprint    TEXT NOT NULL,       -- 用于代码微调后的行号重锚定
    anchor_json         TEXT NOT NULL,       -- 选区行与上下文重锚定载荷（严格合法 UTF-8 JSON）
    body_md             TEXT NOT NULL,
    revision            INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    status              TEXT NOT NULL CHECK (status IN ('open', 'sent', 'detached', 'resolved')),
    sent_thread_id      TEXT REFERENCES threads(id) ON DELETE SET NULL,
    sent_turn_id        TEXT,                -- 批量发送到的目标 turn，用于跨重载精确回跳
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
CREATE UNIQUE INDEX IF NOT EXISTS idx_provider_instances_host_default
    ON provider_instances(driver_kind)
    WHERE isolation = 'host_default';
CREATE INDEX IF NOT EXISTS idx_threads_provider ON threads(provider_instance_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_provider_instances_driver_label
    ON provider_instances(driver_kind, label COLLATE NOCASE);
CREATE UNIQUE INDEX IF NOT EXISTS idx_workspaces_project_root
    ON workspaces(project_id) WHERE vcs_kind IN ('project_folder', 'plain_directory');
CREATE INDEX IF NOT EXISTS idx_workspaces_project ON workspaces(project_id, sort_order);
CREATE INDEX IF NOT EXISTS idx_workspaces_parent  ON workspaces(parent_workspace_id);
CREATE INDEX IF NOT EXISTS idx_threads_workspace  ON threads(workspace_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_threads_focus      ON threads(status, updated_at_ms)
    WHERE status IN ('needs_decision', 'ready', 'error');
CREATE INDEX IF NOT EXISTS idx_events_thread_seq  ON events(thread_id, seq);
CREATE INDEX IF NOT EXISTS idx_annotations_ws     ON diff_annotations(workspace_id, status, file_path);
CREATE INDEX IF NOT EXISTS idx_checkpoints_ws     ON checkpoints(workspace_id, created_at_ms DESC);

-- Receipts outlive deleted threads so delayed requests cannot claim an old ID.
CREATE TABLE IF NOT EXISTS client_requests (
    client_request_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    state TEXT NOT NULL,
    created_thread_id TEXT,
    turn_id TEXT,
    event_seq INTEGER,
    queue_revision INTEGER,
    CHECK (
        (kind = 'create' AND state IN ('not_committed', 'created')) OR
        (kind = 'send_message' AND state IN ('not_committed', 'launching', 'persisted')) OR
        (kind = 'enqueue' AND state IN ('not_committed', 'enqueued'))
    ),
    CHECK ((created_thread_id IS NOT NULL) = (state = 'created')),
    CHECK ((turn_id IS NOT NULL) = (kind = 'enqueue' OR state IN ('launching', 'persisted'))),
    CHECK ((event_seq IS NOT NULL) = (state = 'persisted') AND (event_seq IS NULL OR event_seq > 0)),
    CHECK ((queue_revision IS NOT NULL) = (state = 'enqueued') AND (queue_revision IS NULL OR queue_revision > 0))
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS client_requests_launching
    ON client_requests (target_id, turn_id) WHERE state = 'launching';

CREATE TABLE IF NOT EXISTS annotation_batch_receipts (
    client_request_id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL,
    target_thread_id TEXT NOT NULL,
    request_fingerprint TEXT,
    items_json TEXT,
    state TEXT NOT NULL CHECK (state IN ('not_committed', 'launching', 'persisted', 'sent', 'uncertain', 'released')),
    turn_id TEXT,
    event_seq INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    CHECK (
        (state = 'not_committed' AND event_seq IS NULL)
        OR (request_fingerprint IS NOT NULL AND items_json IS NOT NULL AND turn_id IS NOT NULL AND (
            (state = 'launching' AND event_seq IS NULL)
            OR (state IN ('persisted', 'sent', 'uncertain', 'released') AND event_seq IS NOT NULL AND event_seq > 0)
        ))
    )
) STRICT;

CREATE INDEX IF NOT EXISTS idx_ann_batch_receipts_active ON annotation_batch_receipts(workspace_id)
    WHERE state IN ('launching', 'persisted', 'uncertain');
