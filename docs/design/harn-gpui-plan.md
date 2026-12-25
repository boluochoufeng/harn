# Harn GPUI 桌面端开发计划

> 2026-12-24 · Track D 实施中 · 已完成 **D0**、**D1**（D1.1 `crates/harn-client` + D1.2 `dade550` + `e3396e9`，已合入 `main` 并通过 Linux/macOS/Web CI [run 50964047024](https://github.com/boluochoufeng/harn/actions/runs/50964047024)；Linux 图形实机暂缓）、**D2**（D2.1 `67c17ff` 并发 RPC 与订阅 + D2.3 `14c0a3d` CLI 迁移 + D2.2 桌面实时空间导航与跨端验收，均已通过 macOS 本地实测与全工作区门禁）、**D3**（`96cd86e`、`51de12c` 可恢复会话阅读与视觉对齐）、**D4**（D4.1 `5524589` 请求核对/精确取消/Composer + D4.2 `9b2a7bd` 审批/追问/队列 + D4.3 `b164546` Worker 交互与跨区跳转）与 **D5**（`f3fc338` 受保护批注与批次回执 + `f36059e` 桌面端结构化 Diff 审阅、行内批注与统一返回导航；macOS 本地门禁与 Metal 实机验收通过）。下一步进入 **D6** 首次使用与桌面交付。
>
> [总路线图](harn-roadmap-and-agents-guide.md#track-d) · [多客户端架构与状态归属](harn-client-architecture.md) · [对话交互规格](harn-conversation-ux-spec.md) · [工程校验](../../AGENTS.md)

## 交付目标

用户在原生桌面端打开一个工作区，选择 Agent 并发送任务。执行期间可以切换线程、回看历史、处理审批。任务完成后，用户在 Diff 上选行批注，把意见发到另一个线程，再从批注跳回接收消息。关闭并重新打开窗口，仍能接着工作。

**第一步先验证会影响日常使用的交互。** D0 只用本地样例。D1 起连接真实 `harnd`，D4 完成一次真实 Agent 对话，D5 完成跨线程审阅，D6 验收安装产物。Worker W2（`5461f54` / `9b44df8`）已交付，桌面端 D4.3 仍暂按 `W1` 范围开发。

| 阶段 | 用户可验证的结果 | 开始前需要 |
| --- | --- | --- |
| [D0](#d0) | 一扇真实窗口同时演示中文输入、流式阅读和大型 Diff | 本地图形环境 |
| [D1](#d1) | 不开 WebSocket 也能看到本机 daemon 状态 | D0 窗口骨架 |
| [D2](#d2) | 能找到工作区与线程，CLI 的变更同步出现 | D1 连接与类型化 RPC |
| [D3](#d3) | 正在生成的会话可以阅读、搜索、断线恢复 | D2 全局订阅与线程选择 |
| [D4](#d4) | 能发起任务、审批、追问、排队和控制 Worker | D3 会话投影，已配置的 Agent 实例 |
| [D5](#d5) | 能在代码改动和接收批注的对话之间往返 | D0 Diff 交互、D2 工作区和 D4 发送流程 |
| [D6](#d6) | 安装后可配置账号并独立使用桌面工作台 | D1–D5 主流程 |

阶段编号用于跟踪交付。子任务可按依赖并行，例如 D5 的只读 Diff 视图在 D2 后就能接入真实数据。总路线图保留里程碑，本页维护任务、验收证据及尚未验证的平台。

## 实现边界

- **桌面应用**放在 `apps/desktop`，Cargo 包名 `harn-desktop`。按工作台、会话、审阅和设置组织视图。主题与五态语义色参考 [Web 设计变量](../../apps/web/src/styles/tokens.css)，交互遵循对话规格。优先使用 GPUI Kit 控件，按实际需要定制文本与行级交互。
- **通信库**放在 `crates/harn-client`，从 D1 的真实调用开始提取。只处理 RPC 和连接生命周期。GPUI 主线程拥有窗口、焦点与视图，Tokio 负责 Socket I/O。应用异步接收消息，UI 线程不阻塞等待 RPC。客户端退出只关闭自己的连接和任务。
- **业务规则**由 `harnd` 及其领域模块执行。桌面使用 [协议类型](../../crates/harn-protocol/src/lib.rs) 生成可重建的视图状态。若缺少业务事实，先检查协议和服务端，再考虑扩展契约。Web 继续独立运行，现有测试作为行为参考。
- **首版范围**包括本地工作台及现有 Agent 工作流。Shell、Hand Off、Preview 和 SSH 依赖总路线图的 A3/A4 与 B4.2/B5。Preview 的窗口形态和 WebView 集成单独验证，不作为 D0 的前置条件。

## D0

### 真实窗口与输入、渲染验证

`apps/desktop`（`harn-desktop`）已接入 Workspace，使用 `gpui-kit` 1.0.0（`gpui` / `gpui_platform` 0.3.0）与 macOS Metal 预编译着色器完成 D0.1（`de16262`）原生窗口与三栏工作台骨架。D0.2（`a14b284`）已完成组合输入守卫与 12 项 headless GPUI 测试；D0.3（`5fd52d1`）已切换为 `MessageScroller` 虚拟列表、共享 `TextViewDefaults`（`TextViewMotion` 保持关闭）、按需懒加载 `TextViewState`、可展开 `WorkRail` 工具输出及环境变量驱动的确定性回放/1,000-Turn 压力样本，并通过 5 项 headless GPUI 集成测试与 macOS 27.3 `arm64` Release 采样（1380×880，`HARN_DESKTOP_REPLAY_MS=28`，44 事件：`baseline` 峰值 RSS 108.1 MB；`replay` 114.9 MB / `apply_p50=7µs` / `p95=17µs` / `max=70µs` / 实例化 `5` 个视图；`stress-1000` 117.5 MB / `apply_p50=19µs` / `p95=34µs` / `max=115µs` / 实例化 `5` 个视图）。macOS 人工初步体验未发现功能问题；微动效体验（`TextViewMotion` 流式渐显、`WorkRail` 运行态图标旋转与折叠/展开过渡、`Jump to latest` 平滑滚动）记为遗留项后续统一打磨。D0.4（`0430dcd`）已接入带版本号的 `DiffDocument` 与严格 Git unified patch 序列化（含控制字符八进制转义、二进制/截断/空文件提示及 `DiffFileMeta` 统计保留），挂载 `gpui-kit` 虚拟化 `Diff`（`Unified`、横向滚动 `soft_wrap = false`、滑动 `sticky_header`），落地 `DiffSelectionKind::SingleSide { anchor_path, .. }` 与 200 行批注跨度上限、`INLINE_DIFF_MAX_LINES = 20_000` 词级行内 Diff 自动降级、`typescript`/`javascript` 归一化 4 色高亮、窄窗口 Stage/Diff 顶栏截断防护、尊重 `window.default_prevented()` 的焦点保护及默认关闭且仅限调试构建的可选 `driver` feature；通过 61 项 `harn-desktop` 测试（全工作区 553 passed, 0 failed, 3 ignored）、macOS `arm64` Release 50,000 行采样（含词级 Diff 降级前后对比）及 `GPUI_KIT_DRIVER` 原生 macOS Metal 2x Retina 截图实测。D0.5（`4a36cdd`）已在 [CI](../../.github/workflows/ci.yml) 的 `ubuntu-latest` 启用全量 `--workspace`（含 `harn-desktop`）的 `cargo fmt --check`、`clippy --all-targets --locked -- -D warnings`、`doc --no-deps --locked` 与无显示 `test --locked`，安装最小 Ubuntu 构建依赖（`clang libclang-dev pkg-config libfontconfig1-dev libfreetype-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev`），并新增 `harn-daemon`/`harn-cli` 图形依赖隔离检查；[run 50754205183](https://github.com/boluochoufeng/harn/actions/runs/50754205183) 中 `Rust (Linux)`（`557 passed, 0 failed, 3 ignored`，其中 `harn-desktop` `61/61`）、`Rust (macOS)`（`553 passed, 0 failed, 3 ignored`）与 `Web` 全部通过。为聚焦 macOS 桌面端与 Web，Linux 图形会话实机交互验证暂缓并单列缺口。

- [x] **D0.1 窗口与布局。** 将可运行的 `harn-desktop` 加入 [Workspace](../../Cargo.toml)，初始化 GPUI Kit、字体和主题。用本地样例显示左侧工作区树、中间阅读区和输入框、右侧可调宽 Diff。验收窗口缩放、面板收起、键盘焦点返回和退出。此步无需启动 daemon 或安装 Agent。
- [x] **D0.2 输入与选区。** 使用真实中文输入法，覆盖候选确认、组合期间的快捷键、换行、长粘贴、撤销以及中英文与 emoji 混排。用本地发送计数验证选词不发送、`Shift+Enter` 只换行、确认提交只发送一次。
- [x] **D0.3 流式阅读。** 按固定顺序回放分片的中文段落、表格、未闭合代码块和工具输出。检查跟随底部、主动上滚、跨段复制、展开步骤和恢复跟随。回放结束时对照一次性渲染的完整文本，复制内容应一致。
- [x] **D0.4 Diff 与负载。** 生成包含新增、删除、上下文和长行的结构化 Diff。快速滚动、拖选跨屏范围、调整面板宽度。检查回收后的行仍对应正确的文件、侧别与行号，输入焦点不被后台刷新抢占。
- [x] **D0.5 平台记录。** 先在 macOS 跑通，再记录 Linux 图形会话、输入法与构建依赖。同步检查 [CI](../../.github/workflows/ci.yml) 的 Linux 和 macOS 构建。无显示环境可验证编译与纯逻辑，实机交互单列结果。

**建议压力样本**为 1,000 个历史 Turn 和 50,000 行 Diff，另保留小样本用于对照。对同一回放分别测量静置、流式更新、滚动并输入三个场景，记录构建模式、平台、窗口尺寸、输入速率、帧耗时分布和桌面进程峰值内存。样本规模用于复现，首次测量后再确定性能预算。桌面内存与 `harnd` 内存分开统计。

**完成条件**是能复现上述交互，并记录各平台通过项和缺口。误发送、复制错文、丢失阅读位置或错选 Diff 行必须定位到相应控件并复测，再将该实现用于正式视图。保留可复现的测试样例，移除只用于演示的入口。

## D1

### 接入本机守护进程

- [x] **D1.1 共享连接。** 在 [共享客户端](../../crates/harn-client/src/lib.rs) 中实现 Unix Socket 连接、受限 NDJSON 读写和握手。桌面传 `ClientKind::Desktop`，CLI 保留 `ClientKind::Cli`。使用现有协议版本与帧大小上限，错误保留连接、协议和服务端业务错误的区别。
- [x] **D1.2 状态页。** 用 `system.hello` 和 `system.status` 展示主机、daemon 版本与运行回合数。模拟 Socket 不存在、版本不匹配、请求超时、读到 EOF 和窗口关闭。错误可见，关闭后无悬挂请求，窗口仍能响应操作。

以下 daemon、CLI 与桌面命令均可直接运行（D1 已接入）。在仓库根目录运行，使用临时目录，避免与日常会话混用。桌面端在 D1 沿用 CLI 的 `HARN_SOCKET` 约定。

```bash
# 终端一。记下输出的 Socket 路径，结束时按 Ctrl+C 停止测试 daemon。
demo_dir="$(mktemp -d /tmp/harn-desktop.XXXXXX)"
echo "$demo_dir/harnd.sock"
env -u HARN_WS_LISTEN cargo run -p harn-daemon -- \
  --data-dir "$demo_dir" --socket "$demo_dir/harnd.sock"

# 终端二。将路径替换为终端一输出的实际值。
export HARN_SOCKET=/tmp/harn-desktop.XXXXXX/harnd.sock
cargo run -p harn-cli -- status
cargo run -p harn-desktop
```

**验收**时两个客户端显示相同的主机平台和 daemon 版本，关闭桌面窗口后 CLI 仍能读取状态。

## D2

### 工作台与 CLI 共用连接实现

- [x] **D2.1 并发 RPC 与订阅。** 按请求 ID 分发响应，通知按接收顺序交付。发出 `system.subscribe_events` 前准备好接收路径。用可控的 Socket 对端交错发送两个请求的逆序响应和订阅通知，覆盖请求超时后的迟到响应、断线时在途请求失败，以及订阅响应前已到达的 `projection.snapshot_end`。
- [x] **D2.2 空间导航。** 从 Catalog 展示项目、工作区父子树、线程标签、Worker 缩进和注意力状态。支持添加项目、创建工作区、预检删除范围、删除空闲线程。支持 `Mod+K` 检索、`Mod+J` 跳转和 `Mod+[` 返回。状态变化保持侧栏顺序，切换工作区恢复各自的线程选择。
- [x] **D2.3 切换 CLI。** CLI 通过 [共享客户端](../../crates/harn-client/src/lib.rs) 发起类型化 RPC，保留参数解析、输出、错误提示和退出行为。`--follow` 在等待订阅确认时持续消费通知，遇到首个终态后静默排空。订阅失败时保留已输出的事件并以非零状态退出。

**跨端验收**用 CLI 添加项目、创建工作区并删除空闲线程，桌面无需手动刷新。确认删除子树时若另一端改变了集合，展示 `-32013` 对应的差异并重新确认。对照 [Catalog 通知顺序测试](../../crates/harn-daemon/tests/integration/workspace_lifecycle/create_and_catalog.rs) 验证推送先于操作响应时不会重复插入。

## D3

### 可恢复的会话阅读

- [x] **D3.1 历史与实时投影。** 通过 `thread.events` 分页读取里程碑，按线程和 Turn 合并实时内容。用 `thread.stream_snapshot` 替换对应的临时内容，再顺序应用 `thread.stream_delta`。持久化结果到达后撤下临时显示。把事件到视图数据的转换独立于窗口测试。
- [x] **D3.2 阅读体验。** 实现单槽活跃状态、可折叠 WorkRail、Markdown、代码复制、Turn 导航与 `Mod+F`。只更新活跃内容，避免逐个增量重排全部历史。切线程、展开工具、顶部加载历史时保持阅读位置。检索折叠内容后按 Esc 恢复原展开状态。
- [x] **D3.3 重连。** 断开客户端连接，让同一个 `harnd` 继续执行。重连时补齐持久化事件和活跃流，完整提交新投影，丢弃旧连接迟到的更新。区别处理客户端断线与守护进程退出。

**验收**在增量输出中、回合完成后、另一端只修改已读状态后三次断线重连。逐项对比消息、工具步骤、已读状态和当前选中线程。参考 [流式恢复](../../crates/harn-daemon/tests/integration/runtime/turns.rs)、[重订阅](../../crates/harn-daemon/tests/integration/runtime/subscriptions.rs) 和 [Markdown 回归](../../apps/web/src/test/streamingMarkdown.test.tsx)。

## D4

### 从发送到完成一次真实任务

- [x] **D4.1 Composer。** 读取已配置实例及其模型、权限与思考强度选项。接入创建线程、首轮发送、后续发送、取消与按线程保存的草稿。发送后先显示待确认状态。若响应前断线，核对服务端历史再决定是否恢复草稿，不能自动重复提交。
- [x] **D4.2 人工决策与队列。** 接入内联审批、结构化追问（Web 现采用底部停靠的 `QuestionDock`，含 `required` / `QuestionConstraint` 校验与折叠态）、敏感回答遮蔽与 Queue next。队列编辑、暂停和恢复以服务端结果为准。另一端处理过的审批应及时从本地移除。
- [x] **D4.3 Worker。** 按 [W1 已交付范围](harn-worker-dispatch-design.md) 展示父子线程、运行进度与交付结果，接入取消、提前唤醒和全部停止（当前 Web 尚无手工派发 UI，派发经 `mcp-worker-bridge` 或 CLI 触发；桌面端本阶段同样不新增手工派发入口）。由 `harnd` 仲裁队列、Worker 交付和父线程唤醒。

**验收**先用可控事件覆盖审批冲突、暂停队列、失联发送及 Worker 终态，再用一个已配置的真实 Agent 跑通发送、流式输出和结束。记录驱动与实际覆盖的分支。参考 [结构化问答](../../apps/web/src/test/questionDock.test.tsx)、[实时交互](../../apps/web/src/test/liveInteraction.test.tsx) 和 [队列回归](../../apps/web/src/test/threadQueue.test.tsx)。

## D5

### Diff 审阅与跨线程批注

- [x] **D5.1 结构化 Diff。** 读取 `workspace.diff`，支持 Working tree / Against base、文件折叠、Old / New 双侧范围选择。明确区分工作区当前改动与单轮报告的改动。切换比较范围或重连后禁止使用失效缓存定位。
- [x] **D5.2 批注与跳转。** 支持创建、编辑、删除和批量发送批注，发送前确认目标线程。通过 `sent_turn_id` 回到接收消息，再恢复来源线程的草稿和阅读位置。内容改写、候选歧义或服务端拒绝锚点时保留原备注并说明原因。

**验收**在同一工作区用线程 A 产生改动，选取旧侧删除行和新侧新增行，将批注发给 B。重开窗口验证回链。再分别插入无关行、改写目标行和制造重复上下文，只允许唯一匹配的目标平移。参考 [补丁与定位测试](../../apps/web/src/test/capturedPatchAndDiffTarget.test.ts) 和 [服务端批注测试](../../crates/harn-daemon/tests/integration/annotations/)。

## D6

### 从安装到日常使用

- [x] **D6.1 首次使用。** 在新数据目录从桌面添加项目、配置 Provider（含实例系统指令与 `Workers` 派发权限开关 / 写保护说明）、探测可用性、刷新额度并发起首轮任务。无 Agent、无项目、权限不足和连接失败分别给出可操作的提示。
- [x] **D6.2 进程与窗口。** 验证连接已有 `harnd` 和首次启动本机 daemon 两条路径。已有实例不可被重复拉起或随窗口退出。版本冲突明确报错。补齐原生菜单、设置、焦点恢复和打开外部编辑器。
- [x] **D6.3 构建与分发。** 先验证 macOS 应用包，再按 Linux 实测环境记录构建与运行依赖。用安装产物从图形环境启动，检查字体、图标、Agent 可执行文件发现与 Socket 路径。记录实际签名及分发状态。

**验收**在无 Web 开发服务器环境完成首次使用和 D4–D5 主流程。执行期间关闭桌面窗口，通过 CLI 确认原回合仍在运行或已正常结束，重开后核对历史。分别验证 Desktop 构建不要求 Web 产物、CLI 与 daemon 可在无图形栈的环境构建。

## 验证与进度记录

每个子任务先跑针对性测试，再执行 [AGENTS.md](../../AGENTS.md) 中适用的工程校验。新增包后可用 `cargo test -p harn-desktop` 和 `cargo test -p harn-client` 分别验证视图逻辑与通信。触及协议时重新生成 TS 绑定并验证 Web。D2 起复用[跨端验收场景](harn-client-architecture.md#5-跨端验收)。

完成子任务后勾选对应条目，并在下表附上可复现的证据。编译、自动化回放、真实窗口和真实 Agent 分别记录。未测平台保持待验证。

| 阶段 | 状态 | 证据与缺口 |
| --- | --- | --- |
| D0 | 已完成（D0.1–D0.4 macOS + D0.5 Linux CI 门禁；Linux 图形实机暂缓；下一步 D1） | macOS arm64（预编译 Metal 着色器）：D0.1（`de16262`）已验证原生三栏布局、Dark/Light 主题、字体渲染、31 项图标资产与正常退出。D0.2（`a14b284`）已落地纯逻辑 `ComposerInputGuard`、**严格白名单**组合态快捷键拦截（仅放行 `Mod+Q`/`Mod+W` 与无修饰/带 `Shift` 的 `Escape`）、根视图消费 `submit_on_enter` 冒泡的 `InputEnter`、原生 `Edit` 菜单、动态 placeholder、`tracing::debug!` 日志，通过 5 项 `composer_input` 单测、12 项 headless `ime_tests` 与 3s debug 启动冒烟（`EXIT_CODE=142` via `SIGALRM`）。D0.3（`5fd52d1`）已切换 `MessageScroller` 虚拟列表、共享 `TextViewDefaults`（`TextViewMotion` 关闭）、按需懒加载 `TextViewState`、可展开 `WorkRail` 工具输出、环境变量驱动的确定性回放与 1,000-Turn 压力样本，并清理桌面代码中阶段编号命名；已通过 `cargo fmt --check`、`cargo clippy --offline --workspace --all-targets -- -D warnings`、`RUSTDOCFLAGS="-D warnings" cargo doc --offline --workspace --no-deps`、`cargo test --offline --workspace`（`535 passed, 0 failed, 3 ignored`，其中 `harn-desktop` `43/43` 含 5 项 `streaming_tests`）、`harn-daemon`/`harn-cli` 未检出 GPUI/Metal/wgpu 依赖，以及 macOS `27.3` `arm64` Release 采样（1380×880，`HARN_DESKTOP_REPLAY_MS=28`，44 事件：`baseline` 108.1 MB；`replay` 114.9 MB / `apply_p50=7µs` / `p95=17µs` / `max=70µs` / 实例化 5 个视图；`stress-1000` 117.5 MB / `apply_p50=19µs` / `p95=34µs` / `max=115µs` / 实例化 5 个视图；纯命名清理后未重跑 Release 采样）。macOS 人工初步体验未发现功能问题。D0.4（`0430dcd`）已完成结构化 `DiffDocument`（严格 Git unified patch 序列化、控制字符 `\ooo` 八进制转义、二进制/截断/空文件 notice、`DiffFileMeta` 先写优先统计保留）、`gpui-kit` 虚拟化 `Diff` 面板（`Unified`、`soft_wrap = false` 横向滚动、滑动 `sticky_header`）、`DiffSelectionKind::SingleSide { anchor_path, .. }` 双侧锚点与 200 行批注跨度上限、`INLINE_DIFF_MAX_LINES = 20_000` 词级行内 Diff 自动降级（降级先设 `None` 再 `set_files`，恢复先 `set_files` 再设 `Some(Word)`）、`typescript`/`javascript` 归一化 4 色高亮、窄窗口 Stage/Diff 顶栏截断防护、尊重 `window.default_prevented()` 的焦点保护、默认关闭且仅限调试构建的 `driver` feature，以及 50,000 行 Diff + 1,000-Turn + 后台刷新样本。**校验与采样**：已通过 `cargo fmt --check`、`cargo clippy --offline --workspace --all-targets -- -D warnings`、`cargo clippy --offline -p harn-desktop --features driver --all-targets -- -D warnings`、`RUSTDOCFLAGS="-D warnings" cargo doc --offline --workspace --no-deps`、`cargo test --offline -p harn-desktop`（`61 passed, 0 failed`）、`cargo test --offline --workspace`（`553 passed, 0 failed, 3 ignored`）、`cargo build --offline --release -p harn-desktop`；`harn-daemon`/`harn-cli` 未检出 GPUI/Metal/wgpu 依赖。macOS `arm64` Release 采样（`1380×880`，`/usr/bin/time -l`，启用 `INLINE_DIFF_MAX_LINES = 20_000`）：`diff-small`（4 文件 / 120 行，`inline_diff=Some(Word)`）`parse_us=110` / Peak RSS `116.2 MiB` / Peak Footprint `150.1 MiB`；`diff-stress`（31 文件 / 50,000 行，`inline_diff=None`）`parse_us=16,871` / Peak RSS `223.0 MiB`（降级前 `225.5 MiB`）/ Peak Footprint `256.8 MiB`（降级前 `259.2 MiB`）；`stress`（1,000 轮 + 50,000 行 + `HARN_DESKTOP_REPLAY_MS=28` + `HARN_DESKTOP_DIFF_REFRESH_MS=800` × 5，`inline_diff=None`）初始 `parse_us=17,344` / 刷新 `parse=24.1–40.2 ms` / `apply=28.0–44.8 ms` / 回放 `p50=15µs` / `p95=38µs` / `max=80µs`（`materialized_turn_views=5`、`following_tail=true`）/ Peak RSS `319.3 MiB`（降级前 `316.7 MiB`）/ Peak Footprint `309.2 MiB`（降级前 `329.1 MiB`，下降 `19.9 MiB`）。`GPUI_KIT_DRIVER` 原生 macOS Metal 2x Retina 截图实测（调试构建 `--features driver`）已目检 Dark/Light 主题、文件折叠、滑动 `sticky_header`、横向滚动、跨行 `Shift+Click` 选区、50k 流式+刷新并发键入、`1020×720` 与 `820×600` 折叠侧栏顶栏及 `.ts` 4 色高亮。D0.5（`4a36cdd`，CI [run 50754205183](https://github.com/boluochoufeng/harn/actions/runs/50754205183)）：在 `ubuntu-latest` 启用全量 `--workspace`（含 `harn-desktop`），已实测安装最小 apt 构建依赖 `clang libclang-dev pkg-config libfontconfig1-dev libfreetype-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev`（`wayland-sys` 用 `dlopen`、`ash` 用 `loaded`、`khronos-egl` 用 `dynamic`，构建期无需 `libwayland-dev`/`libvulkan-dev`/`libegl-dev`），并补充 `ime_tests` 非 macOS 组合态按键（`ctrl-y`/`ctrl-h`/`ctrl-backspace`/`ctrl-delete`）。`Rust (Linux)`（job `156617837457`，`9m39s`）依次通过 `cargo fmt --check`、`harn-daemon`/`harn-cli` 图形依赖隔离检查、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`RUSTDOCFLAGS=-D warnings cargo doc --workspace --no-deps --locked` 与无显示 `cargo test --workspace --locked`（`557 passed, 0 failed, 3 ignored`，其中 `harn-desktop` `61 passed, 0 failed` 含上述非 macOS IME 分支）；`Rust (macOS)`（job `156617837248`，`3m54s`，`553 passed, 0 failed, 3 ignored`）与 `Web`（job `156617837581`，`42s`）同步通过。**遗留项与缺口**：① 动效体验——流式新字渐显（`TextViewMotion` 当前默认关闭）、`WorkRail` 运行态图标旋转与折叠/展开过渡、`Jump to latest` 平滑滚动等微动效待后续统一打磨；② 实机观测补充——滚动叠加输入并行 GPU 帧耗时直方图、长历史快速滚动穿越数百 Turn 后的内存增长趋势；③ D0.4 未在实时窗口单独实测项——macOS 原生 `WindowControlArea::Drag` 标题栏拖拽、`collapse-file` 与 hunk `expand` 按钮实时鼠标点击（已有无头测试断言 `collapse-file` 不抢焦）、真实 OS 中文输入法候选窗组合态，以及截断/空文件 notice 排版截图（已有无头 `find_by_label` 可见性断言）；④ Linux 图形会话（暂缓）——当前聚焦 macOS 桌面端与 Web，Linux Wayland/X11 实机窗口渲染、IBus/Fcitx5 中文输入法组合态、系统剪贴板与 GPU 帧耗时未实测，留待后续补齐。 |
| D1 | 已完成（已合入 main，macOS 本地与驱动实测及 Linux/macOS/Web CI 均通过；Linux 图形实机暂缓；下一步 D2） | **D1.1（`c6a7028`）**：`crates/harn-client` 落地 socket 路径解析（`override` → `HARN_SOCKET` → `$HARN_HOME/run/harnd.sock` → `$HOME/.harn/run/harnd.sock`）、受限 NDJSON 读写、合并超时与 `system.hello`（`ClientKind::Desktop`）/ `system.status`、`ClientError`/`ClientErrorCategory` 与 `ProtocolVersionMismatch`、非阻塞 `Drop` + 异步 `close()`，通过 `16/16` 测试（`6` 单测 + `10` 集成）；前置 Issue #30 / PR #31（`e69b0a4`）解耦 `internal.worker_bridge_hello` 与 `ClientKind::Web`。**D1.2（`dade550` / `44fdc14`）**：`apps/desktop` 新增 `daemon/{state,bridge}`（命名 `"harn-daemon-io"` 线程 + `current_thread` Tokio 运行时独占 `DaemonClient`、`poll_fn` 优先响应取消/断开/退出、`150ms` 限时关闭 + 非阻塞 `Drop` + `on_window_closed`/`on_app_quit`/`on_release` 清理；失败时主动关闭旧连接避免错配状态），接入侧栏 `Local` 状态点与常驻 Daemon 摘要卡、底部设置按钮/`Mod+,`/菜单切换中心区完整 `Daemon Status` 诊断页（展示 `socket`、`harnd_version`、`host_os`/`host_arch`、`latest_event_seq`、`active_turns`、`focus_counts`、`memory_rss_bytes`、`cgroup_available` 与分类错误/版本不匹配/RPC code 告警，窄屏下顶栏操作组自动换行且各切换动作维持有效焦点归属）；随后于 `e3396e9` 将 `apps/desktop/src` 重组为 6 个无环领域模块（`ui`/`review`/`fixtures`/`daemon`/`conversation`/`workbench`）并从 `WorkbenchView` 拆出 `ConversationState`、`ReviewState` 与 `DaemonController`（`daemon` 收口为 `bridge`/`controller`/`state`/`view`）。**校验与实测**：`main` @ `e3396e9` 本地通过 `cargo fmt --check`、`cargo clippy --offline --workspace --all-targets -- -D warnings`、`cargo clippy --offline -p harn-desktop --features driver --all-targets -- -D warnings`、`RUSTDOCFLAGS="-D warnings" cargo doc --offline --workspace --no-deps`、`RUSTDOCFLAGS="-D warnings" cargo doc --offline -p harn-desktop --no-deps --document-private-items`、`cargo test --offline --workspace --locked`（`582 passed, 0 failed, 3 ignored`，其中 `harn-client` `16/16`、`harn-desktop` `74/74` 含既有 `61` 项 + `daemon::state` `3` 项 + `daemon::bridge` `2` 项 + 跨平台无头 `workbench::tests::daemon` `8` 项）、Web 校验（`typecheck`、`15 test files / 245 passed`、`build`）、`harn-daemon`/`harn-cli` 无图形依赖且 `harn-client` 无 `gpui*`/`harn-daemon`/`harn-cli`/`anyhow`；远端 CI [run 50964047024](https://github.com/boluochoufeng/harn/actions/runs/50964047024)（`main` @ `e3396e9`）中 `Rust (Linux)`（`586 passed, 0 failed, 3 ignored`）、`Rust (macOS)`（`582 passed, 0 failed, 3 ignored`）与 `Web`（`npm ci`/`typecheck`/`test`/`build`）全部通过；macOS 隔离目录 `env -u HARN_WS_LISTEN` 真机实测 `harnd` + `harn status` + `GPUI_KIT_DRIVER` 实机交互与截图（D1.2 落地时实测 `1380×880` 与 `820×540` 窄窗，合入 `e3396e9` 后再次完成隔离 `harnd` + `harn status` + `harn-desktop --features driver` 实机连接态/Refresh/断线与退后存活核对）。**未实测与缺口**：Linux 图形实机交互继续暂缓；真实 `harnd` 版本不匹配/超时/EOF 与服务端 JSON-RPC 业务错误由无头 mock socket 覆盖未对真机进程注入故障；`harn-desktop` Release 构建与原生菜单栏点击未在 D1.2 单独重测；`1380×880` 默认宽度下状态页副标题仍折为两行（`820×540` 下标题区独占行宽单行展示且按钮自动换行）。 |
| D2 | 已完成（D2.1/D2.3 已提交，D2.2 本地实测与门禁通过；Linux 图形实机暂缓） | **D2.1**（`67c17ff`）：[共享客户端](../../crates/harn-client/) 升级并发多路复用 RPC、有序通知流与全量类型化方法（补充 `NotificationReceiver::queued_len` 只读队列边界），`50/50` 测试通过。**D2.3**（`14c0a3d`）：CLI 迁移至共享 `harn-client`、移除重复客户端实现、支持并发 `--follow`，`62/62` 测试通过（含 12 项[跟随回归测试](../../crates/harn-cli/tests/cli/follow.rs)）。**D2.2**（`7516427`、`bf849ed`）：① 纯领域层 `apps/desktop/src/catalog`（无 GPUI/Tokio 依赖）落地原子投影、Lag 重同步暂存、工作区防环 DFS 树与 BFS 子树、同工作区 Worker 缩进、三套独立注意力优先级、每工作区线程记忆与单槽 `JumpOrigin`、删除冻结范围与 10 项线程删除阻塞校验；② 会话化 `DaemonBridge`（`SessionGen`/`DaemonOpId`、建连统一订阅、写操作响应前有限排空前置通知、背压保留、业务 `ClientError::Rpc` 不断连、断线保留最后完整 Catalog 进入离线只读态）；③ 显式 `HARN_DESKTOP_SCENARIO` 隔离 Live 与 Fixture，Live 侧栏与共享 `StageHeader` 切真、不挂载可编辑 Composer、Diff 默认折叠；④ 窗口级共享 IME 组合守卫（`ui/input_guard.rs`，拦截组合态 `Escape` 避免穿透关窗）、`Mod+K`/`Mod+J`/`Mod+[`/`Mod+Shift+N`/`Mod+1..9`、命令面板与全套生命周期弹窗（Add Project 含内嵌 `fs.list_dir` 目录浏览与可选 `base_ref`、New Workspace 含 300ms 预检防抖与 `-32011 BranchInUse` 跳转、Remove Project/Workspace 含 `-32013` 差异重确认与 `-32010` Force 授权失效、Delete Thread 含阻塞与警告）。**校验与实测**：macOS `arm64` 本地离线通过 `cargo fmt --check`、`cargo clippy --offline --workspace --all-targets --locked -- -D warnings`、`cargo clippy --offline -p harn-desktop --features driver --all-targets --locked -- -D warnings`、`RUSTDOCFLAGS="-D warnings" cargo doc --offline --workspace --no-deps --locked`、`cargo test --offline --locked -p harn-client`（`50 passed`）、`cargo test --offline --locked -p harn-desktop`（`118 passed`，含 22 项无头 GPUI 生命周期/导航/IME/焦点回归）、`cargo test --offline --workspace --locked`（`674 passed, 0 failed, 3 ignored`），以及 `harn-daemon`/`harn-cli` 无图形依赖、`harn-desktop --features driver` 不引入 `harn-daemon`。**跨端真机实测**（macOS `arm64`，隔离目录 `env -u HARN_WS_LISTEN` 启动真实 `harnd` + `harn` CLI + `harn-desktop --features driver`）：实测空态无样例残留、CLI 新增项目/嵌套工作树（含 L 形连接线）/多 Provider 线程实时同步且无重复插入、桌面端经 `fs.list_dir` 添加项目并自动选中、真实 `-32011 BranchInUse` 冲突跳转、`Mod+1..2` 与 `Mod+K` 开关、CLI 与桌面双向删除空闲线程、打开删除子树确认窗期间 CLI 并发新建子工作树实时刷新范围差异并清理磁盘目录、真实 `-32010 DirtyWorkspace` 在 `820×540` 窄窗禁用 Force 直到勾选后完成磁盘清理、`Mod+B` 折叠/重开侧栏与面包屑、真实 `harnd` 退出后保留离线只读态并经 `Reconnect` 恢复、关闭桌面后 `harn status` 仍正常；并通过 8 张 `GPUI_KIT_DRIVER` 2x Retina 截图目检 Dark/Light 与 `1380×880` / `820×540` 排版。**未实测与缺口**：真实系统级 macOS 中文输入法候选窗在各弹窗输入框中的手工按键交互未做人工真机点测（已由无头 `replace_and_mark_text_in_range` 组合态测试覆盖）；`-32013 WorkspacesChanged` 服务端拒单往返竞态（含 `A → B → A`）由可控 Socket 无头测试覆盖，真实 `harnd` 跨端链路中由于推送即时到达主要实测了弹窗内实时范围变更与重确认；Linux 图形实机、Windows 平台及远端 GitHub Actions CI 尚未运行。 |
| D3 | 已完成 | `96cd86e`、`51de12c` 实现双向历史分页、按回合投影、增量合并、阅读锚点、检索及有界重连补页。可控 Socket 和无头 GPUI 回归覆盖历史前插、流式更新、跨线程阅读、重连及已读状态同步。macOS 使用隔离的 `harnd`、CLI 和 `harn-desktop --features driver` 采集 6 张 2× Retina 截图，检查 Dark / Light 的 `1380×880` 与 `820×540` 布局、WorkRail、代码与文件变更、搜索、断线时保留历史和展开抽屉、窄屏面包屑及导航轨隐藏。Linux 图形实机仍待验收。 |
| D4 | 已完成（D4.1 `5524589` / D4.2 `9b2a7bd` / D4.3 `b164546`；macOS 本地门禁、隔离真机单 Agent 回合及 Metal 2× Retina 实机验收通过；Linux 图形实机与远端 CI 待补） | **D4.1**（`5524589`）：协议与存储新增 `ClientRequestId`、`client_requests` 表（`0001_init.sql`）、`thread.reconcile_request` 原子请求封口与 `CancelTarget` 精确取消（保持 `PROTOCOL_VERSION = 1`，同步更新 `harn-client`、`harn-cli` 与 `apps/web`）；桌面端落地 Provider 健康/模型探测、`NewThreadCanvas`（`DiffDetail::Summary`）、共享 Live/Fixture `ComposerView`（附件、长粘贴、`@` 提及、`↑` 召回、`/handoff` 守卫）、单 `TextView` 选区浮条（`Quote`/`New tab`/`Copy`）、断线核对恢复与 650ms 双击 `Escape` 取消。**D4.2**（`9b2a7bd`）：落地 `InlineDecisionCard`（4 类 `ApprovalAction`、提案 Diff 抽屉、`ToolReviewNote` 与原生选项）、`QuestionDock`（Step/All/Collapse、`required`/`QuestionConstraint` 校验、`is_secret` 遮蔽输入与跨线程清理）及 `QueueBand`/`Queue next`（`revision` 并发锁与内联冲突保留）。**D4.3**（`b164546`）：保持 W1 范围（不新增手工派发 UI），落地纯 Rust `worker` 领域层与 `CatalogState` 按批次代次防竞态、`WorkerBatchCard`/`WorkerBrief`/`WorkerWake`、`LiveReader::invalidate` 单行重测、`WorkerStatusBar`、`worker.cancel`/`worker.wake_now`（按 `retry_parent_turn_id` 逐条确认）/`worker.stop_all`（范围二次确认）及跨工作区两页回翻精确 Turn 跳转与 `Mod+[` 恢复。**校验与实测**：macOS `arm64` 本地离线通过 `cargo fmt --check`、`cargo clippy --offline --workspace --all-targets --locked -- -D warnings`、`cargo clippy --offline -p harn-desktop --features driver --all-targets --locked -- -D warnings`、`RUSTDOCFLAGS="-D warnings" cargo doc --offline --workspace --no-deps --locked`、`cargo test --offline --workspace --locked`（**839 passed / 0 failed / 3 ignored**，其中 `harn-desktop` **271 passed**）及 Web 门禁（`typecheck`、`17 files / 252 passed`、`build`，D4.1 后无 Web 变更）；`harn-daemon`/`harn-cli`/`harn-client` 无图形依赖，`harn-desktop` 不依赖 `harn-daemon`。实机验收覆盖：D4.1 隔离真机 `harnd` + 宿主机真实 `codex`（`GPT-6.3-Astra`）首轮创建/流式/落库与 6 张 2× Retina 截图；D4.2 与 D4.3 可控 Harn v1 Socket + `harn-desktop --features driver` 共 9 张 2× Retina 截图（覆盖 Dark/Light、`1380×880` 与 `820×540` 窄窗、审批/追问/队列冲突/Worker 批次/范围确认框/跨区跳转及线协议载荷断言）。**未实测与缺口**：真实 `harnd` 下经真实多 Agent 调用 `mcp-worker-bridge` 触发子进程 Worker 派发与自动唤醒尚未端到端联调（当前由可控 Socket 实机与无头集成测试、`harn-daemon` 既有 Worker 测试分别覆盖）；Linux 图形实机、Windows 与远端 GitHub Actions CI 尚未运行。 |
| D5 | 已完成（`f3fc338`、`f36059e`；macOS 本地门禁、隔离 `harnd` 实机与 Metal 2× Retina 截图验收通过；Linux 图形实机与远端 CI 待补） | **协议、存储与后端（`f3fc338`）**：维持 `PROTOCOL_VERSION = 1`（无旧版兼容层），将 `diff_annotations.revision` 与 `annotation_batch_receipts` 并入单文件 `0001_init.sql`，移除已被原子回执取代的 `Store::mark_annotations_sent`；落地 `revision` 乐观并发（`-32014`）、`ExpectedAnchor`（`-32015`）与 `AnnotationReanchor`、`LaunchReceipt` 请求分流与跨表排他、`annotation.reconcile_batch` / `annotation.settle_batch`、必填 `pending_batches`，同步刷新 `harn-client`、`protocol.ts` 与 `apps/web`。**桌面端（`f36059e`）**：落地无环纯审阅领域层（三身份路径映射、双侧保守定位、单轮补丁逐条解析与请求水位线）、稳定实体池行内 `Textarea` 编辑器、实时 `Working tree` / `Against base` Diff 与 `OpenIntent` 计划器、窄窗 `Overlay` / `Docked` 自适应布局与 D4 已读门控、`ReportedEdits`/`WorkRail` 联动、序列化 CRUD/冲突恢复/锁定重锚、显式冻结批量确认弹窗（含空工作区新建线程与 Manual chips）、跨窗口 `pending_batches` 结算、`ReturnStack` 统一返回栈与 `TurnJumpTarget` 严格 `UserMessage` 跨页回链及 `QuestionDock` Diff 焦点隔离。**自动化门禁**：macOS `arm64` 离线通过 `HARN_UPDATE_TS=1 cargo test --offline -p harn-protocol --locked`（38 passed）、`cargo fmt --check`、workspace 与 desktop `--features driver` Clippy、严格 Rustdoc、`cargo test --offline --workspace --locked`（**918 passed, 0 failed, 3 ignored**，其中桌面 **340 passed**）、依赖隔离检查及 Web 门禁（`typecheck`、**17 files / 254 passed**、`build`）。**实机验收**：隔离 `harnd` + 真实 Git 仓库验证单文件建库、无能力协商干净 v1 握手、`New`/`Old` 创建、`-32015`/`-32014` 冲突拦截、重启持久化及 `annotation.list(live)` 恢复；`harn-desktop --features driver` 连接隔离 `harnd` 与可控 Harn v1 Socket 采集并逐张目检 6 张 macOS Metal 2× Retina 截图（Dark/Light、`1380×880` 停靠面板与批量确认弹窗、`820×540` 窄窗 Overlay 抽屉、未决批次与 `Detached` 区块、跨线程 `Inspect Turn` 与 `Back` 返回及目标定位横幅）。**未实测与缺口**：真实外部 Agent 账号多轮联调、系统级 macOS 中文输入法候选窗手工点测、Linux 图形会话、Windows 与远端 GitHub Actions CI 尚未运行。 |
| D6 | 已完成（PR 1–7，macOS Apple Silicon 试用包独立审阅、构建、校验与干净环境 T0–T9 端到端验收通过，**全程 2,856 ms**。Developer ID 签名、Apple 公证及 Linux 图形实机待验证） | **守护进程与桌面启动**。PR 1（`d4b1977`）新增 `harn-paths`、`DaemonIdentity`、数据目录锁与 `--log-file` 滚动日志。PR 2（`af73f63`）落地原子 `AdmissionState`、仅限 Unix Socket 的 `system.shutdown` 与 `harn daemon stop`。PR 3（`85c8200`）实现 `harn-client` 的 `EnsureRunning` 自动拉起、macOS `LaunchEnvCache`、根视图居中 Settings 弹窗、`DesktopPrefs`、原生菜单与 Dock 重开窗口。**账号与首次使用**。PR 4（`42df14e`）统一 `DriverDescriptor` 与 TS `DRIVER_DESCRIPTORS`，重写 `0001_init.sql` 并新增 `provider_quotas`，落地 `provider.update_instance` CAS（`-32016`）、保留凭据的 `remove_instance` 与 `removal_impact`、单账号 `probe_health` / `refresh_quota`、`discover_drivers`、`AuthGuidance` 及服务端额度刷新定时器。PR 5（`f409f76`，关闭 #9）拆分桌面端 `ProviderDiscovery` 与 `WorkspaceBrief`，实现 Settings 的 `Providers` / `Workers`、由当前状态推导的 Onboarding、`DraftAccount` 与 `QuotaHud` 弹层。PR 6（`84952ac`）接入外部编辑器，通过 `DiffFileKey` 与 `canonicalize` 校验路径位于工作区内，完善 IME、焦点与菜单，剥离 Release 构建中的测试样例。**构建与分发**。PR 7 前清理旧版兼容逻辑及无用适配代码（`a65b572`），CI run `5174040` 的 Linux、macOS、Web 全部通过（7m09s）。PR 7 新增 `apps/desktop/packaging/macos/`，CI 扩展至 `harn-client` 图形依赖隔离与无 Web 产物的桌面 Release Clippy，补充 [Linux 指南](../desktop-linux.md) 并更新中英文 README。**发布包校验**。`CARGO_OFFLINE=1 apps/desktop/packaging/macos/build-macos.sh` 生成 `Harn-0.1.0-macos-arm64.zip`（约 30 MiB，`arm64`，ad-hoc 签名，未启用 `driver`，无 `apps/web` 产物）。`apps/desktop/packaging/macos/verify-macos.sh dist/macos/Harn-0.1.0-macos-arm64.zip` 通过 `plutil -lint`、严格文件白名单、Release 二进制字符串检查（无 `HARN_DESKTOP_SCENARIO` / `GPUI_KIT_DRIVER`）、`lipo -archs`（仅 `arm64`）、由内向外签名后的 `codesign --verify --deep --strict`、`otool -L`（仅系统库，`harnd` / `harn` 无 GUI 框架）、`SHA256SUMS`、`cargo tree` 隔离（`harn-daemon` / `harn-cli` / `harn-client` 无 GUI 依赖，`harn-desktop` 不依赖 `harn-daemon`）及内置守护进程启动与桌面退出后存活冒烟测试。**干净环境发布包实测（#12）**。macOS Apple Silicon 上隔离 `HARN_HOME` 与 `HOME`，确认精简后的 `PATH` 无 `cargo` / `rustc` / `node` / `npm`，未启动 Web 服务器，使用 `git 2.54.0` 与宿主机 `codex` / `agy` CLI。**T0** 解压 `.zip` 并校验 `SHA256SUMS`（**277 ms**）。**T1** 启动 Release `Harn.app`，自动拉起内置 `harnd`（`launch_origin=desktop`，创建 `logs/harnd.log`，**778 ms**）。**T2** 真实 RPC `provider.discover_drivers` 发现 `codex 0.180.0-alpha.5.1` 与 `agy 1.6.2`，`qwen` / `cursor` 返回 `not_installed`（**89 ms**）。**T3** 添加托管账号，`provider.probe_health` 返回隔离 `CODEX_HOME` 的结构化登录指引 `AuthGuidance`（**94 ms**）。**T4** 添加 Git 仓库、创建子工作树、修改及新增文件，获取完整 `workspace.diff`（`files=2 +2 -1`，**264 ms**）。**T5** 创建线程，`provider.removal_impact` 确认 1 个引用线程阻止移除账号（**48 ms**）。**T6** 终止 `Harn.app`，独立 CLI `harn status --json` 连回相同的 `daemon.instance_id`（**28 ms**）。**T7** 重开 `Harn.app`，复用原 `harnd`，`instance_id` 不变且未重复拉起（**1,062 ms**）。**T8** 删除线程，执行 `provider update`、`provider rm`，磁盘上的托管凭据标记仍完整（**27 ms**）。**T9** `harn daemon stop` 完成空闲停机并移除 Socket（**45 ms**）。分步耗时合计 2,712 ms，端到端实测 **2,856 ms**。**首次使用阻力与未实测项**。下载的 ad-hoc 试用包仍需手动绕过 macOS Gatekeeper 拦截，确认来源可信后可右键 → 打开或执行 `xattr -dr com.apple.quarantine Harn.app`。Developer ID 签名与 Apple 公证尚待配置和验证。隔离 `HOME` 已覆盖 CLI 发现、未登录时的 `AuthGuidance`、仓库、工作树、Diff、线程与守护进程生命周期及保留凭据的账号移除。该环境下的交互式云端 OAuth 登录和真实云端 LLM 回合、带 `com.apple.quarantine` 的应用在 Finder 中双击启动、Linux Wayland / X11 图形实机（IBus / Fcitx5 / `xdg-open`）以及 Linux / Windows 可分发安装包仍待验证或交付。 |
