# Harn 多客户端架构与状态归属

> **已采纳 · 2026-12-18**（现状同步：2026-12-23）　[系统架构](harn-architecture.md) · [实施路线图](harn-roadmap-and-agents-guide.md) · [对话交互](harn-conversation-ux-spec.md)

**每个执行环境由一个独立的 `harnd` 管理。** 客户端通过 RPC 提交用户意图，根据服务端返回的数据和推送事件生成界面或命令行输出。关闭窗口、退出 CLI 或断开连接都不表示取消任务。取消正在执行的回合需要显式请求。

## 1. 客户端定位

| 客户端 | 当前状态（2026-12-23） | 长期职责 |
| --- | --- | --- |
| Desktop · `apps/desktop` | GPUI + GPUI Kit 原生工作台通过 `harn-client` 连接本地 `harnd`。支持项目与线程导航、只读实时对话、历史分页与搜索、可见结果已读确认。断线后保留已加载的历史与阅读位置，连接中断时有限次自动重连，按线程补齐缺失事件。 | 后续接入消息发送、审批与提问回复、Worker 操作和工作区 Diff 审阅。 |
| Web · `apps/web` | 已有 React + TypeScript 工作台，可连接本机 `harnd` | 长期保留现有会话、工作区和审阅能力，逐步优化窄屏交互、跨设备查看与移动审批。 |
| CLI · `crates/harn-cli` | 已有 `harn` 命令（含 `worker`）、`--json` 和 `thread send --follow` | 保持轻量，服务终端操作、脚本自动化和无头环境诊断。按实际需求增加命令。 |

三个客户端共享业务规则，功能入口按场景取舍。例如最终审批结果必须一致，桌面快捷键、手机布局和 CLI 参数可以分别设计。Web 和 Desktop 均直接连接守护进程，无需执行 `harn` 命令。

## 2. 通信与依赖

下图展示目标运行方式。方括号内的 `harn-client` 编译进各自的 Rust 进程，不增加服务或 IPC 跳转。

```text
GPUI Desktop [harn-client] ── Unix Socket ──────────┐
harn CLI     [harn-client] ── Unix Socket ──────────┼── harnd ── Agent / Git / Turso
React Web                  ── 回环 WebSocket（可选）─┘
```

- [`harn-protocol`](../../crates/harn-protocol/src/lib.rs) 是 RPC 方法、DTO、通知、错误和帧格式的唯一契约。Rust 直接使用协议类型，Web 使用 `ts-rs` 生成的 [TypeScript 绑定](../../apps/web/src/generated/protocol.ts)。新增协议先在这里定义。
- **Desktop 和 CLI 共用 [`harn-client`](../../crates/harn-client/src/lib.rs)。** 共享库负责 Unix Socket 路径解析、连接与握手、受限 NDJSON 帧、并发 RPC 响应匹配和有序通知。[CLI 会话](../../crates/harn-cli/src/daemon.rs) 负责连接收尾和错误提示，[命令处理](../../crates/harn-cli/src/main.rs) 负责输出和退出行为。重连时机、草稿恢复、界面更新由各应用决定。
- **各端独立构建与发布。** `harn-client` 依赖协议，不依赖 GPUI、CLI 或 daemon 实现。Desktop 通过 RPC 请求 Agent 执行和工作区变更。只有 `harnd` 直接打开 Harn 数据库。单独构建 `harnd` 和 CLI 不引入图形栈，Desktop 的构建不要求先构建 Web。
- **Web 保留自己的传输层。** 当前 [Vite](../../apps/web/vite.config.ts) 将同源 `/ws` 代理至按需开启的回环 WebSocket。跨设备访问仍需单独设计认证、授权、加密传输与设备撤销。桌面 SSH 转发和浏览器远程访问分别规划。
- **Worker Bridge 独立授权。** Agent 通过 [`harnd mcp-worker-bridge`](../../crates/harn-daemon/src/mcp_bridge.rs) 访问受限工具，继续沿用会话身份与授权边界。

## 3. 如何决定逻辑放在哪里

`harnd` 调用领域模块校验操作、执行变更，并向各端发布结果。客户端可以根据最近收到的状态提供提示，最终结果以服务端为准。

| 场景 | `harnd` 及其领域模块 | 客户端 |
| --- | --- | --- |
| 会话与权限 | 驱动能力、回合状态、审批校验、排队与 Worker 唤醒 | 模型选择器、审批表单、输入草稿、操作反馈 |
| 对话与实时流 | 持久化事件、实时增量、恢复快照、已读状态与注意力计数 | 按 Turn 分组、Markdown 排版、逐帧显示、选区与滚动锚点 |
| 工作区 | Git 操作、删除条件、子工作区快照校验、生命周期通知 | 侧栏树、当前选项、折叠状态与确认弹窗 |
| Diff 与批注 | 结构化 Diff、批注存储、锚点有效性、批量发送 | 行范围选择、高亮、跳转定位、过期提示 |
| 账号与用量 | 账号隔离、模型与配额信息、Token 账本、Worker 派发权限（`allow_as_worker`）与实例系统指令 | Provider / Workers 设置表单、用量展示、CLI 格式化 |

例如，用户在 Web 选择连同子工作区一起删除，并在确认框中看到待删除列表。若桌面端此时新建了子工作区，Web 提交的 `expected_descendant_ids` 就与实际集合不符。`harnd` 返回 `-32013`，Web 应刷新列表并请用户重新确认，避免自动重试误删新增的工作区。

## 4. 从通知恢复一致的视图

原生端接入时遵循现有 [RPC 服务端](../../crates/harn-daemon/src/rpc.rs) 的顺序约定。可对照 Web 的 [会话启动与重同步](../../apps/web/src/state/workbenchController.ts) 和 [线程流管理](../../apps/web/src/state/threadStreamStore.ts)。

1. **先接收通知，再等待订阅成功。** 首帧发送 `system.hello`。在发出 `system.subscribe_events` 前准备好通知接收路径。服务端先回放事件、发送投影和实时流快照，以 `projection.snapshot_end` 结束这批数据，随后才返回订阅响应。其他并发请求按 ID 匹配响应。
2. **完整提交快照。** 初次订阅完成后展示工作台。运行中收到新的全局 `catalog.snapshot` 时，暂存本批投影，直到 `projection.snapshot_end` 再一起应用，清理已删除线程的选择和缓存。连接中断时丢弃未完成的快照。
3. **区分历史与实时文本。** `after_seq` 只覆盖持久化事件。历史内容可通过 `thread.events` 分页读取。活跃回合按 `thread.stream_snapshot` 重建，再合并 `thread.stream_delta`。实时增量不占用 `EventSeq`，不能单靠事件游标恢复。
4. **断线后核对操作结果。** 发送消息后若连接中断，服务端可能已接受请求。客户端先对照历史和当前状态确认结果，避免盲目重发造成重复回合。

## 5. 跨端验收

同一功能优先用一组协议样例验证各端的业务结果。渲染、键盘、触摸和终端输出分别按平台验收。

| 操作 | 预期结果 |
| --- | --- |
| CLI 发送任务，执行期间关闭并重开桌面窗口 | 原回合继续执行。桌面端恢复历史与当前输出，既不丢失也不重复追加。 |
| Web 处理一条待审批请求，桌面端仍停留在旧表单上 | 已处理的审批不会再次执行。桌面端根据最新状态移除旧表单。 |
| CLI 删除空闲线程，Web 和桌面端分别选中了该线程 | 两端都清理失效标签和缓存，其他线程的本地草稿保持独立。 |
| 一个客户端切换工作区、滚动或调整面板 | 其他客户端保持自己的选择、阅读位置和布局。 |

桌面端里程碑见[路线图 Track D](harn-roadmap-and-agents-guide.md#track-d)，实施任务与验收步骤见 [GPUI 桌面端开发计划](harn-gpui-plan.md)。原生移动端、共享 WASM 投影层和桌面内嵌 Preview 的具体实现留待需求与原型验证。
