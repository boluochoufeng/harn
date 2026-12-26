# Harn 架构设计文档（Architecture Design Document）

> **项目名称**：**Harn**（CLI：`harn`｜常驻守护进程：`harnd`｜数据目录：`~/.harn/`）
> **版本**：v1.3（2026-12-20 · 多客户端架构、GPUI 桌面路线与 Web 现状对齐）
> **关联文档**：[多客户端架构与状态归属](harn-client-architecture.md) · [垂直切片路线图](harn-roadmap-and-agents-guide.md) · [全产品领域重构计划](harn-domain-refactor-plan.md) · [跨 Agent Worker 派发设计](harn-worker-dispatch-design.md) · [对话 UX 规格](harn-conversation-ux-spec.md) · [工程规范](../../AGENTS.md)
> **许可与隐私宪章**：[MIT + NO CLAUDE（MITNC-1.0）](../../LICENSE) · 纯 BYO 订阅 · **架构级零默认出站遥测** · 零商业云绑定

---

## 1. 产品定位与核心架构哲学

### 1.1 Meta-Harness 架构哲学
传统 Coding Agent（Claude Code、Codex、OpenCode、Gemini CLI 等）是以**单次 LLM 推理**为执行原语的 **Harness**。**Harn** 将抽象再抬升一层，构建运行在各家 Coding Agent 之上的 **Meta-Harness（外化的确定性运行时）**：

> **把各家 Coding Agent 视为可热插拔的异构执行单元（Compute Units），将原本耦合在单 Agent 内部的上下文、执行环境、控制面与编排能力外化到单文件静态 Rust 守护进程 `harnd` 中。**

这一哲学沉淀为 **4 根正交底座支柱**：
1. **异构算力抽象（Compute Units）**：通过统一的 `AgentDriver` Trait（原生 Codex Rust 驱动 + 共享 ACP v1 驱动），以一等 `DriverKind::{Codex, Agy, Qwen, Cursor}` 按账号实例隔离并统一驱动异构 Agent（后续按需扩展更多原生或 ACP 驱动）。
2. **外化状态与上下文（Externalized State）**：规范事件流、行级 Diff 批注、只读会话快照与共享产物均归 `harnd` 内嵌的 **Turso（纯 Rust SQLite 兼容数据库）** 与文件系统持有，不锁死在任何一家 Agent 的上下文窗口内。
3. **外化执行环境与隔离（Externalized Runtime）**：Worktree（含父子谱系）、VCS 抽象（`WorkspaceVcs`），以及规划中的 Linux `cgroups v2` 进程树内存封顶、SSH 远端静态 `harnd` 自动下发与轻量反代预览环境，全部由外层统一供给与回收。
4. **外化确定性控制面（Deterministic Control Plane）**：把**必须确定**的事情交给 Rust——诚实权限拦截、多账号凭据隔离与额度账本、确定性交接快照采集、人类审阅断点与资源回收。

在此 4 根底座之上，所有协作模式统一退化为**顶层可插拔执行拓扑（Execution Topologies）**：
- **单节点**：普通单线程结构化 Chat；
- **同工作区并行**：`1 Worktree : N Threads`（同一工作目录多标签协作，如 Claude 写码 + Codex 审阅）；
- **1 层轻量父子（Slice 1 `W1` 与 Slice 2 `W2` 均已落地，详见 [harn-worker-dispatch-design.md](harn-worker-dispatch-design.md)）**：跨模型异步 Worker 派发（硬锁深度 1，数据模型与调度状态机按任意深度同构预留）；
- **人机共编 DAG（V1）**：AI 生成任务图草案 → 人类审改与设断点 → `harnd` 按拓扑序确定性调度，支持单节点换模型重跑。

### 1.2 明确非目标（Explicit Anti-Goals）
为保持轻量与高可维护性，以下能力**明确排除**（或锁定在低优先级）：
- **不做 Electron / Node.js 后端**：消除常驻高内存税与多运行时维护成本。
- **不做 Chat ⇄ PTY 双向切换**：不逆向各家私有 JSONL/SQLite Transcript，不做单写者进程租约锁，不做 `OSC 7501` 终端状态猜测；仅保留完全解耦的附属人类 Shell 面板。
- **不做交互式 TUI 客户端**：`harn` 提供轻量命令、流式跟踪和 `--json` 输出，图形工作台负责行级批注、折叠卡片等交互。
- **不做内嵌代码编辑器（Monaco）**：手改代码一键外跳用户习惯的 `$EDITOR`（Zed / VS Code / Neovim）。
- **不做自动验证门（Verification Gate）**：不猜项目测试命令、不搞后台自动重试循环。
- **不做邮件式侧栏规则**：不引入复杂的 `Working 折叠 / Settle / Snooze / Auto-settle` 自动重排，保住空间位置记忆。
- **不做无监督黑盒自主 Meta-Loop**：Harn 是**人类掌舵的外骨骼**，关键节点推进与跨分支合并始终由人掌控。
- **MVP 暂不做同线程原地切 Agent**：状态机复杂、收益可由 `1:N` 多标签 + 一键 **Tab Hand Off** 覆盖，仅在数据模型预留无痛扩展入口（留待 V1/V2）。

---

## 2. 系统总体分层架构

```mermaid
flowchart TB
    subgraph CLIENTS["Clients"]
        WEB["React Web"]
        CLI["harn CLI"]
        DESK["GPUI Desktop (planned)"]
    end

    subgraph TRANSPORT["harn-protocol · JSON-RPC"]
        WS["Opt-in loopback WebSocket"]
        UDS["Unix domain socket"]
        SSH["SSH forwarded socket (planned)"]
    end

    subgraph DAEMON["Authoritative Rust Meta-Harness Daemon (harnd)"]
        direction TB
        TOP["Execution Topologies (Single / 1:N / 1-Level Async Workers W1/W2 / Planned: Tab Hand Off | V1: Human-Steered DAG)"]

        subgraph PILLARS["Four Orthogonal Pillars"]
            P1["1. Compute Units (harn-agent): First-Class DriverKind (Native Codex + Shared ACP v1 for Agy/Qwen/Cursor)"]
            P2["2. Externalized State (harn-store + StreamHub): Embedded Turso 0.8.4 Durable Milestones + In-Memory Live Stream + Queues & Annotations"]
            P3["3. Externalized Runtime (harn-vcs + Planned sandbox/preview/shell): GitVcs (V1 JjVcs) + PGID Cleanup (cgroups v2 Deferred)"]
            P4["4. Deterministic Control (harn-ledger): Honest Permissions + Multi-Account Isolation + Quota & Token HUD"]
        end

        TOP --> P1 & P2 & P3 & P4
    end

    WEB --> WS --> DAEMON
    CLI --> UDS --> DAEMON
    DESK -.-> UDS
    DESK -.-> SSH
    CLI -.-> SSH
    SSH -.-> DAEMON
```

实线为现有连接，虚线为规划中的连接。Rust 客户端将在各自进程内复用 `harn-client`。依赖边界与跨端验收见[多客户端架构](harn-client-architecture.md)。

**核心设计原则**：
- **业务状态由 `harnd` 统一管理**。客户端提交意图、渲染投影、处理交互，可保留草稿、选区和视图缓存。客户端退出或断线不取消守护进程中的任务。
- **本地与 SSH 远端 100% 同权（远端 SSH 为规划中）**：设计目标是在远端 Linux 运行与本地相同的静态单二进制 `harnd`，所有结构化 Chat、Diff 批注，以及后续接入的反代预览与 `cgroups v2` 均在远端原生执行，零功能降级。
- **双层 Harness 分层共存**：尊重用户磁盘上原有的 `.claude` / `.codex` / `CLAUDE.md` / `AGENTS.md` / 原生 MCP 配置绝不篡改；`harnd` 仅在启动会话时叠加公共层（共享 MCP、账号凭据隔离目录、项目级补充指令）。

---

## 3. 核心领域模型与 Turso 存储设计

权威状态全部存储于 `harnd` 所在主机的 `~/.harn/state.db`，采用纯 Rust 嵌入式数据库 **Turso（`turso` `0.8.4`，配置 `default-features = false, features = ["pure-rust-crypto"]`，兼容 SQLite `3.50.4` 文件格式与 SQL 方言）**。写路径运行于独立 OS 线程（`harn-store-writer`），文件库启用 `WAL` + `synchronous = NORMAL` 与 `append_event` 32 条上限 group-commit，全连接启用 `temp_store = MEMORY` 与热点查询缓存；实时 token/reasoning/工具输出走内存态 `StreamHub`（`thread.stream_delta` / `thread.stream_snapshot`）而不占用持久化 `EventSeq`，Turso `events` 表仅持久化里程碑事件并配合 commit-first 原子终态收敛。核心收益：**运行期零外部 `libsqlite3.so` 动态库依赖**（配合低版本 glibc 基线即可产出跨发行版即拷即跑的单文件 `harnd`；构建期仍需 `clang`/`libclang` 支持 `turso_core` 的 `bindgen`/`simsimd`）、原生异步 API 贴合 Tokio、可选行级并发写（MVCC `BEGIN CONCURRENT`），且保持标准 SQLite 文件格式兼容。模型预先埋入父子谱系与解耦的外键，保证从 MVP 演进至 V1 Worker/DAG 与同线程切 Agent 零表结构重构。

```mermaid
erDiagram
    ENVIRONMENT ||--o{ PROJECT : hosts
    PROJECT ||--o{ WORKSPACE : contains
    WORKSPACE ||--o{ WORKSPACE : "parent_workspace_id (optional)"
    WORKSPACE ||--o{ THREAD : owns
    WORKSPACE ||--o{ DIFF_ANNOTATION : anchors
    THREAD ||--o{ THREAD : "parent_thread_id (optional)"
    PROVIDER_INSTANCE ||--o{ THREAD : drives
    THREAD ||--o{ EVENT : appends
    THREAD ||--o{ ARTIFACT : emits

    ENVIRONMENT {
        text id PK
        text kind "local | ssh"
        text ssh_alias
        text remote_arch
        text harnd_version
    }
    PROJECT {
        text id PK
        text environment_id FK
        text root_path
        text default_base_ref
        text shared_config_json
    }
    WORKSPACE {
        text id PK
        text project_id FK
        text parent_workspace_id FK "nullable, tree lineage"
        text vcs_kind "project_folder | git_worktree | jj_workspace"
        text path
        text branch_or_change
        integer preview_port
    }
    PROVIDER_INSTANCE {
        text id PK
        text driver_kind "codex | agy | qwen | cursor"
        text label
        text isolated_home_dir
        text quota_snapshot_json
    }
    THREAD {
        text id PK
        text workspace_id FK
        text parent_thread_id FK "nullable, worker/handoff lineage"
        text provider_instance_id FK
        text model_id "nullable"
        text provider_session_id "scoped ref, decoupled for future in-place switch"
        integer dispatch_depth "0 = user, >= 1 = worker"
        integer hold_auto_wake "0 | 1"
        text status "idle | running | needs_decision | ready | error"
    }
    EVENT {
        integer seq PK
        text thread_id FK
        text kind "user_message | assistant_message | tool_call | approval_requested | ..."
        text payload_json
        integer created_at_ms
    }
    DIFF_ANNOTATION {
        text id PK
        text workspace_id FK
        text file_path
        integer start_line
        integer end_line
        text hunk_fingerprint
        text body_md
        text status "open | sent | detached | resolved"
    }
    ARTIFACT {
        text id PK
        text thread_id FK
        text title
        text file_path
    }
```

*（注：上图为精简核心 ER；完整 14 张 `STRICT` 表与 15 条索引——含 `thread_queues`、`worker_batches`、`worker_runs`、`event_seq_state`、`checkpoints`、`schema_migrations`——以 [0001_init.sql](../../crates/harn-store/migrations/0001_init.sql) 为准。）*

**关键数据不变量与 Turso 工程约束**：
1. **App ID 为主，Provider Session ID 为外键**：`threads.id` 是系统内唯一主键，`provider_session_id` 仅是作用域引用；未来若启用“同线程原地切换 Agent”，只需替换 `provider_instance_id` / `provider_session_id` 并写入一条 `handoff_in` 事件，无需改动表结构。
2. **语义状态机严分两类结束**：协议 Turn 结束时必须区分 **`needs_decision`**（存在待答澄清提问或待批权限卡片 → 计入 `FocusCounts` 并冒泡至 `Mod+J` / `Mod+K` 注意力跳转，绝不触发下游交接）与 **`ready`**（无阻塞正常完成 → 通知审阅或供下游交接）。
3. **单进程独占所有权（契合 Turso `COMPAT.md` 边界）**：Turso 不支持与原生 SQLite 在多进程间混合同时读写同一文件；Harn 架构中仅由唯一的 `harnd` 守护进程独占打开 `~/.harn/state.db`，所有客户端一律经 RPC 访问。
4. **严格 UTF-8 与标准 SQL 子集**：Turso 文本列强制合法 UTF-8，原始命令输出在落盘 `TEXT` 前统一清洗（或二进制内容存 `BLOB`）；MVP 坚持标准 SQLite 兼容 SQL 并将访问收敛在 `harn-store` Trait 后，保留按需零改动切换回 SQLite 的退路。
5. **项目与工作区生命周期不变量（`5b70bd3` / `87ab4e3`）**：
   - 保持 `Project → Workspace → N Threads` 模型；`project.add` 接受 Git 仓库或普通目录并原子创建唯一根工作区 `VcsKind::ProjectFolder`（命名兼顾 SSH 远端，不用 `Local`；不可通过 `workspace.remove` 单删；已移除外部目录手动归入 `workspace.register_local`）。
   - `projects` 不设 `root_workspace_id` 外键列以避免与 `workspaces.project_id` 形成循环外键，而是通过表级 `CHECK (vcs_kind != 'project_folder' OR parent_workspace_id IS NULL)` 与部分唯一索引 `idx_workspaces_project_root` 约束“每项目至多 1 个无父根”，由 `Project` DTO 派生 `root_workspace_id`；`VcsKind::JjWorkspace` 有意保留供后续测试。
   - 拆分 `RemoveMode`（`Safe | Force`）与 `WorkspaceChildPolicy`（`KeepChildren | RemoveChildren`）；`RemoveChildren`（`expected_descendant_ids`）与 `project.remove`（`expected_workspace_ids`）即使在 `Force` 下也在项目锁内校验快照集合，漂移返回 `-32013`（`workspaces_changed`）。
   - `thread.delete`（`Store::delete_idle_thread`）仅删除空闲/已就绪/错误线程，拒绝活跃回合、非空队列及阻塞 worker run（详见 [harn-worker-dispatch-design.md §5.4](harn-worker-dispatch-design.md#54-拒审空输出取消删除与无条件重启恢复)）。

---

## 4. 核心子系统工程设计

### 4.1 异构计算单元层（`harn-agent`）
定义统一的异步 Trait `AgentDriver`：
- **能力单一真相源**：驱动通过静态 `DriverInstanceProfile` 与健康探测 `DriverHealth`（`ProviderQuotaSupport`、`ReasoningEffortCatalog`、`supports_system_prompt_append`、动态 `allowed_permission_modes` / `default_permission_mode`）声明能力。上层 Daemon 与 UI 只读能力字段，不在业务层硬编码厂商分支。
- **诚实权限铁律**：仅暴露该 Provider 原生强制执行的权限模式（Codex 取消不透明的 `own` 元档位，采用四档语义明确的显式模式，按 `approvalPolicy × sandbox × approvalsReviewer` 映射为 `read-only` / `workspace-write` / `auto`（默认，Approve for me） / `full-access`；ACP 由会话握手返回的 `modes` / `config_options` 动态发现，且各具体 Agent 驱动预设须显式声明默认偏好顺序：优先受控自动审批档位，例如 Agy `auto` → `accept-edits` → `default`、Qwen `auto` → `acceptEdits` → `default`、Cursor `agent`，以后新增的 Agent 驱动均遵循同一规范，绝不静默默认无护栏绕过档位），**绝不靠自动回复“同意”去伪造缺失权限模式**；ACP 切换权限优先使用同步确认的 `session/set_config_option(Mode)`（未声明时回退 `session/set_mode`），新建与恢复会话均校验生效模式，且每张审批卡片必须允许拒绝。
- **两类底座、四个一等 `DriverKind` 驱动**（取消通用 `Custom ACP` 逃生舱，每个受支持 Agent 经实测显式纳入；后续按需扩展更多原生或 ACP 驱动）：
  1. **原生 Codex 驱动（`DriverKind::Codex`）**：Rust 直接拉起 `codex app-server --stdio`，经 stdio JSON-RPC 双向通信，原生支持结构化会话与额度信息；通过 `CODEX_HOME` 实现多账号隔离。
  2. **共享 ACP v1 驱动（`AcpAgent::{Agy, Qwen, Cursor}`）**：基于官方 Rust SDK `agent-client-protocol`（`5.6.1`，Edition 2024）适配 **Antigravity（`agy`）**、**Qwen Code（`qwen`）** 与 **Cursor Agent（`cursor-agent`）**，通过 `HOME`/`XDG_*` 实现多账号隔离（`IsolatedLaunchSpec` 归位 `crates/harn-agent/src/isolation.rs`，使 `harn-agent` 与 `harn-ledger` 完全平级解耦）。

### 4.2 跨 Agent 协作拓扑：异步 Worker 派发与确定性交接
当前协作拓扑聚焦两条互补路径：
- **跨 Agent 异步 Worker 派发（Slice 1 `W1` 与 Slice 2 `W2` 均已落地，详见 [harn-worker-dispatch-design.md](harn-worker-dispatch-design.md)）**：主线程 Agent 通过 `harnd mcp-worker-bridge`（或 `harn worker` CLI）异步并行派发 1 到 N 个异构 Worker 线程（Slice 1 同工作区并行评审/多轮复审；Slice 2 `new_child` 隔离开发与 `harn worker` CLI），完成后自动聚合唤醒父线程，全程保持人类可围观、可审批、可中止。
- **一键 Tab Hand Off（确定性交接，规划于 `A3.2`）**：在当前或子 Worktree 新开目标 Agent 标签页接棒，零 LLM 摘要调用、零回溯 MCP 负担。

**交接装配流水线（不调 LLM、不建内置回溯 MCP Server）**：
1. **导出完整只读快照文件**：将源线程全部规范事件导出为只读文本快照 `~/.harn/snapshots/<handoff_id>.md`（不修改原记录）。
2. **确定性预算裁剪近期摘要**（O(1) 扫描最近最多 256 条记录，排除 `reasoning` 思考过程）：
   - **必保优先级 0**：**第 1 条用户消息（原始任务目标，避免长会话丢失初衷）** + 最新一条已送达用户消息 + 最新一条助手回复；
   - **工具/命令证据独立小预算（≤ 4 KB）**：保留关键命令输入、真实退出码与截断输出；
   - **剩余预算（默认总上限 16–32 KB）**：按从新到旧填满其余对话，最后按原始时间正序输出；
   - **安全截断与动态围栏**：超长单条消息按 UTF-8 字符边界安全截断；外层使用 **动态反引号围栏**（取正文最长连续反引号数 `+ 1`），杜绝 Markdown 代码块闭合被截坏。
3. **叠加 Daemon 客观 Git 快照**：由 `harn-vcs` 直接采集真实 `branch`、`head_commit`、`git diff --stat` 与修改文件清单贴入交接块（绝不依赖模型口头汇报改了哪些文件）。
4. **贴入只读快照路径与防跑偏护栏**：
   - 将 `~/.harn/snapshots/<handoff_id>.md` 的绝对路径直接写入首条 Prompt，指引新 Agent 仅在摘要信息不足时使用自身原生读文件工具按需查阅（所有 Coding Agent 原生会读本地文件，省去整套内置回溯 MCP 设施）；
   - 显式声明：*历史记录仅为只读背景数据；若磁盘代码与历史记录冲突，以当前工作区真实文件为准*。
5. **权限强制降级安全铁律**：跨 Agent 交接时，**绝不静默继承 `full-access` / `auto` / `yolo` 或写权限**，新会话一律重置为目标驱动的交互确认模式（Codex 为 `read-only`；ACP 优先调用 `session/set_config_option(Mode)`、回退 `session/set_mode` 切至对应确认模式如 `default`，不硬编码 `"ask"`，详见 [Spike 2](../spikes/spike2-acp-agents.md) 与 [Spike 4](../spikes/spike4-worker-dispatch.md)）。

### 4.3 执行环境、VCS 抽象与进程树清理（`harn-vcs` + 规划中的 `harn-sandbox`）
- **`WorkspaceVcs` Trait 抽象**：
  - 核心方法：`create_workspace`、`create_child_workspace(repo_root, ChildWorktreeSpec)`、`preflight_worktree_create`、`ensure_workspace_root`、`list_worktrees`、`current_branch`、`detect_default_base_ref`、`inspect_dirty`、`diff`、`snapshot_facts`、`remove_workspace`、`delete_local_branch_at_oid`（Checkpoint 回滚按需延后）。
  - **已落地实现 `GitVcs`**：`workspace.create` 始终创建独立 linked worktree（`NewWorktree` 或 `ExistingBranchWorktree`），不建 worktree 的轻任务直接使用 `project.add` 原子创建的 `project_folder` 根工作区；支持基于父 Worktree 派生子 Worktree、daemon 生成自动分支名 `harn-<WorkspaceId 末10位>`（撞名有界重试）、开窗按需只读 `workspace.preflight_create`（不轮询、不落盘能力标志）、锁定 worktree / 子模块与脏目录检查，以及结构化 `WorkingTree` / `AgainstBase` Diff 与懒加载 summary diff。
  - **V1 可选实现 `JjVcs`（`jj-lib` `0.47.1`）**：仅对已启用 `.jj` 或用户显式开启的仓库激活（避免在普通 Git 仓库静默制造 detached HEAD 惊吓与 Hook 兼容坑），解锁 `jj op log` 原子撤销与无冲突卡死的多 Worktree 合并/Stacked Diff；同步在 macOS APFS / Linux Btrfs 启用 `reflink-copy`（`0.1.33`）只读依赖克隆（显式避开高并发写的 `cargo target/`）。
- **进程组回收（已落地）与 Linux `cgroups v2` 内存封顶（按需延后）**：
  - **已落地**：`crates/harn-agent/src/io.rs` 中的 `ProcessGroupChild` 为 Codex 与 ACP 共同提供 Unix `PGID` 级联清扫（`WNOWAIT` 锁定进程组 + 非阻塞 `Drop`），防止停止任务或异常退出残留子孙进程。
  - **规划中的 `harn-sandbox`**：待后续按需启用时，在 Linux 本地与 SSH 远端通过无 root 权限的 **`systemd-run --user --scope -p MemoryMax=<quota> -p TasksMax=<n> --collect`** 为每个工作区进程树套上独立 cgroup scope，避免单工作区 OOM 拖垮宿主机或断 SSH。

### 4.4 SSH 远端静态 `harnd` 自动下发与隧道（VS Code Remote SSH 模式 · 规划中，尚未实现）
MVP 零公网端口、零外部 Relay 依赖，直接复用用户本机 `~/.ssh/config` 与 SSH Agent：

```mermaid
sequenceDiagram
    participant UI as GPUI Desktop (Local)
    participant SSH as Local ssh (ControlMaster)
    participant HOST as Remote Linux Host
    participant HARND as Remote harnd (glibc 2.28+ Single Binary)

    UI->>SSH: Read ~/.ssh/config & open multiplexed connection
    SSH->>HOST: Probe uname -m & ~/.harn/bin/harnd-<ver>-<arch> SHA-256
    alt Binary missing or hash mismatch
        UI->>HOST: Stream prebuilt static harnd via ssh stdin & chmod +x
    end
    SSH->>HARND: Start or attach daemon on ~/.harn/run/harnd.sock
    SSH->>UI: Forward remote Unix socket to local temp socket (-L)
    UI->>HARND: Typed RPC (Chat / Diff / Annotations / Catalog & FocusCounts)
    opt User opens Preview for remote port P
        SSH->>UI: On-demand local port forward for harnd reverse-proxy
    end
```

### 4.5 多账号账本（已落地）与规划中的轻量反代预览 / 附属 Shell
- **`harn-ledger`（已落地，与通信协议解耦的账本层）**：
  - `AccountHomes` 负责私有 `0700` 隔离账号目录制备与 symlink/TOCTOU 防护，配合 `harn-agent` 的 `IsolatedLaunchSpec` 支持同一 Agent 多账号免登出切换；
  - `QuotaTracker`（含提升至 `harn-protocol` 的 `QuotaAvailability` SSOT）与 `UsageLedger` 采集各账号配额、限流状态与跨驱动 Token/估算成本，驱动侧栏左下角配额 HUD 与设置页展示。
- **`harn-preview`（规划于 `A3.3`）**：
  - 在 `harnd` 侧运行轻量本地 HTTP 反向代理（远端 SSH 经隧道映射到本地），响应头自动剥离 `X-Frame-Options` 与 `CSP frame-ancestors`，并在 `text/html` 响应尾注入极薄 DOM Picker 脚本；
  - Web 计划通过 `<iframe>` 与 `postMessage` 接收点选的元素信息。桌面端单独验证按需 WebView、独立窗口与系统浏览器方案。点选结果按外部输入校验，预览页面不能直接调用工作台 RPC。
- **`harn-shell`（规划于 `A3.1`）**：
  - 基于 `portable-pty`（`0.9.0`）的独立普通人类 Shell 面板，按工作区目录启动，与任何 Agent 状态机完全零耦合。

### 4.6 客户端定位与交互骨架

- **Desktop** 选用 GPUI + GPUI Kit，定位为原生主力工作台。开发时通过 `harn-client` 直连 Unix Socket，复用已有协议与后台运行时。
- **Web** 长期保留 React 工作台，后续面向跨设备查看与移动审批。当前仅提供本机接入，`harnd` 回环 WebSocket 默认关闭，需 `--ws-listen` 或 `HARN_WS_LISTEN` 开启。Vite 将 `/ws` 代理至该端点，`harnd` 无 HTTP API。
- **CLI** 长期保留轻量自动化和诊断入口。客户端无需逐项复制彼此的交互功能。

现有 Web 工作台的布局采用 **空间优先 + 键盘聚焦**：
- **注意力跳转（无顶部 Focus Bar 导航栏）**：保留后端 `FocusCounts` 统计与侧栏工作区聚合状态点，不设冗余的顶部 Focus Bar；用户通过 **`Mod+J` / `Mod+[`** 在待审批/出错/已完成线程间循环跳转与原位返回，或通过 **`Mod+K`（Search & Jump）** 置顶检索待处理线程，绝不打乱左侧空间顺序。
- **左侧空间侧栏（Spatial Sidebar）**：按 `Environment → Project → Workspace → Thread`（支持 `parent_workspace_id` 树形缩进、Workspace 级线程展开/折叠、子 Worker 缩排以及直接点选跨工作区切换与右键/`⋯` 删除线程）固定排布，保住空间肌肉记忆；左下角常驻多账号配额 HUD 与 Settings 入口。
- **主工作区（Workspace Stage）**：
  - 顶部 `1:N` Thread 标签栏（支持多 Agent 与 1 层子 Worker 缩排、标签右键 / Thread actions / `Mod+K` 中的空闲线程删除 `Delete thread...`、Diff 面板开关与后续 Hand Off 入口）；右侧边缘 `TurnTickRail` 提供 Turn 跳转；
  - 双视图协同：**结构化 Chat 流**（Turn 文档流、`WorkRail` 轨迹、内联审批与底部追问坞 `QuestionDock`、`Edited N file(s)` 本轮改动卡、`Queue next` 持久化排队、`Mod+F` 会话内检索）+ **右侧多实例 Side Panes / Inspector 面板**（`Changes / Diff` 审阅的 `Working tree` / `Against base`、双侧行级/范围批注与批量发回任意 Thread 含双向精确跳转，以及 `LauncherPane` 与后续接真的附属 Shell / 反代预览面板）。

---

## 5. Cargo Workspace 工程组织与依赖基线

[当前 Workspace](../../Cargo.toml) 有 9 个 Rust 成员（已包含 `crates/harn-client` 与 `apps/desktop` 即 `harn-desktop`），另有独立的 `apps/web`（不计其他规划模块）。单独构建 CLI 和 daemon 不引入图形依赖。方括号表示未来按需新增的 crate。

```text
harn/
├── Cargo.toml                     # Workspace root (edition = "2024")
├── crates/
│   ├── harn-protocol/             # 唯一协议真相源 (SSOT)：Typed RPC 契约、强类型 EventPayload、opt-in framing 与 ts-rs 导出
│   ├── harn-store/                # 嵌入式纯 Rust Turso 存储 (turso 0.8.4) + 0001_init.sql + 独立写线程 Actor (WAL NORMAL / group-commit)
│   ├── harn-vcs/                  # WorkspaceVcs Trait + GitVcs (worktree / branch / diff) [V1: JjVcs]
│   ├── harn-ledger/               # AccountHomes 私有隔离目录 + QuotaTracker + UsageLedger
│   ├── harn-agent/                # AgentDriver Trait + 原生 Codex + 共享 ACP v1 (Agy/Qwen/Cursor) + PGID 回收与隔离启动
│   ├── harn-daemon/               # 常驻守护进程 harnd（Unix Socket + 可选回环 WS + runtime/{turn,workers,stream_hub}/workspace/annotations/mcp_bridge）
│   ├── harn-cli/                  # 机器可读 CLI `harn`（status / project / ws / provider / thread / worker，支持 --json）
│   ├── harn-client/               # D1 已接入：Desktop 复用中，D2.3 切换 CLI 的共享 Rust RPC 客户端库
│   ├── [harn-shell/]              # 规划中 (A3.1)：独立解耦的附属人类 Shell (portable-pty)
│   ├── [harn-preview/]            # 规划中 (A3.3)：本地 HTTP 反代 + 注入式 DOM Picker (Design Mode)
│   └── [harn-sandbox/]            # 规划中 (按需延后)：Linux cgroups v2 (systemd-run --user --scope)
└── apps/
    ├── web/                       # React 19 + TypeScript + Vite 工作台（纯 TS 外部 Store + Catalog 同步）
    └── desktop/                   # 原生桌面应用 harn-desktop（GPUI + GPUI Kit；已完成 D0 窗口/IME/流式/50k Diff 与 D1 本地 harnd 状态页接入）
```

### 核心依赖核验清单

| 模块 | Crate | 核验版本 | 阶段 | 用途 |
| :--- | :--- | :--- | :--- | :--- |
| 持久化 | `turso` | `0.8.4`（`default-features = false, features = ["pure-rust-crypto"]`） | 已接入 | 嵌入式 SQLite 兼容数据库（运行期零 `libsqlite3.so`、原生异步；构建期需 `clang`/`libclang`） |
| ACP 协议底座 | `agent-client-protocol` | `5.6.1`（Edition 2024） | 已接入 | 共享 ACP v1 stdio 传输与会话客户端 |
| ACP 协议类型 | `agent-client-protocol-schema` | `1.22.0` | 已接入 | ACP Wire Schema |
| 原生桌面 | `gpui` / `gpui_platform` / `gpui-kit` | `0.3.0` / `0.3.0` / `1.0.0` | 已接入 Workspace（Linux/macOS CI 已开启） | 原生桌面窗口、虚拟列表、Markdown 渲染与三栏交互（不污染 CLI/daemon 依赖） |
| 附属人类终端 | `portable-pty` | `0.9.0` | Phase 0 后续 | 独立人类辅助 Shell（`harn-shell`） |
| P2P 远控与 RPC | `iroh` / `irpc` | `1.6.0` / `1.0.0` | V1 | QUIC P2P E2EE 与类型化远程 RPC |
| 高阶 VCS 后端 | `jj-lib` / `reflink-copy` | `0.47.1` / `0.1.33` | V1 | `JjVcs` 原子撤销与 APFS/Btrfs CoW 克隆 |

---

## 6. 分阶段演进路线图与验收标准

### Phase 0 — MVP（跑通日常高频自用与多 Agent 协作闭环）
- **已完成交付（截至 2026-12-20）**：
  1. `harn-protocol`（强类型 `EventPayload`、`StreamDelta`/`StreamSnapshotItem`、`QuotaAvailability`、`ts-rs` 自动导出）+ `harn-store`（嵌入式 Turso 独立写线程、`WAL + NORMAL`、group-commit 与热查询缓存）+ `harnd`（Unix Socket + 可选回环 WS 并发 RPC、Catalog 快照/增量同步、`StreamHub` 实时流与持久化里程碑解耦、commit-first 原子回合收敛）+ `harn --json` CLI。
  2. `harn-agent` 四个一等 `DriverKind`（原生 **Codex** 四档显式权限 + 共享 ACP v1 **Antigravity / Qwen Code / Cursor Agent**，含 Agy ACP `A5` `AcpDialect` / drift 诊断 / `elicitation.form` / 中断后重启）、`harn-ledger` 多账号隔离与配额/限流追踪、共享 Unix PGID 进程组回收。
  3. `GitVcs` 与工作区/线程生命周期（`5b70bd3` / `87ab4e3`：`project_folder` 根工作区、linked worktree 创建与 `workspace.preflight_create`、移除快照校验 `-32013`、锁定 worktree 与子模块检查、独立 `thread.delete` / `harn thread rm|delete|remove` / `DeleteThreadModal` 与跨端清理）以及双侧行级/范围批注持久化、重锚定与批量发送。
  4. 跨 Agent 异步 Worker 派发 Slice 1（`W1`，同工作区并行评审与多轮复审，`harnd mcp-worker-bridge`、单事务派发与唤醒仲裁、Web Worker 卡片/线程分组/控制条）与 Slice 2（`W2`，`5461f54` / `9b44df8`：混合批次与幂等派发、`new_child` 隔离 worktree 开发、有界终端变更摘要与 `harn worker list|dispatch|status|cancel` CLI）。
  5. `apps/web` 工作台（纯 TS 外部 Store、空间侧栏、`Mod+J/K` 注意力跳转、`1:N` 对话舞台、`ReadingViewport` 实时流叠加隔离与自适应单时钟 Markdown 揭示（`350ms` 窗口 / `60ms` 基线步进，约 `17Hz`）、可折叠 `WorkRail`、`Edited N file(s)` 本轮改动卡、`TurnTickRail`、底部停靠 `QuestionDock` 追问坞、`Queue next` 持久化排队、`Mod+F` 检索、独立 `Settings → Workers` 页、多实例右侧 Side Panes / `LauncherPane` 与 Diff 审阅双向跳转），并完成全栈领域重构 Tier 1/2 与 Rust 模块/测试结构收口。
- **下一阶段**：
  - 客户端从 [D0 原生交互验证](harn-roadmap-and-agents-guide.md#track-d) 开始。D1–D6 逐步交付共享通信、工作台、会话、审阅与桌面打包。
- **后续 Phase 0 收口**：
  - 确定性 Tab Hand Off（`A3.2`）、附属人类 Shell（`A3.1`）、轻量反代预览与元素点选（`A3.3`）、SSH 远端静态 `harnd` 自动下发与重连（`A4` / `B5`），以及按需启用的 Linux `cgroups v2` 内存封顶与轻量 Checkpoint。
- **验收标准**：本地/SSH 远端各并行 5 个活跃 Worktree 时，`harnd` 自身常驻内存 < 50 MB；SSH 远端与本地功能一致；启用 cgroup 封顶后单工作区 OOM 不影响 SSH 连接与其他工作区。

### Phase 1 — V1（释放 Meta-Harness 高阶拓扑与跨设备能力）
- **顶层执行拓扑**：
  - **多层 Worker 树治理（深度 ≥ 2）**：在同构数据模型基础上补齐整树预算护栏、递归级联取消与多层审批面包屑；
  - **人机共编确定性 DAG 调度器**（AI 产草案 → 人类审改与设断点 → `harnd` 拓扑推进、支持单节点换模型重跑、遇 Git 冲突一键指派 Agent 解冲突）；
  - **同线程原地切 Agent**（基于已预留的 `threads.provider_session_id` 解耦入口按需补齐）与更多原生驱动（如按需接入原生 Claude Code）。
- **跨设备与高阶运行时**：
  - `iroh`（`1.6.0`）+ `irpc`（`1.0.0`）P2P E2EE 组网与自托管 Relay。优先评估响应式 Web 的远程查看与移动审批，原生移动端暂缓；
  - `JjVcs`（`jj workspace`）高阶可选后端 + APFS/Btrfs CoW Reflink；
  - Agent 自动休眠（Hibernation）+ 按需懒加载 Headless Chromium CDP Sidecar（覆盖反代 iframe 无法处理的复杂鉴权/录屏场景）+ 对外 OAuth MCP Server。

### Phase 2 — V2（生态扩展）
- 持久化定时 Workflows、Slack / Linear / GitHub Bots（纯 Markdown `SOUL.md` / `MEMORY.md` 记忆）。
- 显式授权门控的插件系统、Windows/WSL 一等公民适配。

---

## 7. 关键工程风险与应对策略

| 风险点 | 具体影响 | 工程应对策略 |
| :--- | :--- | :--- |
| **Turso Pre-1.0 边缘兼容风险** | `turso` 当前处于 `0.8.4`（0.x 阶段），复杂 SQL 或实验性 MVCC 存在边缘 Bug 风险 | 将全部存储逻辑封装在 `harn-store` Trait 后、MVP 仅使用标准 SQLite 兼容 DDL/DML（利用 Turso 兼容 SQLite 文件格式的保证，随时可零业务改动回退），原始非 UTF-8 命令输出提前做 lossy 清洗或存 `BLOB` |
| **Codex 私有协议变动** | 上游 CLI 更新可能改变 `codex app-server` JSON-RPC 字段格式 | 将所有协议细节严格封闭在 `harn-agent` 独立驱动内，建立 **真实流量 Replay Fixture 回归测试套件**，上游更新第一时间跑通回放；必要时可临时回落到官方 `codex-acp` 适配器 |
| **SSH 远端多架构分发** | 远端 Linux 存在 `x86_64` / `aarch64` 与不同 glibc 版本差异 | CI 在低版本 glibc 基线环境（如 `glibc 2.28` / `2.31` 容器或 `cargo-zigbuild`）产出 `x86_64/aarch64-unknown-linux-gnu` 单文件 `harnd`（零 `libsqlite3.so` 依赖），下发前做 SHA-256 校验，覆盖绝大多数主流 Linux 发行版；后续若有 Alpine 需求再增补 `musl + mimalloc` 产物 |
| **原生交互与平台差异** | 流式排版可能影响滚动和选区，输入法选词可能误发消息 | 在 D0 使用真实窗口验证中文输入、长会话和大 Diff。Preview 接入时单独验证焦点、裁剪与弹层 |
| **反代 iframe 对复杂前后端鉴权的局限** | 强依赖 `SameSite=Strict` Cookie、Service Worker 或多层跨域重定向的站点在 iframe 中可能受限 | MVP 明确服务于本地/远端 Dev Server 80% 高频场景，同时提供“在系统浏览器打开”逃生按钮；剩余 20% 复杂场景由 V1 按需 Headless Chromium CDP Sidecar 补齐 |
