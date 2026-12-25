# Harn

[English](README.md) · [简体中文](README.zh-CN.md)

**一个本地优先的多 Coding Agent 协作工作台：让不同的编程助手在同一个代码库中协同完成任务——由你掌舵、不绑定单一厂商、本地隐私零遥测。**

> **预发布版** · GPUI 原生桌面端、Web 工作台与 `harn` CLI 共用本机的 `harnd` 守护进程。Apple Silicon Mac 可使用试用包，macOS 和 Linux 均可从源码构建桌面端。详见[多客户端架构](docs/design/harn-client-architecture.md)。

---

## 为什么做 Harn？

- **没有哪一个 Coding Agent 在所有场景下都最强。** 很多时候，你希望让一个 Agent 负责实现功能、另一个 Agent 做代码审阅或排查边界，甚至开多个线程对比不同方案——但各家 CLI 各自为战，上下文、审批和工作流全被锁死在单一工具里。
- **真实开发往往需要多任务并行。** 多个任务挤在同一个目录容易串分支、改冲突；终端标签页开多之后，待审批和已完成的任务很容易被淹没。
- **让不同 Agent 协同，但始终由你掌舵。** Harn 把不同厂商的 Coding Agent 作为可插拔的协作角色放在同一套 Git worktree、审阅反馈与权限控制之上，本地运行、无商业云绑定、默认零遥测。

## 当前已可用功能

### 使用 GPUI 原生桌面工作台
- 桌面端自动连接或启动本机的 `harnd`。首次使用时，Onboarding 会查找已安装的 Agent CLI，引导你配置账号。
- 在整个工作台上方居中的 **Settings** 弹窗切换 **Providers、Workers、General、Daemon**，点击 **Quota HUD** 查看各账号上报的配额与限流详情。
- 在 **Diff** 中审阅完整改动并添加批注。可以从工作区或命令面板启动外部编辑器，也可以从 Diff 打开文件并定位到指定行（需编辑器支持）。macOS 支持原生菜单和点击程序坞图标重开窗口。

### 让不同 Coding Agent 在同一代码库中协作
- 当前已支持 **Codex**（原生 `codex app-server`）以及基于共享 ACP v1 驱动的 **Antigravity**（`agy`）、**Qwen Code**（`qwen`）和 **Cursor Agent**（`cursor-agent`），架构上持续面向更多编程 Agent 扩展。
- 支持在同一个 Git worktree 下开启多个独立对话标签页（`1:N`），可以混合使用不同 Agent 协同推进——例如一个线程负责写代码，另一个线程换别的 Agent 审阅或补充修改。
- 支持派发多个 Worker 在同一 worktree 中并行审阅，或在各自派生的子 worktree 中隔离开发并回报有界变更摘要（保留分支供人工审阅），结果汇总后可自动唤醒主线程。
- 通过统一的 Diff 审阅视图（`Working tree` 与 `Against base`）查看改动，支持在旧/新代码侧划行批注，并把审阅意见一键批量发给**任意** Agent 线程（包括交给另一个 Agent 处理），且支持批注、补丁与 Diff 行之间的双向精确跳转。

### 基于 Git Worktree 干净地并行推进多任务
- 在侧栏按仓库管理多个 Git worktree（支持从已有 worktree 派生子 worktree），创建/删除前自动检查脏工作区与分支占用冲突。
- 通过 `Ctrl+J` / `Cmd+J` 循环跳转到待审批、已完成或出错的会话（`Ctrl+[` / `Cmd+[` 返回原位置），或使用 `Ctrl+K` / `Cmd+K`（Search & Jump）置顶检索待处理线程，同时保持侧栏空间结构稳定不乱跳。

### 透明可控的权限边界与执行过程
- 按各 Agent 自身支持的权限模式显式选择交互策略（例如 Codex 提供只读 `Read-only` / 工作区可写 `Workspace write` / 自动审查 `Approve for me` / 完全访问 `Full access` 四档，Antigravity / Qwen Code / Cursor Agent 按自身声明的权限模式透出），并支持按线程选择模型与思考强度。
- 支持为同一 Agent 配置多个凭据隔离账号（沿用本机默认登录或 Harn 托管隔离目录），查看 Agent 上报的账号配额与限流状态，在 **Settings → Workers** 按账号控制是否允许作为 Worker 派发（附按驱动分组的只读/隔离写入保护说明），并在支持的 Agent（如 Antigravity）中配置账号级附加系统指令。
- 内联处理命令/改文件审批，并通过底部停靠的追问坞完成结构化问答（支持分步/列表视图与输入校验），并在 Agent 上报自动审查结果时展示审查来源与可展开的理由。
- 实时流式展示回复与可折叠的执行详情（思考摘要、命令输出、网页搜索、MCP/动态工具调用、子 Agent 活动、上下文压缩及每轮计划清单）；支持在运行中 `Queue next` 排队后续指令（由本地守护进程持久化）、查看已上报的线程 Token 与上下文用量，以及 `Ctrl+F` / `Cmd+F` 会话内检索。

### 本地优先且可脚本化
- 守护进程将共享数据保存在本机 `~/.harn/`，桌面偏好设置单独保存在系统配置目录中，默认不外发遥测。
- 提供 `harn` CLI（`status`、`project`、`ws`、`provider`、`thread`、`worker`），支持 `--json` 输出，便于脚本自动化。

---

## 快速上手

### 1. Apple Silicon Mac 原生桌面试用包

需要 **macOS 14 及以上版本**、**Git 2.36 及以上版本**，并在 `PATH` 中安装至少一个本地 Agent CLI（`codex`、`agy`、`qwen` 或 `cursor-agent`）。试用包**无需 Rust、Node.js 或 Web 服务器**。

1. 试用包发布后，下载并解压 `Harn-<version>-macos-arm64.zip`。可直接打开 `Harn.app`，也可将它拖到 `/Applications`。独立的 `harn` CLI 与应用位于同一目录。
2. 本地试用包采用临时签名（ad-hoc），未经 Apple 公证。如果 Gatekeeper 拦截下载的应用，请先确认来源可信，再尝试**右键 → 打开**。确认可信后，也可在应用所在目录运行 `xattr -dr com.apple.quarantine Harn.app`。
3. 首次启动时，Harn 会自动启动内置的 `harnd`。Onboarding 会查找已安装的 Agent CLI，引导你配置账号并登录。添加本地项目与配置账号的顺序不限。

**Cmd+W** 关闭窗口，点击程序坞中的 Harn 图标即可重开。**Cmd+Q** 退出桌面界面。两种操作都会让守护进程和进行中的任务继续运行。空闲时可通过 **Settings → Daemon → Stop Local Daemon** 停止守护进程，也可运行 `harn daemon stop`（在解压目录中运行 `./harn daemon stop`）。

如需本地打包，请安装支持 Edition 2024 的 Rust 工具链和 Xcode 命令行工具。在仓库根目录运行以下命令。校验命令默认检查 `dist/macos/` 下与工作区版本和本机架构匹配的压缩包，也可指定 ZIP 文件或打包目录的路径。

```bash
cargo xtask package-macos
cargo xtask verify-macos
```

打包时默认使用临时签名。如需通过 Developer ID 分发，可将 `SIGN_IDENTITY` 设为 Developer ID Application 签名身份，将 `NOTARY_PROFILE` 设为已配置的 notarytool 钥匙串配置名称，以提交公证并将票据附加到应用。本地校验通过并不代表已获得 Apple 公证。

### 2. 从源码运行原生桌面端（macOS 和 Linux）

请安装支持 Edition 2024 的 Rust 工具链，并按上文准备 Git 和 Agent CLI。Linux 用户请先查阅 [Ubuntu 构建依赖与运行验证范围](docs/desktop-linux.md)。CI 覆盖编译与无头测试，Wayland 和 X11 图形会话仍待实机验证。

以下命令先构建 `harnd`，再运行同一目录下的 `harn-desktop`。桌面端会连接已有的本机 `harnd`，若未运行则自动启动。

```bash
cargo xtask desktop
```

### 3. Web 工作台与 CLI

Web 界面需要 Node.js 和 npm。如果桌面端已启动守护进程，请等它空闲后将其停止，再使用同一数据目录启动带 WebSocket 桥接的守护进程。

终端 1 — 启动 `harnd`（开启本机回环 WebSocket 桥接）：

```bash
cargo run -p harn-daemon -- --ws-listen 127.0.0.1:4869
```

终端 2 — 安装前端依赖并启动 Vite：

```bash
cd apps/web
npm install
npm run dev
```

浏览器打开 `http://127.0.0.1:5173/`。

> **只想先体验界面，不想装 Agent 或启动后端？**
> 只运行终端 2，然后访问 `http://127.0.0.1:5173/?transport=mock`。

#### 打开后的 2 分钟上手流程

1. **添加你的 Agent**：点开 **Settings**（齿轮图标或 `Ctrl+,` / `Cmd+,`），添加本机已安装的编程 Agent（**Codex**、**Antigravity**、**Qwen Code** 或 **Cursor Agent**）。
2. **添加项目**：在左侧栏添加本地 Git 仓库或普通目录，可按需为当前任务新建独立 Git worktree。
3. **让 Agent 协同干活**：在同一个 worktree 里开一个或多个对话线程（可用相同或不同的 Agent），选定模型、思考强度与权限模式后发送需求；运行中也可直接 `Queue next` 排队后续指令。
4. **统一审阅并分发反馈**：点击右上角 **Diff**（或按 `Ctrl+Shift+D` / `Cmd+Shift+D`）打开右侧 **Changes** 面板查看改动，在具体行或行范围留下批注，批量发送给最适合处理的 Agent 线程继续迭代。

#### 使用 CLI

将 `INSTANCE_ID` 替换为 `provider ls` 返回的账号实例 ID。最后一条命令会在共享守护进程空闲时将其停止。

```bash
cargo run -p harn-cli -- status --json
cargo run -p harn-cli -- project add /path/to/repo --json
cargo run -p harn-cli -- provider ls --json
cargo run -p harn-cli -- provider update INSTANCE_ID --label Work --json
cargo run -p harn-cli -- ws ls --json
cargo run -p harn-cli -- thread ls --json
cargo run -p harn-cli -- worker list --json
cargo run -p harn-cli -- daemon stop
```

如需隔离测试且不触碰 `~/.harn/`，可给 `harnd` 传入 `--data-dir` 与 `--socket`（对应给 `harn` 传入 `--socket` 或 `HARN_SOCKET`）。

---

## 后续路线图

以下功能规划中，尚未落地：

- **跨 Agent 一键交接（Hand Off）**：在同 worktree 或新建子 worktree 中把任务从 A Agent 直接交接给 B Agent，自动生成确定性上下文快照并强制安全降级权限。
- **更多 Agent 与原生交互扩展**：持续接入更多 Coding Agent 运行时，并补充原生 Steer、Slash Commands、图片/多媒体附件等能力。
- **内置终端**：每个 worktree 附带可折叠的人类交互终端。
- **本地应用预览与页面点选**：在工作台内预览本地开发服务，点选页面元素直接作为上下文发给 Agent。
- **SSH 远端 Linux 主机**：通过 SSH 自动引导远端守护进程并支持断线重连。
- **Linux 发行版安装包与 Windows 支持**。
- **移动端 Web 访问**：支持从小屏设备查看任务、处理审批。当前 Web 工作台仅连接本机守护进程。
- **可选 Linux 资源限制**：限制工作区进程的资源用量。

---

## 开发者与架构信息

<details>
<summary>Monorepo 目录、校验命令与设计文档</summary>

### 目录结构

```text
.
├── AGENTS.md                   # 校验命令与 Rust 设计约定
├── Cargo.toml                  # Rust 2024 Workspace 根配置与共享 Lint
├── clippy.toml                 # Clippy 配置（仅测试允许 unwrap）
├── crates/
│   ├── harn-paths/             # 本机数据目录、Socket 与守护进程路径解析
│   ├── harn-client/            # 桌面端和 CLI 共用的 Rust RPC 客户端与守护进程启动逻辑
│   ├── harn-protocol/          # RPC DTO、NDJSON 帧封装与 ts-rs TypeScript 导出
│   ├── harn-store/             # 嵌入式 Turso 单写存储与 Schema
│   ├── harn-vcs/               # Git worktree 生命周期与结构化 Diff 引擎
│   ├── harn-ledger/            # 配额快照、Token 账本与隔离目录辅助
│   ├── harn-agent/             # AgentDriver 抽象、原生 Codex 与共享 ACP 驱动（Agy/Qwen/Cursor）
│   ├── harn-daemon/            # 权威守护进程 harnd（Unix Socket + WS 桥接）
│   └── harn-cli/               # 机器可读的 harn CLI 客户端
├── apps/
│   ├── web/                    # React 19 + TypeScript + Vite 工作台前端
│   └── desktop/                # GPUI 原生桌面工作台与 macOS 打包静态资源（packaging/macos/）
├── xtask/                      # Cargo 开发、校验与 macOS 打包命令
└── docs/                       # 架构、产品/UX 规格、路线图与技术 Spike 报告
```

### 校验命令

安装 `apps/web` 的 npm 依赖后，在仓库根目录运行 `cargo xtask check`，依次执行 Rust 和 Web 校验。可用 `--rust-only` 或 `--web-only` 单独校验。Rust 校验还包括依赖隔离和桌面端 Release Clippy。

Rust 工作区常用命令：

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps
cargo test --workspace
```

修改 `crates/harn-protocol` 中的协议类型后，重新生成 `apps/web/src/generated/protocol.ts`：

```bash
cargo xtask update-ts
```

Web 前端：

```bash
cd apps/web
npm run typecheck
npm test
npm run build
```

### 设计文档

完整架构、交互规范、分片进度与 Spike 报告见 [docs/README.md](docs/README.md)。

</details>

## 许可证

Harn 采用 [MIT + NO CLAUDE 许可证（MITNC-1.0）](LICENSE)。除第 2 条列明的 Anthropic 等排除对象外，其他人可按类似 MIT 的条款使用、修改和再分发 Harn。再分发和衍生作品必须保留该排除条款。

除非你明确另作声明，否则你为合入 Harn 而提交的贡献均按 MITNC-1.0 授权，不附带额外条款或条件。
