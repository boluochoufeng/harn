# Harn 架构设计文档（Architecture Design Document）

> **项目名称**：**Harn**（CLI：`harn`｜常驻守护进程：`harnd`｜数据目录：`~/.harn/`）
> **版本**：v1.0（设计冻结基线 · 2026-12-03）
> **开源与隐私宪章**：MIT / Apache-2.0 开源 · 纯 BYO 订阅 · **架构级零默认出站遥测** · 零商业云绑定

---

## 1. 产品定位与核心架构哲学

### 1.1 Meta-Harness 架构哲学
传统 Coding Agent（Claude Code、Codex、OpenCode、Gemini CLI 等）是以**单次 LLM 推理**为执行原语的 **Harness**。**Harn** 将抽象再抬升一层，构建运行在各家 Coding Agent 之上的 **Meta-Harness（外化的确定性运行时）**：

> **把各家 Coding Agent 视为可热插拔的异构执行单元（Compute Units），将原本耦合在单 Agent 内部的上下文、执行环境、控制面与编排能力外化到单文件静态 Rust 守护进程 `harnd` 中。**

这一哲学沉淀为 **4 根正交底座支柱**：
1. **异构算力抽象（Compute Units）**：通过统一的 `AgentDriver` Trait（原生 Codex Rust 驱动 + 通用 ACP 驱动；V1 按需扩展原生 Claude Code），按账号实例隔离并统一驱动异构 Agent。
2. **外化状态与上下文（Externalized State）**：规范事件流、行级 Diff 批注、只读会话快照与共享产物均归 `harnd` 内嵌的 **Turso（纯 Rust SQLite 兼容数据库）** 与文件系统持有，不锁死在任何一家 Agent 的上下文窗口内。
3. **外化执行环境与隔离（Externalized Runtime）**：Worktree（含父子谱系）、VCS 抽象（`WorkspaceVcs`）、Linux `cgroups v2` 进程树内存封顶、SSH 远端静态 `harnd` 自动下发、轻量反代预览环境全部由外层统一供给与回收。
4. **外化确定性控制面（Deterministic Control Plane）**：把**必须确定**的事情交给 Rust——诚实权限拦截、多账号凭据隔离与额度账本、确定性交接快照采集、人类审阅断点与资源回收。

在此 4 根底座之上，所有协作模式统一退化为**顶层可插拔执行拓扑（Execution Topologies）**：
- **单节点**：普通单线程结构化 Chat；
- **同工作区并行**：`1 Worktree : N Threads`（同一工作目录多标签协作，如 Claude 写码 + Codex 审阅）；
- **1 层轻量父子（V1）**：跨模型父子 Worker（严格禁止递归嵌套）；
- **人机共编 DAG（V1）**：AI 生成任务图草案 → 人类审改与设断点 → `harnd` 按拓扑序确定性调度，支持单节点换模型重跑。

### 1.2 明确非目标（Explicit Anti-Goals）
为保持轻量与高可维护性，以下能力**明确排除**（或锁定在低优先级）：
- **不做 Electron / Node.js 后端**：消除常驻高内存税与多运行时维护成本。
- **不做 Chat ⇄ PTY 双向切换**：不逆向各家私有 JSONL/SQLite Transcript，不做单写者进程租约锁，不做 `OSC 7501` 终端状态猜测；仅保留完全解耦的附属人类 Shell 面板。
- **不做交互式 TUI 客户端**：纯结构化 Chat 的核心体验在富交互 GUI（Diff 行级批注、预览元素点选、折叠卡片），命令行只提供机器可读的 `harn --json`。
- **不做内嵌代码编辑器（Monaco）**：手改代码一键外跳用户习惯的 `$EDITOR`（Zed / VS Code / Neovim）。
- **不做自动验证门（Verification Gate）**：不猜项目测试命令、不搞后台自动重试循环。
- **不做邮件式侧栏规则**：不引入复杂的 `Working 折叠 / Settle / Snooze / Auto-settle` 自动重排，保住空间位置记忆。
- **不做无监督黑盒自主 Meta-Loop**：Harn 是**人类掌舵的外骨骼**，关键节点推进与跨分支合并始终由人掌控。
- **MVP 暂不做同线程原地切 Agent**：状态机复杂、收益可由 `1:N` 多标签 + 一键 **Tab Hand Off** 覆盖，仅在数据模型预留无痛扩展入口（留待 V1/V2）。

---

## 2. 系统总体分层架构

```mermaid
flowchart TB
    subgraph CLIENTS["Thin Clients (Stateless Projections)"]
        C1["Desktop App (Tauri v2 + Shared React/TS UI)"]
        C2["Machine CLI (harn --json)"]
        C3["V1 Clients (Web / iOS & Android Approval App)"]
    end

    subgraph TRANSPORT["Location-Transparent Typed RPC"]
        T1["Local: Unix Domain Socket"]
        T2["Remote Linux MVP: ~/.ssh/config -> Static harnd -> SSH Forwarded Socket"]
        T3["V1 Remote: iroh 1.6 QUIC P2P + Self-Hostable iroh-relay"]
    end

    subgraph DAEMON["Authoritative Rust Meta-Harness Daemon (harnd)"]
        direction TB
        TOP["Execution Topologies (MVP: Single / 1:N / Tab Hand Off | V1: 1-Level Workers / Human-Steered DAG)"]

        subgraph PILLARS["Four Orthogonal Pillars"]
            P1["1. Compute Units (harn-agent): Native Codex (app-server) + ACP 5.6.1 (V1: Claude)"]
            P2["2. Externalized State (harn-store): Embedded Turso 0.8.4 Event Log + Disk Snapshot Handoff + Artifacts"]
            P3["3. Externalized Runtime (harn-vcs / sandbox / preview / shell): GitVcs (V1 JjVcs) + Linux cgroups v2 + Reverse-Proxy DOM Picker + Aux Shell"]
            P4["4. Deterministic Control (harn-ledger): Honest Permissions + Multi-Account Isolation + Quota & Token HUD"]
        end

        TOP --> P1 & P2 & P3 & P4
    end

    C1 & C2 --> T1 --> DAEMON
    C1 --> T2 --> DAEMON
    C3 -.-> T3 -.-> DAEMON
```

**核心设计原则**：
- **客户端完全无状态**：桌面 UI 崩溃、重启或 SSH 断线重连绝不中断远端或本地的 Agent 执行。
- **本地与 SSH 远端 100% 同权**：远端 Linux 运行与本地完全相同的静态单二进制 `harnd`，所有结构化 Chat、Diff 批注、反代预览与 `cgroups v2` 均在远端原生执行，零功能降级。
- **双层 Harness 分层共存**：尊重用户磁盘上原有的 `.claude` / `.codex` / `CLAUDE.md` / `AGENTS.md` / 原生 MCP 配置绝不篡改；`harnd` 仅在启动会话时叠加公共层（共享 MCP、账号凭据隔离目录、项目级补充指令）。

---

## 3. 核心领域模型与 Turso 存储设计

权威状态全部存储于 `harnd` 所在主机的 `~/.harn/state.db`，采用纯 Rust 嵌入式数据库 **Turso（`turso` `0.8.4`，配置 `default-features = false, features = ["pure-rust-crypto"]`，兼容 SQLite `3.50.4` 文件格式与 SQL 方言）**。核心收益：**运行期零外部 `libsqlite3.so` 动态库依赖**（配合低版本 glibc 基线即可产出跨发行版即拷即跑的单文件 `harnd`；构建期仍需 `clang`/`libclang` 支持 `turso_core` 的 `bindgen`/`simsimd`）、原生异步 API 贴合 Tokio、可选行级并发写（MVCC `BEGIN CONCURRENT`），且保持标准 SQLite 文件格式兼容。模型预先埋入父子谱系与解耦的外键，保证从 MVP 演进至 V1 Worker/DAG 与同线程切 Agent 零表结构重构。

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
        text vcs_kind "git_worktree | git_branch | jj_workspace"
        text path
        text branch_or_change
        integer preview_port
    }
    PROVIDER_INSTANCE {
        text id PK
        text driver_kind "codex | acp"
        text label
        text isolated_home_dir
        text quota_snapshot_json
    }
    THREAD {
        text id PK
        text workspace_id FK
        text parent_thread_id FK "nullable, worker lineage"
        text provider_instance_id FK
        text model_id
        text provider_session_id "scoped ref, decoupled for future in-place switch"
        text status "idle | running | needs_decision | ready | error"
    }
    EVENT {
        integer seq PK
        text thread_id FK
        text kind "user_msg | assistant_msg | tool | approval | error | handoff"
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
        text status "open | sent | resolved"
    }
    ARTIFACT {
        text id PK
        text thread_id FK
        text title
        text file_path
    }
```

**关键数据不变量与 Turso 工程约束**：
1. **App ID 为主，Provider Session ID 为外键**：`threads.id` 是系统内唯一主键，`provider_session_id` 仅是作用域引用；未来若启用“同线程原地切换 Agent”，只需替换 `provider_instance_id` / `provider_session_id` 并写入一条 `handoff` 事件，无需改动表结构。
2. **语义状态机严分两类结束**：协议 Turn 结束时必须区分 **`needs_decision`**（存在待答澄清提问或待批权限卡片 → 弹入顶部聚焦栏，绝不触发下游交接）与 **`ready`**（无阻塞正常完成 → 通知审阅或供下游交接）。
3. **单进程独占所有权（契合 Turso `COMPAT.md` 边界）**：Turso 不支持与原生 SQLite 在多进程间混合同时读写同一文件；Harn 架构中仅由唯一的 `harnd` 守护进程独占打开 `~/.harn/state.db`，`harn` CLI 与桌面端一律经 RPC 访问。
4. **严格 UTF-8 与标准 SQL 子集**：Turso 文本列强制合法 UTF-8，原始命令输出在落盘 `TEXT` 前统一清洗（或二进制内容存 `BLOB`）；MVP 坚持标准 SQLite 兼容 SQL 并将访问收敛在 `harn-store` Trait 后，保留按需零改动切换回 SQLite 的退路。

---

## 4. 核心子系统工程设计

### 4.1 异构计算单元层（`harn-agent`）
定义统一的异步 Trait `AgentDriver`：
- **能力声明（`DriverCapabilities`）**：显式声明支持的原生权限模式列表、是否支持 Plan Mode、是否支持思考流、是否支持用量上报。上层 UI 与编排**只读能力标志，绝不硬编码 Provider 名称**。
- **诚实权限铁律**：仅暴露该 Provider 原生强制执行的权限模式（Codex 采用四档模式：默认 `own` 透传用户 `~/.codex/config.toml` 并诚实回读生效策略，显式档位按 `approvalPolicy × sandbox × approvalsReviewer` 映射为 `ask` / `auto` / `full-access`；ACP 由 `session/new` 返回的 `modes` / `config_options` 动态发现），**绝不靠自动回复“同意”去伪造缺失权限模式**；未识别模式自动降级为目标驱动的交互确认模式（Codex 为 `ask`，ACP 经 `session/set_mode` 切至交互确认模式如 `default`），且每张审批卡片必须允许拒绝。
- **两类 MVP 内置驱动**（原生 Claude Code 驱动暂延后至 V1）：
  1. **原生 Codex 驱动**：Rust 直接拉起 `codex app-server`，经 stdio JSON-RPC 双向通信，原生支持结构化会话与额度信息；通过 `CODEX_HOME` 实现多账号隔离。
  2. **通用 ACP 驱动**：基于官方 Rust SDK `agent-client-protocol`（`5.6.1`，Edition 2024）与 `agent-client-protocol-conductor` / `agent-client-protocol-rmcp`，标准接入 ACP Registry（46+ 个 Agent，含原生 ACP 的 Gemini CLI、OpenCode、Cursor CLI 等），严守 ACP 规范不做脆弱的厂商特判。

### 4.2 确定性交接引擎（零内置 MCP 负担）
MVP 聚焦 **一键 Tab Hand Off（在当前或子 Worktree 新开目标 Agent 标签页接棒）**，同一核心构造器在 V1 直接复用于父子 Worker 与 DAG 节点交棒（仅替换外层第三人称 Prompt 模板，避免下游节点“精神分裂”把上游对话当成自己的续写）。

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
5. **权限强制降级安全铁律**：跨 Agent 交接时，**绝不静默继承 `full-access` / `auto` / `yolo`（或未知用户配置的 `own`）权限**，新会话一律重置为目标驱动的交互确认模式（Codex 为 `ask`；ACP 显式调用 `session/set_mode` 切至对应确认模式如 `default`，不硬编码 `"ask"`，详见 [Spike 2](../spikes/spike2-acp-agents.md)）。

### 4.3 执行环境、VCS 抽象与进程树硬隔离（`harn-vcs` + `harn-sandbox`）
- **`WorkspaceVcs` Trait 抽象**：
  - 核心方法：`create_workspace`、`create_child_workspace(parent_ref)`、`status_and_diff`、`snapshot_facts`、`create_checkpoint`、`restore_checkpoint`、`remove_workspace`。
  - **MVP 实现 `GitVcs`**：支持新建 `git worktree`、支持直接使用现有分支（轻任务不强建 worktree）、支持基于父 Worktree 当前分支/Commit 手动派生子 Worktree、提供基于轻量 Git Tree 快照的 Checkpoint 回滚。
  - **V1 可选实现 `JjVcs`（`jj-lib` `0.47.1`）**：仅对已启用 `.jj` 或用户显式开启的仓库激活（避免在普通 Git 仓库静默制造 detached HEAD 惊吓与 Hook 兼容坑），解锁 `jj op log` 原子撤销与无冲突卡死的多 Worktree 合并/Stacked Diff；同步在 macOS APFS / Linux Btrfs 启用 `reflink-copy`（`0.1.33`）只读依赖克隆（显式避开高并发写的 `cargo target/`）。
- **Linux `cgroups v2` 进程树内存封顶（`harn-sandbox`）**：
  - 在 Linux 本地与 SSH 远端宿主机，通过无 root 权限的 **`systemd-run --user --scope -p MemoryMax=<quota> -p TasksMax=<n> --collect`** 为每个工作区派生的 Agent 进程树套上独立 cgroup scope（若无 systemd user session 则优雅降级为进程组 `PGID` 级联终止）。
  - 保证任一工作区内失控的编译/测试进程树触发 OOM 时仅回收该工作区，绝不拖死 SSH 远端主机；停止任务或清理工作区时原子清扫全部后代进程，杜绝僵尸进程。

### 4.4 SSH 远端静态 `harnd` 自动下发与隧道（VS Code Remote SSH 模式）
MVP 零公网端口、零外部 Relay 依赖，直接复用用户本机 `~/.ssh/config` 与 SSH Agent：

```mermaid
sequenceDiagram
    participant UI as Tauri Desktop (Local)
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
    UI->>HARND: Typed RPC (Chat / Diff / Annotations / Focus Bar)
    opt User opens Preview iframe for remote port P
        SSH->>UI: On-demand local port forward for harnd reverse-proxy
    end
```

### 4.5 轻量反代预览（Design Mode）、多账号账本与附属 Shell
- **`harn-preview`（0 额外 Chromium 内存）**：
  - 在 `harnd` 侧运行轻量本地 HTTP 反向代理（远端 SSH 经隧道映射到本地），响应头自动剥离 `X-Frame-Options` 与 `CSP frame-ancestors`，并在 `text/html` 响应尾注入极薄 DOM Picker 脚本；
  - Tauri WebView 内用标准 `<iframe>` 渲染目标 Dev Server，用户点选任意元素即可抓取 `outerHTML`、关键计算样式、CSS Selector 与可选源码定位属性，一键附入当前 Chat 输入框（通过 `postMessage` 与宿主通信）。
- **`harn-ledger`（与通信协议解耦的账本层）**：
  - 管理多套 `ProviderInstance` 隔离凭据目录，支持 Codex 多账号免登出切换与多组 ACP 实例隔离；
  - 采集各账号订阅额度、窗口重置倒计时与跨驱动 Token/估算成本，以轻量 HUD 常驻状态栏。
- **`harn-shell`**：
  - 基于 `portable-pty`（`0.9.0`）的独立普通人类 Shell 面板，按工作区目录启动，与任何 Agent 状态机完全零耦合。

### 4.6 客户端 UI 与交互骨架（Tauri v2 + `apps/web`）
采用 **空间优先 + 极简聚焦** 布局：
- **顶部轻量聚焦栏（Focus Bar）**：仅显示全局 `Needs Decision`（权限/提问）与 `Ready`（完成待审）计数芯片，点击秒跳对应 Workspace 与 Thread，不打乱左侧顺序。
- **左侧空间侧栏（Spatial Sidebar）**：按 `Environment → Project → Workspace`（支持 `parent_workspace_id` 树形缩进）固定排布，保住空间肌肉记忆；每个工作区仅展示极简状态点与一键派生子 Worktree / 清理入口。
- **主工作区（Workspace Stage）**：
  - 顶部 `1:N` Thread 标签栏（含一键 **Hand Off 到新标签**、账号/额度 HUD、一键外跳 `$EDITOR`、切换附属 Shell）；
  - 双视图协同：**结构化 Chat 流** + **行级/多行 Diff 审阅面板**（支持行号/范围批注锚定，勾选多条一键拼装带行号上下文的修订 Prompt 发回任意 Thread）+ 可选右栏 **反代预览 iframe（Design Mode）**。

---

## 5. Cargo Workspace 工程组织与依赖基线

项目按 **10 个高内聚 Rust Crate + 2 个前端/桌面 App** 组织（Rust 2024 edition，严格单向依赖、零循环引用）：

```text
harn/
├── Cargo.toml                     # Workspace root (edition = "2024")
├── crates/
│   ├── harn-protocol/             # 底层无依赖 & 唯一协议真相源 (SSOT)：Typed RPC 契约 (ts-rs 导出 TS)、Canonical Event、HandoffPacket
│   ├── harn-store/                # 嵌入式纯 Rust Turso 存储 (turso 0.8.4) + 迁移 + 投影查询 + Snapshot/Artifact 文件管理
│   ├── harn-vcs/                  # WorkspaceVcs Trait + MVP GitVcs (worktree / branch / diff / checkpoint) [V1: JjVcs]
│   ├── harn-sandbox/              # Linux cgroups v2 (systemd-run --user --scope) + 跨平台进程树清理
│   ├── harn-ledger/               # ProviderInstance 凭据隔离 + Codex/ACP 配额追踪 + Token 成本账本
│   ├── harn-agent/                # AgentDriver Trait + 原生 Codex (app-server) + ACP (agent-client-protocol 5.6.1) + 确定性 Handoff 装配器
│   ├── harn-preview/              # 本地 HTTP 反代 + 注入式 DOM Picker (Design Mode)
│   ├── harn-shell/                # 独立解耦的附属人类 Shell (portable-pty)
│   ├── harn-daemon/               # 单文件静态常驻二进制 `harnd`（组合上述 crate，提供 Unix Socket RPC）
│   └── harn-cli/                  # 机器可读 CLI `harn`（`--json` 查环境/工作区/线程状态与发消息）
└── apps/
    ├── web/                       # React + TypeScript 共享前端（桌面端与 V1 Web 端共用）
    └── desktop/                   # Tauri v2 极薄桌面壳 + 本地 harnd 托管 + SSH 远端自动下发与隧道管理
```

### 核心依赖核验清单（`crates.io` · 2026-12-03 实测）

| 模块 | Crate | 核验版本 | 阶段 | 用途 |
| :--- | :--- | :--- | :--- | :--- |
| 桌面壳 | `tauri` | `2.13.0`（稳定版） | MVP | 极薄跨平台桌面容器 |
| 持久化 | `turso` | `0.8.4`（`default-features = false, features = ["pure-rust-crypto"]`） | MVP | 嵌入式 SQLite 兼容数据库（运行期零 `libsqlite3.so`、原生异步；构建期需 `clang`/`libclang`） |
| 通用 Agent 协议 | `agent-client-protocol` | `5.6.1`（Edition 2024） | MVP | ACP Client / Proxy / Conductor |
| ACP 协议类型 | `agent-client-protocol-schema` | `1.22.0` | MVP | ACP Wire Schema |
| 附属人类终端 | `portable-pty` | `0.9.0` | MVP | 独立人类辅助 Shell |
| P2P 远控与 RPC | `iroh` / `irpc` | `1.6.0` / `1.0.0` | V1 | QUIC P2P E2EE 与类型化远程 RPC |
| 高阶 VCS 后端 | `jj-lib` / `reflink-copy` | `0.47.1` / `0.1.33` | V1 | `JjVcs` 原子撤销与 APFS/Btrfs CoW 克隆 |

---

## 6. 分阶段演进路线图与验收标准

### Phase 0 — MVP（4–6 周 · 跑通日常高频自用闭环）
- **交付范围**：
  1. `harn-protocol` + `harn-store`（完整表结构含父子谱系与解耦扩展口）+ `harnd` + `harn --json`。
  2. `harn-agent` 跑通 **原生 Codex（`app-server`）** 与 **ACP 通用驱动**；落地分层共存配置、**确定性 Tab Hand Off（摘要 + 磁盘只读快照路径 + 真实 Git 快照 + 权限降级）**、`harn-ledger` 多账号切换与额度 HUD（原生 Claude Code 驱动留至 V1）。
  3. `GitVcs`（worktree / 普通分支 / 手动派生子 Worktree / Diff / 轻量 Checkpoint）+ Linux `cgroups v2` 内存封顶 + 桌面端 **SSH 自动上传并拉起静态 `harnd`**。
  4. Tauri v2 桌面端：空间侧栏 + 顶部 Focus Bar + `1:N` 多标签 Chat + **行级/多行 Diff 批注批量发回** + **轻量反代 iframe Design Mode** + 一键外跳 `$EDITOR` + 附属人类 Shell。
- **验收标准**：本地/SSH 远端各并行 5 个活跃 Worktree 时，`harnd` 自身常驻内存 < 50 MB，整机桌面端远轻于 Electron 竞品；任一远端 Worktree 内存超限触发 cgroup OOM 不影响 SSH 连接与其他工作区；SSH 远端与本地功能 100% 一致。

### Phase 1 — V1（+6–8 周 · 释放 Meta-Harness 上层拓扑与跨设备能力）
- **顶层执行拓扑**：
  - **1 层轻量跨模型父子 Worker**（禁递归、权限单调不增、父停子必停、子成本归集到父任务）；
  - **人机共编确定性 DAG 调度器**（AI 产草案 → 人类审改与设断点 → `harnd` 拓扑推进、支持单节点换模型重跑、遇 Git 冲突一键指派 Agent 解冲突）；
  - **同线程原地切 Agent**（基于已预留的 `threads.provider_session_id` 解耦入口按需补齐）。
- **跨设备与高阶运行时**：
  - `iroh`（`1.6.0`）+ `irpc`（`1.0.0`）P2P E2EE 组网与自托管 Relay + 浏览器 Web 端 + iOS/Android 审批端；
  - `JjVcs`（`jj workspace`）高阶可选后端 + APFS/Btrfs CoW Reflink；
  - Agent 自动休眠（Hibernation）+ 按需懒加载 Headless Chromium CDP Sidecar（覆盖反代 iframe 无法处理的复杂鉴权/录屏场景）+ 对外 OAuth MCP Server。

### Phase 2 — V2（生态扩展）
- 持久化定时 Workflows、Slack / Linear / GitHub Bots（纯 Markdown `SOUL.md` / `MEMORY.md` 记忆）。
- 显式授权门控的插件系统、可选原生 **GPUI** 桌面客户端、Windows/WSL 一等公民适配。

---

## 7. 关键工程风险与应对策略

| 风险点 | 具体影响 | 工程应对策略 |
| :--- | :--- | :--- |
| **Turso Pre-1.0 边缘兼容风险** | `turso` 当前处于 `0.8.4`（0.x 阶段），复杂 SQL 或实验性 MVCC 存在边缘 Bug 风险 | 将全部存储逻辑封装在 `harn-store` Trait 后、MVP 仅使用标准 SQLite 兼容 DDL/DML（利用 Turso 兼容 SQLite 文件格式的保证，随时可零业务改动回退），原始非 UTF-8 命令输出提前做 lossy 清洗或存 `BLOB` |
| **Codex 私有协议变动** | 上游 CLI 更新可能改变 `codex app-server` JSON-RPC 字段格式 | 将所有协议细节严格封闭在 `harn-agent` 独立驱动内，建立 **真实流量 Replay Fixture 回归测试套件**，上游更新第一时间跑通回放；必要时可临时回落到官方 `codex-acp` 适配器 |
| **SSH 远端多架构分发** | 远端 Linux 存在 `x86_64` / `aarch64` 与不同 glibc 版本差异 | CI 在低版本 glibc 基线环境（如 `glibc 2.28` / `2.31` 容器或 `cargo-zigbuild`）产出 `x86_64/aarch64-unknown-linux-gnu` 单文件 `harnd`（零 `libsqlite3.so` 依赖），下发前做 SHA-256 校验，覆盖绝大多数主流 Linux 发行版；后续若有 Alpine 需求再增补 `musl + mimalloc` 产物 |
| **Linux Tauri `WebKitGTK` 渲染怪癖** | 部分 Linux + NVIDIA / Wayland 环境可能触发 DMABUF 空白或闪烁 | 桌面壳内置启动环境检测与 `WEBKIT_DISABLE_DMABUF_RENDERER=1` 故障回退开关；重交互组件做虚拟化渲染 |
| **反代 iframe 对复杂前后端鉴权的局限** | 强依赖 `SameSite=Strict` Cookie、Service Worker 或多层跨域重定向的站点在 iframe 中可能受限 | MVP 明确服务于本地/远端 Dev Server 80% 高频场景，同时提供“在系统浏览器打开”逃生按钮；剩余 20% 复杂场景由 V1 按需 Headless Chromium CDP Sidecar 补齐 |
