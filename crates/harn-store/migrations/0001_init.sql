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
    vcs_kind            TEXT NOT NULL CHECK (vcs_kind IN ('git_worktree', 'git_branch', 'jj_workspace')),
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
    permission_mode         TEXT NOT NULL,   -- 驱动原生权限模式名（默认 'ask'）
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
    side                TEXT NOT NULL CHECK (side IN ('old', 'new')),
    scope               TEXT NOT NULL CHECK (scope IN ('working_tree', 'against_base')),
    start_line          INTEGER NOT NULL CHECK (start_line >= 1),
    end_line            INTEGER NOT NULL CHECK (end_line >= start_line),
    hunk_fingerprint    TEXT NOT NULL,       -- 用于代码微调后的行号重锚定
    anchor_json         TEXT NOT NULL,       -- 选区行与上下文重锚定载荷（严格合法 UTF-8 JSON）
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
