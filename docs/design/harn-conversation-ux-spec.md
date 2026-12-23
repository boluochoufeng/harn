# Harn 对话交互与页面展示规格书（Conversation UX Spec）

> **关联规格**：[harn-mvp-spec.md](harn-mvp-spec.md) · [harn-architecture.md](harn-architecture.md) · [harn-agy-acp-plan.md](harn-agy-acp-plan.md)
> **版本**：v2.2（定稿 · 2026-12-12；Phase 1 / 2 / 3A 已落地 · 2026-12-13；流式隔离对齐 `add78d6` · 2026-12-15；试用反馈 UX 打磨切片 1–3 落地 · 2026-12-16；对齐 `87ab4e3` 补记 `W1`/PR 1/PR 2 并标注 `⏳` 现状偏离 · 2026-12-17；现状对齐 `QuestionDock`、移除流式尾光标、`W2` Worker UI 与多实例 Side Panes · 2026-12-20）
> **读者**：前端/桌面开发、Rust 后端开发与辅助开发 Agent

---

## 1. 产品定位与 5 条刚性原则

Harn 是**多工作区 / 多 Agent 并行工程工作台**，而非通用聊天机器人。对话舞台的设计单元不是孤立的消息气泡，而是完整的 **`Turn` 闭环**：

> 发起诉求 → 持续可见的执行与思考 → 必要的人机审批/追问 → 清晰可读的交付结论 → 核查本轮改动或发送 Diff 批注 → 下一轮对话。

### 5 条核心原则
1. **作用域诚实（Place First）**：Workspace 决定可变更代码，Thread 决定 Agent、会话与草稿，Inspector 展示工作区共享 Git 状态。**严禁将工作区全局 Diff 伪装成单次 Turn 的产物**。
2. **阅读权优先（Reading > Updates）**：用户始终掌控焦点、文本选区、展开态与滚动位置。后台流式输出不得抢滚动条、不得强制折叠用户已打开的步骤。
3. **过程与结论分层（Process vs Deliverable）**：执行中突出当前步骤与进展；完成后将过程折叠为一行耗时，让最终答复（`final_answer`）成为视觉主角，并保留按真实时间线可下钻审计的完整证据链。
4. **即时响应但不造假（Immediate Ack, Evidence-Based Progress）**：点击发送下一帧即给出本地回显；一切状态、耗时、用量、修改计数与完成态严格依据权威事件流，绝不编造假思考、假进度百分比或无分母缓存率。
5. **静置克制，切换顺手（Density by Editing）**：无头像、无左右交错气泡（*⏳ 当前用户提问块仍为右对齐气泡，见 §4.1*）、无重复 Agent 名字、无一事件一大卡片；严格延续 **Warm-Neutral Obsidian / Paper Light** 与 **5 态语义色彩**（[tokens.css](../../apps/web/src/styles/tokens.css)）。

---

## 2. 空间结构与阅读几何

### 2.1 三层稳定空间
1. **顶栏 Orientation（44px，[StageHeader.tsx](../../apps/web/src/components/stage/StageHeader.tsx)）**：
   - 左侧：Thread 标签页（`StatusGlyph` + 短标题 + 1 层子 Worker `CornerDownRight` 缩进 + 并行多 Agent 时弱化 provider 标识 + 数字快捷键 + 紧邻的 `+` 新建按钮）+ 可见更多菜单（Hand Off、New thread、空闲线程删除 `Delete thread...` 等操作，标签右键作快捷）+ `Mod+[` 返回上一来源按钮；侧边栏收起时显示紧凑 `repo / branch`（含远程 host）面包屑。
   - 右侧：`Open`（*⏳ live 模式暂为桌面壳占位提示*）、`Diff · Working tree +N -M`（*⏳ 当前仅显示 `Diff` 与 `+N -M`*）、分屏图标面板入口（与 `+` 新建线程区分；*⏳ 当前新增侧栏按钮仍复用 `+` 图标，仅折叠恢复时显示 `PanelRight`*）。
2. **独立纵向滚动区 Reading（[WorkspaceStage.tsx](../../apps/web/src/components/stage/WorkspaceStage.tsx)）**：
   - 与右侧 Inspector 各自独立滚动；点击对话内文件或批注锚点时联动定位右侧 Diff/Preview，不离开当前阅读流（*⏳ 当前仅 `file`/`diff_note` 胶囊跳转 Diff，`dom` 胶囊与普通 Markdown 链接暂未联动*）。右侧 Inspector（[InspectorPanel.tsx](../../apps/web/src/components/panel/InspectorPanel.tsx)、[useSidePanes.ts](../../apps/web/src/state/useSidePanes.ts)、[LauncherPane.tsx](../../apps/web/src/components/panel/LauncherPane.tsx)）采用持久多实例 Side Panes 模型（`launcher` / `diff` / `preview` / 多实例 `terminal`；隐藏保留挂载、关闭销毁，单面板隐藏顶部 `44px` tablist，附属终端置于右侧面板而非底部）。
3. **底部输入坞 Action Dock（[Composer.tsx](../../apps/web/src/components/stage/Composer.tsx) / [QuestionDock.tsx](../../apps/web/src/components/stage/question/QuestionDock.tsx)）**：
   - 与阅读列**同宽居中**；新建线程、运行中、待审批共用 `Composer` 容器与焦点位置，避免页面切换跳动；存在阻塞式结构化追问时，底部停靠的 `QuestionDock` 替代 `Composer` 渲染（共享顶部 `QueueBand`，断连只读态仍保持可见并禁用输入）。

### 2.2 响应式列宽与字号节奏
- **统一列宽计算**：`NewThreadCanvas`、`TimelineStream`、活跃状态条、提问面包屑、Slash/`@` 菜单、`Composer` 与 `QuestionDock` 共用同一列容器：
  - `width = min(760px, stageWidth - 2 * gutter)`（`>840px` 时 `gutter = 28px`，`680–840px` 时 `24px`，`≤680px` 时 `16px`）。
  - **正文 prose 软上限 `680px`（约 `82ch`）左对齐**；代码块、表格、用户提问块与审批卡片可铺满 `760px`。
  - 打开右侧 Inspector 会把对话区压窄至 `<440px` 时，Inspector 临时以右侧浮层覆盖（带显式关闭与焦点返回；*⏳ 当前关闭浮层暂未恢复焦点，浮层暂未注册 `Esc` 关闭*），不改写用户原有分栏偏好。
- **字号与间距**：
  - 最终回复 `14/23px`（直接落在 `--harn-canvas` 上，不套多余大卡片）；用户提问与输入 `14/21px`；过程叙述 `13/20px`（`--harn-fg-2`，`WorkRail` 轨迹/活动行实装为 `12–12.5px`）；代码块 `12.5–13/20px`（`--harn-code-bg`）；元信息 `12/18px`（`--harn-fg-muted`，`tabular-nums`）。
  - Turn 间距 `32px`（*⏳ 当前为 `40px` / `gap-10`*），提问→执行轨 `16px`，执行轨→结论 `12px`，正文段距 `10px`，同组步骤内 `2px`（`gap-0.5`）。

---

## 3. 开场与首次发送（[NewThreadCanvas.tsx](../../apps/web/src/components/stage/NewThreadCanvas.tsx)）

取消居中通用欢迎页，改为落在首条 Turn 左边缘的紧凑 **Workspace Brief**：

```text
harn / feat/auth                                      ssh dev-box
Working tree · 3 changed files  +41 -8                Open Diff

Review these changes       Run project tests       Trace a symbol…
```

- **真实上下文感知**：展示当前分支/变更名、环境标识（本机或远程 host）与当前比较范围的真实统计；仅在确认有变更时提供 `Review these changes`，干净工作区则换为 `Map this repository`；有未发批注时显示 `Review N notes`。快捷意图仅填入可编辑草稿，绝不自动发送（*⏳ 当前 `Review N notes` 点击直接打开右侧 Diff 面板*）。下方按需显示三类 Provider 就绪提示条（未配置账号 / 驱动不可用 / 未登录）；无可用守护进程、断连重连或空库首次启动由 [StageEmptyStates.tsx](../../apps/web/src/components/stage/StageEmptyStates.tsx)（`StageConnectionBanners` / `StageOnboardingHero`）承接。
- **零白屏首轮过渡**：提交后下一帧 Brief 淡出（80ms；*⏳ 当前直接卸载*）、同一左边缘淡入本地待确认提问块（140ms）并在下方立刻出现活跃状态条（`Creating thread…` / `Sending…`），清空输入框并保留焦点。结合 [runtime/turn/launch.rs](../../crates/harn-daemon/src/runtime/turn/launch.rs) 人工直发先置 `running`、再启动会话并持久化 `user_message` + `turn_started`（队列出队路径则在单事务中原子提交 `running` + `user_message` + 队列变更）的生命周期：
  - 按 `turn_id` / `event_seq`（及可选客户端请求 ID；*⏳ 当前 `ThreadSendMessageParams` 无该字段*）原地对账防重复气泡；
  - 冷启动持久化前失败 → 保留并恢复草稿；持久化后启动失败 → 落为一条失败 Turn，绝不重复回填草稿。

---

## 4. Turn 视觉结构与思考/工具交替规则

### 4.1 用户提问块（Prompt Anchor）
- Web 与 Desktop 统一采用**右对齐紧凑气泡**（`justify-end`、`w-fit max-w-[80%]`，760px 阅读列内上限 `608px`、`--harn-elevated`、圆角 `14px`、`1px --harn-border`、内边距 `10px 14px`），与左侧 Agent 输出及工作轨形成清晰扫视锚点。
- **无常驻 `You + 时间` 标题行**（保留 `sr-only` `"You"` 语义标签），时间（`HH:MM`）与 Copy 按钮停靠在气泡左侧底部并在 hover / 键盘 focus-within 时显现。
- 保留换行、粘贴代码与链接；超过 8 行在发送后自动折叠并提供 `Show all N lines` / `Collapse prompt`（保持首行指令与附件可见）。
- 附带上下文（Diff 批注批次、Preview DOM 选区、文件片段、划词引用、长粘贴）在发送前与发送后复用**同一套结构化胶囊**（最多显 2 个 + `+N more`；*⏳ 当前 `Composer` 发送前上限为 4 个，仅已发送为 2 个*），支持就地展开查验精确内容或直跳来源。其中 `diff_note` 胶囊携带结构化批注引用（`annotation_id`、`scope`、`side`、`start_line`/`end_line`、`hunk_fingerprint` 与锚点代码上下文快照），区分批量发送（`annotation.send_batch`）与手工附加草稿，保留原始代码摘录且避免与正文重复渲染，点击直达 Diff 对应侧与行区间。

### 4.2 单槽位活跃状态条（消灭空白卡死感）
- 整个舞台同时只存在 **1 条 `26px` 活跃状态条**，位于活跃 Turn 末尾正常文档流，同时赋予 `position: sticky; bottom: 0`：
  - 首轮/短对话或跟随时：紧贴在提问或最新步骤正下方，消除大片空白；
  - 向上翻阅历史时：自动吸附在滚动视口底边，点击跳回实时末尾（空间允许时附 `Plan 2/5` 与 `Jump to latest ↓`）。
- 基于真实事件的状态推进（单行：`[状态图标] 动词/对象  ····  28s`）：
  - 本地刚提交 → `Sending…`
  - 后端进入 `running` 但尚无内容 → `Starting <driver>…` → `Waiting for agent · 6s`（静默超 10s 追加 `Last update 10s ago`）
  - 收到 `reasoning` delta → `Thinking · 12s`
  - 工具调用 / 多工具并行 → 单工具直接展示摘要对象（如 `Shell cargo test`、`Edit auth.rs`）+ 耗时 / 多工具展示 `N calls open` + 最新工具摘要（*⏳ 当前 `needs_decision` 审批态短路返回 `Approval needed`，不拼接 `N calls open`*；命令无输出超 10s 追加 `No output for 10s`）
  - 收到 `commentary` → `Updating you`；收到 `final_answer` → `Writing response`；`Thinking` / `Updating you` / `Writing response` 连续静默 ≥ 10s 时，主文案回落为 `Waiting for agent` 并切回旋转图标（保留 `· Last update ... ago`，`running_tool` 保持工具名与 `No output for 10s` 不变）；流式 `MarkdownReply` 不渲染闪烁尾光标，也不创建额外 10s 空闲定时器
  - 待审批 → `Approval needed · Review`（存在阻塞式追问时隐藏 `LiveStatusBar`，由底部 `QuestionDock` 顶栏直接展示 `Clarification needed`）；上下文压缩 → `Compacting context`；断连 → `Reconnecting · last update 18s ago`；终态 → `120ms` 平滑收起（*⏳ 当前终态直接卸载*）。

### 4.3 思考与工具多轮交替（`WorkRail`）规则
- **条件式 Plan 标题**：仅当驱动提供真实 Plan 快照时，用 **`Plan · 2/5 done · <当前步>`** 替换通用 `Work` 标题（点击展开只读步骤清单）；无 Plan 数据时零占位，回退标准 WorkRail。Codex 与 ACP 的 `plan_updated` 快照按轮次整体替换，清空或移除时隐藏标题。纯 Markdown 计划只展示原文，不估算进度。
- **思考（Reasoning）**：实时阶段经 `StreamHub` 按 `summary_index` 累积，完成后在持久化 `reasoning` 事件中以 `summary_parts` 与实测 `duration_ms` 为准；仅在**活跃思考时**展示粗体小标题 + 下方 2 行滚动摘要预览 + `2.4s` 轻透明度扫光；一旦切入工具调用，该段思考**立刻自动缩为单行标题 + 真实时长**；无内容时不渲染空壳行。
- **工具与活动（Shell / File / Read·Search / Fetch / Think / SubAgent / ImageGeneration / Generic / Decision Audit / `context_compaction` / `sub_agent` 活动行）**：
  - 审批前标 `Proposed`，有执行证据后标 `Running`；仅当前主命令展示 4 行实时尾部输出，展开为最高 `220px` 独立滚动抽屉（过滤终端控制符、处理 `\r`、禁 HTML 注入、Copy 纯命令/输出）；并发工具按首次出现顺序就地更新，保留 1 条主尾流 + 2 条紧凑同行。
  - 工具调用按发生顺序逐条展示，连续读取或搜索也各占一行，可分别查看输出；驱动提供 `auto_review` 元数据时，独立标注 `Auto-approved` / `Sent for review` / `Auto-denied`、模式、触发原因与可展开 `Reason`（缺失时不虚构来源）。
  - 失败命令以红色 `exit N` 留在轨中，不误判整轮失败。
  - 中间 `commentary` 以 `13/20px` 次级字色 + 细竖线按真实发生顺序保留在轨中（若整轮仅有 commentary 也必须可见）。
- **滑动窗口与自动收敛**：
  - 执行中默认仅保留**最新叙述 + 最近 2–3 条已完成步 + 当前活跃项**，更早步骤自动折入 `Earlier work · N`（随时可点开）；待审批卡永远在折叠区外。
  - Turn 成功结束后，未手动展开的过程自动折叠为 `› Worked for 34s`，缺少耗时时显示 `› Work details`。该行可原地展开和收起，页脚 `View work` / `Hide work` 与其同步。失败标记仅在对应步骤展示。严格区分 `auto` / `manual_open` / `manual_closed` 三态，不强行折叠用户已打开的抽屉。
  - 终态（`turn_completed` / `turn_cancelled` / 终态 `error`）统一清除残留 `streaming` / `running` 态，绝不伪造工具成功。

### 4.4 最终答复、Markdown、本轮改动条与页脚
- **Markdown 与代码**：`react-markdown` + `remark-gfm` + `remark-cjk-friendly`（禁用原始 HTML、自动外链媒体、危险协议），完整支持 GFM 标题层级（`18/16/14px`）、嵌套列表、只读任务清单、引用块、可横滚 `13px` 表格、CJK 邻接强调与安全外链。
- **代码块与语法高亮**：独立 `--harn-code-bg` 表面 + `28px` 顶栏（语言/可选文件名 + Copy `1.2s` 对勾反馈 + Wrap）+ 按需懒加载轻量语法高亮（**仅代码表面内使用低饱和 4 语义色：关键字、类型、函数、字符串 + 中性斜体注释**；*⏳ 当前 `WorkRail` 的工具与 sub-agent 图标亦复用了 `--harn-syn-*`*，双主题对比度 ≥ 4.5:1，与 UI 5 态语义色清晰隔离）。
- **流式防闪烁与顺滑度**：通过增量分块器（`createBlockSplitter`）在纯追加且无 `\r` 或引用定义时复用已闭合前置块，按偏移锚定 key（`md_${chunk.offset}`）+ `MemoMarkdownBlock` 缓存，仅重解析末尾活跃块；单层简单列表按 `10` 行 / `1024` 字符批量切分以控制尾块解析成本。未闭合围栏保留 `MarkdownPre → CodeBlock` 节点层级（`Wrap`/滚动状态跨闭合与落定保留），以纯文本流式填充并在闭合或落定后补高亮；非围栏活跃尾块仅经 `remend(..., { linkMode: "text-only" })` 做语法尾部补全。实测 `harnd` 后端持久化与 `StreamHub` / WebSocket 转发均在 `< 5ms` 级，顿挫主要源于上游 Codex/`agy` 突发或粗粒度推包，因此后端流路径保持不变，平滑完全收口在前端：
  1. **自适应单时钟揭示（`MarkdownContent.tsx`、`useMarkdownReveal.ts`、`markdownReveal.ts`、`markdownRevealScheduler.ts`）**：`useMarkdownReveal` 维护整条活跃回复的单调可见偏移，按 `REVEAL_WINDOW_MS = 350` 线性叠加各次到达窗口，按词与无空格脚本字符（含 CJK）推进；全局单时钟调度器以 `ARRIVAL_STEP_MS = 60`（约 17 Hz）为基线、以 `flushSync` 近 3 次中位耗时受 `1/4` 主线程预算约束自动退让、遇 `navigator.scheduling.isInputPending()` 让出、按近 16 帧下四分位刷新周期在空闲间隙用定时器休眠（提前 2 帧唤醒），并在 `document.hidden` 时退至 `100ms` 步进。内置围栏头/部分围栏行、`FenceCursor`、Unicode 字素/代理对（局部 `64` 字符窗口）与 CRLF 边界保护；已闭合链接目标单步跳过，未闭合链接停在 `](` 仅显示标签；
  2. **按词渐显与选区保护（`markdownWordFade.tsx`、`index.css`）**：在 `prefers-reduced-motion: no-preference` 下，通过 `rehypeWordFade` 与 `WordGroup` 对最近 `WORD_FADE_MS = 300`（上限 `1500` 字符，跳过 `a`/`code`/`pre`/`kbd`/`svg`/`math` 子树）的新增词元施加 `300ms ease-out` 颜色渐显（`@starting-style { color: transparent }`），对行内链接/代码与新块级元素施加 `300ms` 透明度渐显；用户划词命中渐显区间时通过共享 `selectionchange` 监听按值稳定的 `hold` 区间固定该组 DOM 边界，避免渐显结束收拢节点打断选区；
  3. **门控、生命周期与即时回落（`useMarkdownReveal.ts`、`timelineProjection.ts`、`TimelineStream.tsx`）**：在 `activeTurnLive?.kind === "writing" || "updating"` 且 `!turn.settled` 的最新活跃助手回复且非检索命中时启用 `pace`（覆盖 `final` 与 `commentary`；思考、工具运行、审批待决与已落定内容均即时展示）。`TimelineStream` 仅对在当前已加载视口内新到达的回复启用 `revealFromStart`，切换线程/初始加载/快照直接明文展示；`useMarkdownReveal` 维护容量 `64` 的 `drawn` 缓存以支持同内容/同 `snapshotGen` 挂载恢复且不重播，并在流式结束时平稳排空余量；检索命中（`flush`）、`prefers-reduced-motion`、页面恢复可见、非前缀替换及 `snapshotGen` 变更（非流式且 `snapshotGen === 0` 的持久化消息除外）立即全量 flush；
  4. **工具输出与追底协同（`WorkRail.tsx`、`index.css`、`useStageScroll.ts`）**：`WorkRail` 全部操作日志与文本保持即时输出，无延迟队列；仅在 `prefers-reduced-motion: no-preference` 下为主工具流式 1–4 行尾流（非待批、未展开、非检索命中）施加 `110ms` 高度过渡（`.harn-live-tail`）及思考预览 `100ms` 淡入（`.harn-reasoning-preview`）；`useStageScroll.ts` 保持无弹簧直接对齐底部，主动上滚立即脱离。
- **本轮改动卡片（`Edited N file(s)`）**：移除旧版挂在对话流最底部的全局 `N files changed` 卡片，以及会造成双份列表与语义错位的底部 `Captured patch` 大抽屉；仅在本轮工具确认改文件时，在页脚上方渲染紧凑纵向手风琴卡片（顶栏箭头直接控制整张文件清单展开/收起，超过 5 个文件折叠为 `Show N more files`）：

```text
┌─────────────────────────────────────────────────────────────────────────┐
│ ⌄ Edited 2 files  +38 −4                                     Review ↗  │
├─────────────────────────────────────────────────────────────────────────┤
│ › M  auth.rs  src                                            +12 −4  ↗ │
│ › A  auth.rs  tests                                             +26  ↗ │
└─────────────────────────────────────────────────────────────────────────┘
  View work · 261k in · 5.8k out                              Copy   Hand Off
```

  - 点击单个文件行就在**该行正下方**就地展开/收起本轮记录的只读 diff 快照（即便其他线程随后改了工作区也不串账）；可解析出可靠 `@@` 坐标的新增/删除行与 hunk 标题支持点击和键盘直达右侧 Diff 对应 `Old`/`New` 行区间，无可靠坐标时按 `+`/`−` 着色展示原文且不伪造行号按钮，空 diff 显示 `No textual diff reported.`；
  - 点击顶栏 **`Review ↗`** 打开右侧 Diff 面板并按本轮涉及路径过滤（附显式 `Show all N` 切回全局 Diff，不影响全工作区统计与批注校验）；点击行尾独立 **`↗`** 按钮直接跳转该文件并 `600ms` 边框高亮提示（重命名/移动文件在主副文案中区分同目录改名、跨目录移动与移动并改名，`title` 保留完整 `old → new` 路径）。
- **划词微菜单与页脚**：选中回复/代码/日志浮现 `Quote` / `New tab`（同 worktree 新草稿 + 来源回链）/ `Copy`；非阻塞追问旁提供 `Use in next reply`；`24px` 页脚不再使用把耗时与 token 强行合进弹窗的 `Timing & usage` 按钮及 `Input delta / Output delta` 内部术语——左侧在有 `WorkRail` 时提供 `View work`（普通回合耗时已在上方 `Worked for ...` 直出；无 `WorkRail` 或存在 `Plan` 替换掉 `Worked for ...` 时在页脚直出耗时，如 `2m 37s`）；有本轮 token 上报时独立平铺轻量用量（如 `261k in · 5.8k out`，或紧凑总量悬停看 `In / Out` 明细）；右侧 hover/focus 显现 `Copy`、`Hand Off`、`...`（*⏳ 当前仅 `Copy` 与 `Hand Off`，暂无 `...` 溢出按钮*）。

---

## 5. 审批、追问、恢复、导航与 Composer 交互

### 5.1 内联审批（[InlineDecisionCard.tsx](../../apps/web/src/components/stage/InlineDecisionCard.tsx)）与底部追问坞（[QuestionDock.tsx](../../apps/web/src/components/stage/question/QuestionDock.tsx)）
- **内联审批**：通过 `approval_id` / `tool_call_id` 就地锚定在关联动作旁（即便 WorkRail 折叠也露出），标明分支/host/provider 与精确命令或提案补丁（不拿实时 Diff 冒充提案补丁；*⏳ 当前 `InlineDecisionCard` 仅承接审批、统一渲染在 `bodyItems` 末尾，且暂未展示分支/host/provider*）；含 `auto_review` 元数据时一并展示转人工审查来源与触发原因。保留驱动原生选项语义（`Allow once` 为主按钮，*⏳ 当前按 `allowOptions` 首项 `idx === 0` 高亮，未显式匹配 `allow_once`*；`Deny` + 可选理由并列，不混淆 `Deny always`/`Cancel turn`）；仅在焦点位于具体按钮时由 `Space`/`Enter` 激活，**绝不做全局盲按 Enter 批准**；完成后原地收缩为审计行。
- **底部追问坞（阻塞式结构化问答）**：存在阻塞式 `question` 决策时，由底部 [QuestionDock.tsx](../../apps/web/src/components/stage/question/QuestionDock.tsx)（配 [QuestionOptionList.tsx](../../apps/web/src/components/stage/question/QuestionOptionList.tsx) 与 [questionDraft.ts](../../apps/web/src/components/stage/question/questionDraft.ts)）替代 `Composer` 停靠展示并隐藏 `LiveStatusBar`，顶部继续挂载 `QueueBand`：
  - **视图与折叠**：单题展示 `Clarification needed · <header>`；多题默认 **Step** 分步标签模式（带已答/报错/必填标记、`Back`/`Next`），可切换 **All** 列表模式；支持折叠为 `40px` 紧凑条（含进度、`Stop` 与 `Expand`）。
  - **选项、校验与快捷键**：支持紧凑横排（1–3 项且无说明/无 `Other`）与纵向列表（`allow_multiple` 多选、独立 `Other` 文本框），前端按 `QuestionItem.required` 与 `QuestionConstraint`（`text` / `integer` / `number` / `selection`）实时校验并可直跳首个未填/报错项；支持 `1–9` 选预设、方向键导航、单选 `150ms` 自动步进（永不自动提交）与 `⌘↵`/`Ctrl+↵` 显式提交；跨线程保留草稿（自动排除 `is_secret` 字段），`is_secret` 原值仅向驱动传递、历史与广播替换为 `[REDACTED]`。非阻塞追问仍留在时间线内。

### 5.2 多任务注意力与长会话定位
- **注意力跳转往返闭环**：按 `Needs decision > Error > Ready` 优先级跳转（`Mod+J` 聚焦中性标题，`Mod+K` 置顶检索待处理线程，不设顶部 Focus Bar 导航栏）；`Mod+[` 原路恢复来源标签页、草稿、滚动锚点与 Inspector 行号（*⏳ 当前暂未恢复 Inspector 行号*）；`Ready` 标记延迟到新结果实际进入聚焦视口后再触发 `mark_read`。
- **Diff ↔ 对话精确往返与过期锚点保护**：
  - 从 `Edited N file(s)`（[ReportedEdits.tsx](../../apps/web/src/components/stage/ReportedEdits.tsx)）或 `diff_note` 进入右侧 Diff 时记录来源上下文（线程、Turn、滚动位置与未发送草稿），Diff 面板提供 `Back to <Thread>` 原路返回并恢复草稿（跨线程跳转不覆盖原来源）；已发送批注通过 `sent_turn_id` 持久化接收轮次（已合入 [0001_init.sql](../../crates/harn-store/migrations/0001_init.sql)），刷新或重启后仍可从批注卡片点击 `View message` 直达精确接收 Turn。
  - Diff 定位基于当前 `workspace.diff` 的目标行与前后最多 2 行上下文做严格匹配，仅在唯一确认时执行行号平移重定位；遇到改写、歧义、比较范围不符、文件缺失、二进制/截断或断连时绝不误高亮且不改写批注状态，保留历史快照/备注与明确原因；重连进入 `connected` 时同步清空断连前缓存 diff 避免闪现旧行；`annotation.send_batch` 在入队发送前重新校验锚点并拒绝已漂移、歧义或失效项（`-32012`）。
- **长会话三件套**：
  1. 对话区右侧留白处的极简**侧边小横条导航（Turn Tick Rail，类 Codex 桌面端形态）**：取消顶栏 `Turn X of Y ▾` 文字下拉，≥ 2 轮时按轮次渲染一列小横条并高亮/加长当前视口所在轮次，悬停浮出轻巧的轮次列表（`#编号` + 状态图标 + 首行提问摘要 + 时间），点击直接跳转；单轮对话或窄屏自动让位隐藏；
  2. 当前可见 Turn 高度超过视口 85%（最低 `240px`）且提问滑出顶边时，视口顶部临时出现 `24px` 一行提问面包屑（点回提问顶部，滚回即隐）；
  3. 线程内 **`Mod+F`** 检索（覆盖含折叠 `WorkRail` 在内的全部已加载内容，临时仅展开当前命中祖先，`Esc` 恢复检索前展开态与位置）。

### 5.3 Composer 与运行中追问队列
- **输入手感**：自适应 2–8 行（≤ 舞台高度 30%；*⏳ 当前按视口高度 `window.innerHeight * 0.3` 计算*）；**默认 `Enter` 发送 / `Shift+Enter` 换行**（保留 `Cmd/Ctrl+Enter` 备用，严格优先保护 CJK IME `isComposing`/`keyCode === 229` 与弹出菜单选词，屏蔽 `e.repeat` 连发）。
- **快捷上下文**：按线程独立保存草稿与附件；作用域内 **`@`** 拾取变更/最近文件（标明 `Path only`）；本地斜杠命令 `/handoff [instruction]`；≥50 行或 4 KiB **长粘贴自动折叠**为可展开编辑芯片；空输入框按 **`↑`** 召回本线程历史提问。
- **运行中队列（`Queue next ↵`）**：运行中在输入区内置 `28px` 折叠队列带（明确语义为“本轮成功后执行”，有活跃 `Auto` Worker 时显示 `After workers`，支持 Edit/删除，遇 `■ Stop` 或终态失败自动暂停；*⏳ 下图仅作目标示意：当前队列带右侧为 `Pause`/`Resume` 按钮无 `⋯`，Composer 底部左侧无 `+` 按钮*）：

```text
● Running cargo test · 28s elapsed
┌────────────────────────────────────────────────────────────────────┐
│ ▸ Next after this turn · 2    Also cover a fragment…   Edit  ×  ⋯  │
│ Add another instruction…                                           │
│ +   Codex / Work   High   Ask                  ◔  Queue next ↵   ■ │
└────────────────────────────────────────────────────────────────────┘
```

  - **归属边界**：`harnd` 按线程持久化队列，页面关闭后仍按顺序执行。只有收到运行中的 `turn_id` 才能入队，创建线程或等待首轮确认时保持 `Draft`。入队时保存完整提示词、附件文本和推理强度；ACP 按模型探测并在每轮/出队/恢复时下发 `thought_level`，手选强度仅消费一次（详见 [harn-agy-acp-plan.md](harn-agy-acp-plan.md)）。
  - **附件回放**：普通发送、排队与 `annotation.send_batch` 共用可选的 `context` 字段，保存正文、附件类型、标签、内容、来源及 `diff_note` 结构化批注引用。驱动仍接收完整纯文本。队列编辑只改正文，保留附件；手工附加批注草稿不改变批注状态；缺少结构化信息时从原始文本提取附件。
  - **队列操作**：展开后可编辑、上移、下移、删除。Pause 只暂停后续消息。Stop、终态失败或守护进程重启会暂停剩余队列。手动 Resume 时，空闲线程立即执行队首，运行中的线程等待本轮成功。
  - **并发同步**：`thread.queue` 校验队列版本，过期操作保留草稿；`thread.queue_changed` 同步多个客户端，重连订阅时恢复快照。出队、新轮次状态和用户消息在同一事务中提交。
- **上下文环与中断**：`ContextRing` 无数据时画空虚线环，提供 `New draft from selection` 续写；保留双击 `Esc`（650ms 内）中断并通过全局 toast 提示（焦点在 `QuestionDock` 文本输入内时首次 `Esc` 先退焦回 dock 容器）。

### 5.4 明确拒绝的反模式（永久底线）
- 拒绝 **`Shift+Tab` 循环切权限模式**（冲突于标准反向切焦点，且易误触导致静默提权）。
- 拒绝 **Steer 失败自动落入队列**（纠偏语境延后到下一轮可能产生错误副作用，失败后必须保留编辑态由用户决定）。
- 拒绝 **共享 worktree 一键静默 Rewind**（可能覆盖兄弟线程或手工修改；未来 Checkpoint 必须对比冲突优先、优先独立 worktree 恢复）。
- 拒绝伪造思考/假百分比、强抢用户滚动条、用历史回放动画拖慢切换。

---

## 6. 动效、滚动与性能规格

- **克制动效语法**（基于 `--harn-ease: cubic-bezier(0.22, 1, 0.36, 1)` 与 `140ms`）：
  - 按压 `70ms` / 悬停 `100ms`；首轮 Brief `80ms` 淡出 + 提问 `+4px / 140ms` 淡入；状态文案固定槽位 `100ms` 淡切；新步骤 `+2px / 120ms` 仅入场一次；*（⏳ 当前按压 `70ms`、Brief `80ms` 淡出、新步骤 `+2px / 120ms` 入场与下方短抽屉 `160ms` 过渡暂未实现。）*
  - 活跃思考小标签 `2.4s` 轻透明度扫光；短抽屉 `160ms` 高度+透明度过渡（长轨迹仅淡入）；Copy `1.2s` 对勾反馈；Diff 目标 `600ms` 边框渐隐；
  - 历史回放与拖拽分栏一律不做入场动画；活跃流式正文仅允许 §4.4 的 `300ms` 颜色/透明度渐显（不做位移或弹跳）；`prefers-reduced-motion` 关闭所有脉冲、扫光、渐显、位移与平滑滚动。
- **滚动所有权**：挂在真实滚动容器上，按线程记录 `following` / `reading history`，通过 `ResizeObserver` 按帧直接对齐底部（不排队叠加 `scrollIntoView({ behavior: "smooth" })`）；跟随态采用从末尾逆向遍历可见 Turn（`O(visible turns)`）并过滤浏览器容器收缩造成的 bottom shrink-clamp 假回滚，同时保留用户任何主动上滚立即脱离并在输入区上方 8px 浮现 `Jump to latest ↓`（有待审批时优先 `Review approval ↓`，阻塞式追问已停靠底部不占时间线位置）。
- **高频流式性能底线**：后端通过 `StreamHub` 将 `thread.stream_delta`/`thread.stream_snapshot` 实时增量与持久化 `events` 里程碑解耦；前端 `WorkspaceStage` 仅订阅持久化事件，实时增量下沉至 `ReadingViewport` 内通过纯 `overlayLiveTurn` 做 O(1) 活跃 Turn 叠加，配合 `React.memo` 隔离已落定 Turn 与 Markdown 块，计时器状态隔离在 `26px` 活跃状态条内部。

---

## 7. 三阶段实现路线

| 阶段 | 状态 | 核心交付范围 | 验收重点 |
| :--- | :--- | :--- | :--- |
| **Phase 1** · 骨架与阅读/响应质变（纯前端） | ✅ 已完成 | 统一 `760/680px` 左对齐 Turn 文档流、Workspace Brief、轻量化提问块；`react-markdown` + `remark-gfm` + 懒加载低饱和 4 色高亮 + 代码顶栏/Copy/Wrap + 流式防闪烁；本地即时回显与对账、单槽位 `26px` 流内/吸底活跃状态条、终态残留清理、移除底部全局 Diff 卡；IME 安全 `Enter` 发送 / `Shift+Enter` 换行、自适应 Composer、线程独立草稿、长粘贴折叠、作用域内 `@`、`↑` 召回、划词 `Quote/New tab/Copy`、`Use in next reply`；`ResizeObserver` 意图滚动 + `Jump to latest ↓` + rAF 合并与 Turn 级 memo + `Turn X/Y` 索引 + 临时 `24px` 面包屑 + `ContextRing` 续写；可见性已读与 `Mod+J` / `Mod+[` 往返基础闭环 | 慢冷启动新线程发消息无空白闪烁、不重复气泡；流式代码块与长回复 60fps 且上滚不抢视口；双主题与 `prefers-reduced-motion` 完整可用 |
| **Phase 2** · 执行过程可审计 + 轻量 `harnd` 协作 | ✅ 已完成（`2A`/`2B`/`2C`） | 按 `turn_id` 重构 `WorkRail`（思考 `summary_index` 2 行预览与自动缩行、命令 4 行尾流与 `220px` 抽屉、滑动窗口 `Earlier work · N`、逐条展示工具调用、并发工具状态、自动/手动三态折叠）；`Reported edits` 汇总条 + `Captured patch` + 过滤跳转右侧 Diff + 页脚真实用量 popover + 支持搜折叠步骤的 `Mod+F`；`harnd` 协作：线程托管 `Queue next` 队列、ACP/Codex `Plan` 事件归一化、结构化附件元数据持久化、审批敏感回答脱敏 | 多轮思考/工具交替自动压缩与滑动窗口生效；离页后队列精确执行一次且 `Stop` 暂停不误发；Diff 本轮过滤与全局工作区统计绝不串账 |
| **Phase 3A** · 对话 ↔ Diff 精确往返与过期保护 | ✅ 已完成 | `Captured patch` 行/hunk 级 `Old`/`New` 跳转、`diff_note` 结构化批注附件与零重复回放、`sent_turn_id` 持久化回链（`View message`）、跨线程 `Back to <Thread>` 原位与草稿恢复、目标行 + 上下文唯一偏移重定位、过时/歧义/断连/重连保护及 `annotation.send_batch` 严格锚点防错发 | 双 Agent（Codex + Cursor）同 worktree 编辑/批注/回链/刷新与代码改写后过期保护实测全闭环 |
| **UX 打磨（试用反馈修订）** | ✅ 已完成 | ✅ 切片 1：Codex 权限四档显式重设计（去 `own`，改为 `read-only` / `workspace-write` / `auto`（默认，Approve for me） / `full-access`）及各 Agent 驱动默认受控自动审批档位对齐；✅ 切片 2：Turn 页脚拆解（去掉 `Timing & usage` 合并弹窗与 `delta` 术语）、顶栏 `Turn X of Y ▾` 替换为侧边小横条（Turn Tick Rail）、子线程无用户提问时 `Earlier work · N` 排布清理及草稿菜单 `Escape` 修复；✅ 切片 3：全链路打点确认 `harnd` 落盘与转发 `< 5ms`（后端保持不变），前端落地自适应单时钟流式揭示（`350ms` 到达窗口、`60ms` 基线 + `1/4` 主线程耗时退让、`remend` 尾块补全、`remark-cjk-friendly`、增量分块、链接目标跳过/未闭合保护、`300ms` 按词渐显与选区保持、`final`/`commentary` `pace` 与 `revealFromStart`/`snapshotGen` 回落）、`WorkRail` 主工具尾流 `110ms` 高度过渡与思考预览 `100ms` 淡入及无弹簧追底（详见 §4.4） | 真机 Codex 长回复/代码块/工具调用流式顺滑无跳块；权限选择器语义自解释且各 Agent 默认落至受控自动审批档位；侧边小横条导航与页脚信息清晰无冗余 |
| **Worker UI（`W1`/`W2`）、生命周期（PR 1/PR 2）与舞台重构** | ✅ 已完成 | `W1`/`W2`：子 Worker 标签 1 层缩进、`WorkerBatchCard`/`WorkerBrief`/`WorkerWake`（`WorkRail` 外部，含 `W2` 隔离分支、权限徽章与有界变更摘要）、`WorkerStatusBar`、队列 `After workers` 与独立 `Settings → Workers` 页（`WorkersSettingsSection.tsx`）；PR 1/PR 2：工作区创建预检/快照删除确认（`-32013`）与空闲线程删除（`DeleteThreadModal`）；舞台与面板重构：`ReportedEdits.tsx` 重设计为 `Edited N file(s)` 手风琴卡片、阻塞式追问迁出 `InlineDecisionCard` 为底部 `QuestionDock`（含 `required`/`QuestionConstraint` 校验与 Step/All/折叠）、移除 `.harn-stream-caret` 尾光标，以及 `useSidePanes`/`LauncherPane`/`StageEmptyStates` | 详见 [harn-worker-dispatch-design.md §7](harn-worker-dispatch-design.md#7-web-前端状态与交互)；Vitest（含 `questionDock.test.tsx`、`reportedEdits.test.tsx`、`sidePanes.test.ts`、`stageEmptyStates.test.tsx`）与端到端回归全绿 |
| **Phase 3B+** · 交接确认流与长会话调优 | ⏳ 待实施 | Hand Off live 后端接线与确认流增强（当前仅 mock 模式可用）；与 [harn-agy-acp-plan.md](harn-agy-acp-plan.md) P1 候选合流的原生 Steer、Slash Commands 与原生图片/多媒体附件；对比优先 Checkpoint；200+ Turn 长会话分片挂载与本地性能压测；以及正文标注 `⏳` 的目标视觉/动效/焦点缺口收口 | 双 Agent 同 worktree 交接闭环，长会话及窄分屏零明显卡顿 |
