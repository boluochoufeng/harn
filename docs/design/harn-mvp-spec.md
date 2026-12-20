# Harn MVP 产品与交互规格书（MVP Spec）

> **关联架构基线**：[harn-architecture.md](harn-architecture.md)
> **版本**：v1.0（初始 Phase 0 MVP 规格基线 · 2026-12-03）
> **读者**：前端/桌面开发、Rust 后端开发与辅助开发 Agent
>
> **演进说明（2026-12-20 同步）**：本文保留最初的 MVP 产品与异常态契约参考；以下 7 项已随迭代演进，实施时一律以最新架构/专题文档和当前代码为准（不再逐行重写历史基线）：
> 1. **驱动模型（F3）与权限（F5）**：已收敛为一等 `DriverKind::{Codex, Agy, Qwen, Cursor}`（见 [harn-domain-refactor-plan.md](harn-domain-refactor-plan.md) `R3.5`）；Codex 权限已重设计为 `read-only` / `workspace-write` / `auto` / `full-access`（已移除 `ask`/`own`）；live 模式下已有线程锁定模型与账号。
> 2. **注意力导航（F4）**：Web UI 已取消顶部 Focus Bar 导航栏，改为 `Mod+J` / `Mod+[` 轮询跳转与 `Mod+K`（Search & Jump）置顶检索（保留后端 `FocusCounts` 与侧栏状态点）。
> 3. **跨 Agent 异步 Worker 派发（§1.3）**：Slice 1（`W1`）与 Slice 2（`W2`，`5461f54` / `9b44df8`）均已落地，Web 设置页已拆出独立 `Settings → Workers` 页（见 [harn-worker-dispatch-design.md](harn-worker-dispatch-design.md)）。
> 4. **客户端形态、对话舞台与右侧多实例面板（§1.3 / §2.1）**：长期保留 Web 与轻量 CLI，主力桌面端选用 GPUI + GPUI Kit（规划中，状态归属见[多客户端架构](harn-client-architecture.md)）。Checkpoint 与 Linux `cgroups v2` 延后。默认 `Enter` 发送、`Shift+Enter` 换行（`Mod+Enter` 备用）；阻塞式结构化追问由底部停靠的 `QuestionDock` 替代 `Composer` 展示；右侧 Inspector 采用持久多实例 Side Panes（`LauncherPane` / `Diff` / `Preview` / 多实例 `Terminal`，附属终端置于右侧而非底部）。对话舞台细节以 [harn-conversation-ux-spec.md](harn-conversation-ux-spec.md) 为准。
> 5. **工作区/线程生命周期与 CLI（F2 / §5.2）**：`project.add` 接受 Git 仓库或普通目录并原子建唯一不可单删根 `project_folder`；`workspace.create` 仅建 linked worktree（`NewWorktree` / `ExistingBranchWorktree`，无 `--no-worktree`）；删除使用枚举 `remove_mode`（`safe` / `force`）并校验 `expected_*_ids` 快照（`-32013`）；新增 `thread.delete` / `harn thread rm`（限空闲线程）。实时 CLI 命令面以 [cli.rs](../../crates/harn-cli/src/cli.rs) 为准。
> 6. **当前 live 模式未实现项（mock-only）**：`F1` SSH 远端下发、`F8` Tab Hand Off、`F9` 轻量预览 / Design Mode、`F10` 附属 Shell 与 `$EDITOR` 外跳在当前 live `harnd` 模式下尚未接入（受 `hasExtensions` 门控）。
> 7. **Diff 批注与快捷键现状（F7 / §5.1）**：当前 Web Diff 采用点击行号 + `Shift+Click` 多行范围选择（无行槽 `+`、无拖拽选区与 `c` 键）、批注卡片统一渲染在文件卡片底部、失效批注集中于工作区顶部单一折叠栏、批量发送打包当前工作区全部 `open` 批注（无单条复选框）；快捷键已补充 `Mod+,`（设置）、`Mod+[`（返回原位）、`Mod+F`（线程内检索）与 `Ctrl+\``（右侧终端）。

---

## 1. 目标用户与 MVP 边界

### 1.1 目标用户与典型日用场景
面向**在 macOS / Linux 本机或远程 SSH Linux 服务器上，高频并行使用 Codex 及 ACP Coding Agent（如 OpenCode、Gemini CLI、Cursor CLI 等）的开发者**。日常核心动作：同时维护 2–6 个隔离的工作区（Worktree），在工作区内开启 1–2 个不同模型的对话标签协作写码与审阅，通过行级 Diff 批注和轻量浏览器预览快速迭代，手改代码时一键外跳自己的 IDE。

### 1.2 P0 功能清单与可验收标准（Acceptance Criteria）

| 编号 | 模块 | P0 核心能力 | 验收标准（AC） |
| :--- | :--- | :--- | :--- |
| **F1** | **环境管理** | 本地宿主机 + SSH 远端 Linux（读 `~/.ssh/config` 自动上传并拉起静态 `harnd`） | 选中 SSH 别名后 15 秒内完成首次部署与连接；远端可跑完整结构化 Chat、Diff 与预览，体验与本地无异 |
| **F2** | **空间工作区** | 添加 Git 仓库、新建 `git worktree`、兼容直接用现有分支、手动派生子 Worktree、安全清理 | 侧栏支持父子工作区树形缩进；删除含未提交改动的工作区前必须二次确认；不强迫小任务新建 worktree |
| **F3** | **多模型对话** | `1 Worktree : N Threads` 多标签；原生 Codex + 通用 ACP 驱动（暂不含原生 Claude Code） | 同一工作区可并开 Codex 与 ACP Agent 标签并发运行；重启桌面端后会话不断、事件完整恢复 |
| **F4** | **专注聚焦栏** | 顶部 Focus Bar 聚合全局 `Needs Decision` 与 `Ready` 数量并一键跳转 | 任一工作区/远端出现权限审批、提问或 Turn 完成时 1 秒内亮标；点击直达目标线程，不改变左侧树顺序 |
| **F5** | **诚实审批** | 原生权限模式切换 + 内联审批/澄清卡片（支持拒绝） | 仅显示该驱动原生支持的模式；拒绝审批后 Agent 收到明确拒绝信号并继续可控响应 |
| **F6** | **账号与额度** | 多账号实例管理（免登出切换）+ 状态栏配额/重置倒计时/Token HUD | 同一工作台可配置 2 个以上 Codex 账号（`CODEX_HOME` 隔离）及多组 ACP 实例互不串态；实时显示当前账号用量与会话 Token |
| **F7** | **Diff 与批注** | 工作区完整 Diff 视图 + 行级/多行范围批注 + 一键批量发回任意 Thread + 轻量 Checkpoint 回滚 | 可在任意变更行留 Markdown 批注、勾选多条打包发送给目标 Thread；可一键回滚至某次 Checkpoint |
| **F8** | **Tab Hand Off** | 一键将当前 Thread 交接给新开的目标 Agent 标签（确定性快照交接） | 自动落盘只读快照 `~/.harn/snapshots/<id>.md` + 拼装首尾摘要与真实 Git 快照；`full-access` / `auto` / `yolo` 强制降级回目标驱动交互确认模式（Codex `ask` / ACP `session/set_mode`） |
| **F9** | **轻量预览** | Daemon 本地反代 iframe + Design Mode 点选页面元素插入输入框 | 0 额外 Chromium 进程；点击预览页元素可提取 `selector`、`outerHTML` 与关键样式生成 Context Chip |
| **F10** | **逃生舱与治理** | 一键在 `$EDITOR` 打开工作区 + 独立附属人类 Shell + Linux `cgroups v2` 内存封顶 + `harn --json` | 单工作区进程超内存限额仅终止该工作区进程树，不拖垮宿主机或断 SSH；CLI 可查状态与发消息 |

### 1.3 明确不做（Out of Scope for MVP）
- Chat ⇄ PTY 双向切换、交互式 TUI；
- 内嵌 Monaco 代码编辑器、Verification Gate 自动验证门；
- 同线程原地切换 Agent（仅数据模型预留扩展口，留至 V1/V2）；
- 原生 Claude Code 驱动（暂不支持，留至 V1 按需接入）；
- 移动端 App、`iroh` P2P 公网穿透、浏览器独立 Web 端（留至 V1）；
- Agent 自主派发子 Worker / DAG 调度器、`jj workspace`、对外 MCP Server、Bots 与插件系统（留至 V1/V2）；
- 默认开启任何出站遥测。

---

## 2. 信息架构与桌面界面布局

### 2.1 三区极简布局线框图

```text
+---------------------------------------------------------------------------------------------------+
| [Harn]  [⚡ Needs Decision: 1] [✅ Ready: 2]         [Env: Local | ssh:dev-box]  [⌘K] [Quota: 42%] |
+-------------------------+---------------------------------------------+---------------------------+
| SPATIAL SIDEBAR         | WORKSPACE STAGE (feat/auth)                 | RIGHT PANEL (Toggleable)  |
|                         |---------------------------------------------|                           |
| ▼ Local                 | [Codex: 实现登录] [ACP: Review] [+ New]    | [Diff (5)] [Preview]      |
|   ▼ harn                | [Hand Off ↗] [Open in $EDITOR] [Shell ▾]    |---------------------------|
|     ● main (branch)     |---------------------------------------------| Diff / Reverse-Proxy      |
|     ● feat/auth  [⚡]   |                                             | iframe + [Design Mode 🎯] |
|       └ ○ fix/token     |  Structured Chat Stream                     |                           |
|     ● chore/docs [✅]   |  - User Message + Context Chips (DOM/File)  | (In Diff Mode:)           |
|   + Add Project         |  - Collapsible Tool Calls (cmd / file)      |  line 42  [+] Add note    |
|                         |  - Inline Approval Card [Allow] [Deny]      |  [Send 3 notes to ▾]      |
| ▼ ssh:dev-box (online)  |                                             |                           |
|   ▼ backend-api         |---------------------------------------------|                           |
|     ● feat/billing [●]  | [Model/Account ▾] [Mode: Ask ▾] [Attach]    |                           |
|                         | Type message...                 [Send ⌘↵]   |                           |
| + Add SSH Host          +---------------------------------------------+---------------------------+
|                         | AUXILIARY HUMAN SHELL (Collapsed by default, independent plain PTY)     |
+-------------------------+-------------------------------------------------------------------------+
```

### 2.2 语义状态徽章规范（全应用统一）
侧栏、标签页与顶部 Focus Bar 严格共用同一套 5 态语义，**禁止模糊状态**：

| 状态 | 标识 | 含义 | 是否计入 Focus Bar |
| :--- | :--- | :--- | :--- |
| `idle` | 灰空心点 | 无运行任务，等待用户输入 | 否 |
| `running` | 蓝脉动点 | Agent 正在执行当前 Turn | 否 |
| `needs_decision` | 琥珀闪电 `⚡` | 等待权限审批或 Agent 显式向人提问 | **是（最高优先）** |
| `ready` | 绿勾 `✅` | 上一轮正常完成、产生新回复/改动且用户尚未查看 | **是** |
| `error` | 红叹号 `❗` | 驱动异常、配额耗尽、SSH 断连或触发 cgroup OOM | **是（归入异常提醒）** |

*(规则：用户切入并阅读一个 `ready` 线程后，其状态自动消退为 `idle`，从 Focus Bar 移除，不改变侧栏位置。)*

---

## 3. 五条核心用户主链路（User Flows）

### Flow 1：首次启动、添加本地项目与连接 SSH 远端 Linux
1. **首次启动**：桌面端自动拉起本地 `harnd`，首次运行展示 3 行透明隐私声明（“数据全存本地 `~/.harn/`，默认零遥测”），自动探测本机 `PATH` 中可用的 `codex` 及已配置 ACP Agent。
2. **配置账号（可选）**：自动识别默认登录态为默认 `ProviderInstance`；用户可在设置中点击 **Add Account** 为 Codex 新增隔离 `CODEX_HOME` 目录或添加 ACP 实例并完成登录。
3. **添加本地项目**：选择 Git 仓库目录，自动识别默认基线分支（`main`/`master`）并在侧栏展开。
4. **连接 SSH 远端 Linux**：
   - 点击 **+ Add SSH Host** → 读取 `~/.ssh/config` 列出可选主机（或手动填 `user@host:port`）；
   - 显示透明引导进度：`SSH 握手 → 探测远端架构 (x86_64/arm64) → 上传静态 harnd (校验 SHA-256) → 拉起远端守护进程并转发 Socket`；
   - 连接成功后，远端节点与本地节点并列出现在侧栏，可添加远端仓库路径，后续所有操作与本地完全一致。

### Flow 2：创建工作区、派生子 Worktree 与 `1:N` 多标签并发
1. **新建工作区**：在项目行点击 **+**，弹窗二选一：
   - **新建 Worktree（默认推荐）**：输入分支名（或自动按任务生成），选基线分支（默认主分支），`GitVcs` 在隔离目录创建 worktree；
   - **直接使用现有分支**：不创建新 worktree，直接绑定当前目录分支（若该分支已被其他活跃 worktree 检出，实时提示并禁止冲突操作）。
2. **手动派生子 Worktree**：在任意已有 Worktree（如 `feat/auth`）右键选择 **Create Child Worktree**，默认以父工作区当前分支/HEAD 为基线派生（如 `fix/token`），在侧栏挂于父工作区之下缩进展示。
3. **`1:N` 多标签并发**：
   - 进入工作区后默认开启 1 个 Thread 标签，点击标签栏 **+** 可在同一工作区内再开一个新 Thread，并独立选择驱动、账号实例、模型与权限模式（例如 Tab 1 用 Codex 写业务代码，Tab 2 用 ACP Agent 审当前 Diff）。
   - 发送消息前可随时切换当前标签绑定的账号实例；已开始对话的标签支持同类驱动切模型，跨驱动切换引导使用 **Tab Hand Off**（见 Flow 5）。

### Flow 3：权限审批、提问拦截与 Focus Bar 调度
1. **后台运行不抢焦点**：用户在 Workspace A 审 Diff 时，Workspace B（甚至远端 SSH 主机）上的 Codex 触发写文件/执行命令权限请求或提出澄清问题。
2. **状态上浮**：Workspace B 对应标签变 `⚡ needs_decision`，顶部 Focus Bar 的 `⚡ Needs Decision` 计数 `+1`（同时可按设置发送系统桌面通知）。
3. **3 秒处理闭环**：用户点击 Focus Bar 芯片（或快捷键）直达审批卡片 → 卡片清晰展示 **操作类型、完整命令/改动路径、风险提示** 与原生选项（如 `Allow once` / `Allow for session` / `Deny`）→ 点击决策后卡片折叠记录结果，线程恢复 `running`，用户按返回快捷键回到原工作区。

### Flow 4：Diff 审阅、行级批注批量发回与收尾
1. **打开 Diff 面板**：右侧面板切到 **Diff**（展示当前 Worktree 相对基线或工作树未提交改动，按文件列出增删统计，支持展开/折叠与一键外跳 `$EDITOR` 定位到当前文件和行号）。
2. **行级 / 多行范围批注**：
   - 悬停代码行点击行槽 `+`（或光标停在该行按 `c`），拖动或按住 `Shift` 选中多行 hunk 范围；
   - 输入 Markdown 修订意见并保存，批注以锚定卡片挂在对应行下（记录 `file_path + line_range + hunk_fingerprint`）。
3. **一键批量发回 Agent**：
   - 审完多个文件后，点击 Diff 顶部 **Send N notes to ▾**，从下拉列表选择当前工作区内的**任意 Thread**（如发给原 Codex 线程，或直接新开一个 ACP 线程来修）；
   - Harn 自动组装带精确文件路径、行号范围、代码片段引用与全部勾选批注的结构化 Prompt 填入/发送，并将对应批注状态标记为 `sent`。
4. **轻量 Checkpoint 回滚与清理**：
   - 每轮改动前 `GitVcs` 记录轻量 Checkpoint，Thread 历史对应位置提供 **Restore files to here**（恢复前二次确认当前未保存改动）；
   - 任务合并/完成后，在侧栏点击 **Remove Workspace**（若为父工作区且仍有子工作区，提示选择仅删自身或连带清理子工作区）。

### Flow 5：一键 Tab Hand Off 交接 与 轻量反代预览（Design Mode）
#### A. Tab Hand Off（跨 Agent 交接）
1. 在任意 Thread 顶部点击 **Hand Off ↗**，弹出轻量确认框：
   - 选择目标 **Agent 驱动 / 账号实例 / 模型**；
   - 选择落点：**当前 Worktree 新标签**（默认）或 **新建子 Worktree**；
   - 填写本轮要交给新 Agent 的指令（可留空，使用默认续接提示）。
2. 安全提示：若源线程处于 `full-access`，弹窗显式标注 **“目标新线程权限已自动重置为 Ask，不会静默继承全权限”**。
3. 确认后，`harnd` 导出完整只读快照 `~/.harn/snapshots/<id>.md`、采集真实 Git `branch/commit/diff_stat`、按优先级预算拼装首尾摘要（含第 1 条用户目标与动态反引号围栏），立即在新标签启动目标 Agent。

#### B. 轻量反代预览与 Design Mode
1. 在右侧面板切到 **Preview**，输入本地（或远端 SSH）Dev Server 端口（如 `3000`、`5173`）或从探测到的监听端口列表中点选。
2. `harnd` 本地反代该端口（远端 SSH 自动建立临时端口转发），在 iframe 中渲染页面；工具栏提供地址栏、刷新、视口切换（Desktop / Mobile）、**Open in System Browser** 逃生按钮。
3. 点击 **Design Mode 🎯**：
   - 鼠标在 iframe 内移动时高亮对应 DOM 节点边界；
   - 点击目标元素（可附一句简短说明），自动采集 `CSS Selector`、截断版 `outerHTML`、关键计算样式与源码位置属性，在当前 Chat 输入框生成一个可删改的 **Element Context Chip**；发送消息时结构化附带给 Agent。

---

## 4. 核心异常与边界态处理矩阵

以下 9 类真实高频异常必须在 MVP 中显式处理，严禁静默失败或白屏卡死：

| # | 异常场景 | Daemon（`harnd`）行为 | 图形客户端表现 |
| :--- | :--- | :--- | :--- |
| **1** | **SSH 断线 / 远端休眠** | 远端 `harnd` 与 Agent 进程继续存活不中断；本地隧道断开后进入指数退避重连 | 顶部环境标为黄色 `Reconnecting...`，远端工作区置只读灰态并显示 **Reconnect Now**；重连后按最后 `event.seq` 增量补齐漏收事件 |
| **2** | **SSH 上传 `harnd` 失败**（无权限/磁盘满/非 Linux/密钥未解锁） | 中止连接，返回结构化错误码与原始 stderr 摘要 | 弹窗精准指出具体失败阶段（认证失败 / 架构不支持 / 远端磁盘不足）及排查命令，不无限转圈 |
| **3** | **未安装或未登录 `codex`/ACP CLI** | 启动前执行轻量可执行性与登录态检查，拒绝拉起无效会话 | 在模型选择器或新建对话区直接标灰并显示提示（如“远端未检测到 `codex`”或“请先在终端完成登录”），提供一键打开附属 Shell 执行登录 |
| **4** | **账号触及 Rate Limit / 额度耗尽** | 捕获驱动限流错误码与重置时间戳，更新 `harn-ledger` 账本，线程标 `error` | 对话底部显示醒目卡片：“已触及限流（预计 XX 分钟后重置）”，提供两个快捷动作：**切换同驱动另一账号（如有）** 或 **Tab Hand Off 到其他 Agent** |
| **5** | **Linux 触发 `cgroups v2` 内存超限（OOM Kill）** | 捕获 cgroup OOM 事件与非零退出信号，清理该工作区残留子进程，记录 `error` 事件 | 线程标 `❗` 并弹入 Focus Bar，清晰提示“工作区进程树超出内存上限（如 4 GB）已自动终止，宿主机未受影响”，附一键调高当前工作区限额入口 |
| **6** | **外部 IDE 手改代码致 Diff 批注行号偏移** | 比对 `hunk_fingerprint` 尝试在邻近行重锚定；若对应代码已被删除则标记批注为 `detached` | 偏移成功无缝跟随；已被删除的批注归入文件顶部“已失效批注”折叠区，避免把过时行号错发给 Agent |
| **7** | **反代 iframe 无法正常加载/鉴权站点** | 反代透传上游错误状态并在响应头不可兼容时返回诊断码 | 预览栏顶部给出温和提示“该页面限制 iframe 嵌入或 Cookie 鉴权受阻”，高亮 **Open in System Browser** 按钮 |
| **8** | **删除含未提交改动的工作区** | `Safe` 拒绝（`dirty_workspace`），需显式传枚举 `remove_mode: "force"`（*注：原基线误写 `force: true`；`RemoveChildren` 与 `project.remove` 另校验快照 `-32013`*） | 弹窗列出未提交文件数与子工作区列表，要求用户显式确认后才执行清理 |
| **9** | **同分支已被另一 Worktree 检出** | `GitVcs` 前置检测 `git worktree list --porcelain` 返回明确冲突工作区路径 | 阻止创建并提示“分支 `feat/auth` 已在路径 X 中打开”，提供一键跳转到已有工作区或改建新分支 |

---

## 5. 键盘快捷键基线与 MVP CLI 视图

### 5.1 键盘优先快捷键（macOS 用 `Cmd`，Linux 用 `Ctrl`）

| 快捷键 | 动作 |
| :--- | :--- |
| `Mod + K` | 打开全局命令面板（快搜项目、工作区、线程、切换环境） |
| `Mod + J` | 跳转到 Focus Bar 中下一条 `Needs Decision` / `Ready` 线程 |
| `Mod + N` | 在当前工作区新建 Thread 标签 |
| `Mod + Shift + N` | 新建 Worktree |
| `Mod + 1..9` | 切换当前工作区内的 `1:N` Thread 标签 |
| `Mod + Enter` | 发送当前输入框消息 |
| `Esc`（运行中双击或专用按钮） | 中断当前 Thread 正在运行的 Turn |
| `c`（Diff 面板行焦点下） | 在当前行/选中范围添加批注 |
| `Mod + Shift + D` / `P` / `` ` `` | 切换右侧 Diff 面板 / Preview 面板 / 底部附属 Shell |
| `Mod + O` | 在外部 `$EDITOR` 中打开当前工作区（Diff 中则定位到当前文件） |

### 5.2 MVP 机器可读 CLI（`harn`）命令面
仅供人类脚本查状态与基础触发（全部支持 `--json` 输出，默认连接本地 `harnd`，支持 `--env <alias>` 指定已连 SSH 环境）：

```text
harn status [--json]                              # 查看 daemon 运行态、活跃环境与 Focus Bar 计数
harn env ls [--json]                              # 列出本地与已配置 SSH 环境及连接状态
harn ws ls [--project <id>] [--json]              # 列出所有工作区（含父子层级与状态）
harn ws create <project> [--branch <name>] [--parent <ws_id>] [--no-worktree] [--json] # (历史草案；现为 --existing-branch / --base-ref / --name，见 cli.rs)
harn ws rm <ws_id> [--force] [--json]             # 安全删除工作区
harn thread ls <ws_id> [--json]                   # 列出工作区内全部线程与状态
harn thread new <ws_id> --driver <codex|acp> [--account <id>] [--model <id>] [--json]
harn thread send <thread_id> "<prompt>" [--json]  # 向指定线程发送消息
harn thread read <thread_id> [--tail <n>] [--json]# 读取线程结构化事件历史
```
