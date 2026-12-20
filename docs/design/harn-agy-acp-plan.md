# Harn · Agy ACP 适配迭代计划

> 2026-12-16（现状链接与实现对齐：2026-12-20） · A1 至 A5 已真机验收 · 调研基线 `75d97bd` · 实采覆盖 `agy 1.5.29` / `1.5.31` / `1.5.32` · ACP v1
>
> [通用 ACP 调研](../spikes/spike2-acp-agents.md) · [聊天与队列约定](harn-conversation-ux-spec.md) · [工程校验](../../AGENTS.md)

## 目标与顺序

用户在首轮发送前就能选对思考强度，排队和恢复后仍按选择执行。实例页分别显示订阅套餐和剩余额度。用户可为 Agy 会话追加指令，并在工具记录中看懂审批来源。

| 顺序 | 优先级 | 可独立验收的交付 | 前置条件 |
| --- | --- | --- | --- |
| A1 已完成 | P0 | 按模型选择思考强度，贯通首轮、后续轮和队列 | 标准 ACP 会话配置 |
| A2 已完成 | P0 | 实例页显示套餐、各额度池剩余量和重置时间 | 确认实例账户环境与额度池映射 |
| A3 已完成 | P0 | 自定义系统指令随会话创建、恢复和加载生效 | Agy 实例设置与会话握手 |
| A4 已完成 | P1 | 工具记录区分自动放行与转人工审查 | Agy 返回的 `autoReview` 元数据 |
| A5 已完成 | P1 | `AcpDialect` 底座、drift 诊断、`elicitation.form` 问答与 Stop 后重启运行时 | `agy 1.5.31` 实采样本与标准 ACP v1 `elicitation/create` |

A2、A3 彼此独立，A4 的采样结果不影响前三项交付。沿用通用 ACP 驱动和现有 RPC，标准配置按能力处理，私有字段集中在 ACP 边界解析。保持用户当前权限模式，不改写 Agy 全局配置。

## 调研基线

本次直接通过 `agy acp --disable-telemetry` 在临时 Git 目录探测，复用本机登录。已切换全部八个模型，真实生成覆盖 Neon 和 Carbon。以下是单次账户观测，产品运行时从服务端读取模型和选项。A1 的 Harn 端到端验收使用升级后的 `agy 1.5.30`。

| 模型 | 本次返回的 `thought_level` 值 |
| --- | --- |
| Gemini 4 Neon、Hydrogen | `low`、`medium`、`high`、`xhigh`（显示为 Extra） |
| Gemini 4 Carbon、Claude Opus 5.5、Claude Sonnet 5.5 | `low`、`medium`、`high` |
| Orchestrator Neon、Carbon、Argon | 无此选项 |

握手在 `agentCapabilities._meta.antigravity` 下声明了 `tier`、`systemPrompt.append`、`autoReview`。前两项已验证响应或实际效果。默认模式下未收到 `autoReview`。仓库现有 Agy 回放来自 1.5.23，保留其对通用行为的覆盖。

## A1 · 模型与逐轮思考强度

**实现路径**

[驱动探测](../../crates/harn-agent/src/acp/driver.rs)支持为单个 ACP 实例指定 `provider.probe_health.model_id`。[模型映射](../../crates/harn-agent/src/acp/state.rs)仅为选中的模型返回档位 ID、显示名和当前值。[daemon](../../crates/harn-daemon/src/runtime/events.rs) 通过 `thread.model_changed` 推送会话配置并在重新订阅时提供快照。[useStageComposerConfig](../../apps/web/src/components/stage/useStageComposerConfig.ts) 优先使用线程配置。[队列](../../crates/harn-daemon/src/runtime/queue.rs)保留入队时的强度，[ACP 会话](../../crates/harn-agent/src/acp/session.rs)在发出每轮正文前应用选择。

1. **首轮选择**　在探测会话中读取当前模型的 `ThoughtLevel` 选项。草稿切到尚无档位信息的模型时，按需在临时会话中选中该模型并读取返回的 `configOptions`，不切换正在运行的线程。按实例和模型关联结果，迟到的响应不能覆盖新选择。区分加载中、探测失败与模型确实没有档位。
2. **选项刷新**　采用配置响应和 `config_option_update` 的完整选项集。实际会话的选项优先于探测结果。`currentValue` 表示当前值，切换模型后可能沿用上一模型的值。显示服务端标签，发送原始 ID。无档位时隐藏选择器并清除草稿中的失效选择。
3. **逐轮下发**　确认模型后，按本轮明确选择调用 `session/set_config_option`，核对返回值后再发 `session/prompt`。当前值已匹配时跳过设置。未指定强度时沿用服务端当前值。恢复后重新读取会话状态，不能依赖进程退出前的值。
4. **队列与错误**　每条消息保留入队时的强度，编辑正文或切换页面不改变它。显式档位失效或设置失败时，在发出 prompt 前报告原因，按现有失败语义暂停后续队列，不静默降档。

**验收记录 · 2026-12-12**

- [x] 使用独立的 Harn Web、daemon 和临时 Git 工作区，按 `agy` 注册实例。Neon、Carbon 和 Orchestrator (Neon) 在网页上分别显示四档、三档和无选择器。真实生成覆盖 Neon、Carbon，共七轮成功结束。
- [x] Neon 首轮选 Extra，ACP 确认 `xhigh` 后发送正文。运行中排队的下一轮在确认 `low` 后发送。重启 daemon 后 `session/resume` 返回 `high`，显式选择的 `low` 在 prompt 前重新生效。刷新页面后仍显示会话的 Low。再次重启并验证恢复后从 Extra 到 Low 的排队发送。
- [x] Carbon 选择 Medium 后真实生成成功。通过 daemon 入队不支持的 `xhigh`，确认未向模型发出该条正文，页面提示原因并暂停后续队列。服务端返回 `-32602`、回读值不符和缺少配置选项的路径由 [Mock 进程测试](../../crates/harn-agent/tests/agent/acp/live.rs) 覆盖。[离线回放](../../crates/harn-agent/tests/agent/acp/replay.rs)覆盖 Agy 1.5.23 的档位映射以及无此选项的其他 ACP 驱动。

验证范围为配置回读、实际请求顺序和生成结果。模型内部推理预算未单独测量。另观察到恢复后部分轮次的 Token 汇总没有增长，计数口径已在 A2 核对并修正。

**审查后复验 · 2026-12-13**

- [x] 手选的 ACP 思考强度只对下一条消息生效。发送或入队成功后清除已使用的选择，保留等待期间新选的档位。使用 `agy 1.5.30` 和 Gemini 4 Neon，网页首轮选择 Low，第二个客户端将同一会话切到 High。网页随之更新，第三轮未指定强度，实际沿用 High。第四轮选择 Low，入队的第五轮按 Medium 执行。五轮均返回 `end_turn`。
- [x] [Web](../../apps/web/src/state/workbenchStore.tsx) 通过独立连接探测非默认模型，同一目录项的并发探测共享请求。测试期间延迟真实 Carbon 探测，连续选择 Carbon、Neon、Carbon 只触发一次 Carbon 探测。探测结束前，原聊天连接的单次允许已送达 Agy，命令返回 `42`。[回归测试](../../apps/web/src/test/liveMode.test.tsx)覆盖探测失败后关闭连接和再次探测。*（注：后续已改为在 [providerHealthStore.ts](../../apps/web/src/state/providerHealthStore.ts) 复用同一条并发主 WebSocket，由 `harnd` 经 `FrameAction::Spawn` 并发派发，回归测试已更新为断言单连接复用。）*
- [x] daemon 移出会话后会清除单线程模型配置。旧会话关闭时若已有新会话接管，则保留新配置。[回归测试](../../crates/harn-daemon/tests/integration/runtime/turns.rs)验证驱动流报错、清空和重试的顺序。使用真实 Neon 会话时，测试代理在第二次生成结束后断开 ACP 输入，并在下一次真实恢复握手后模拟返回错误。订阅端收到 `model: null`，网页从 Low 回到目录默认 High。再次恢复并选 Medium 后，模型成功生成。

## A2 · 套餐、账户额度与轮次用量

| 数据 | 来源 | 展示与处理 |
| --- | --- | --- |
| 订阅套餐 | `session/new`、`resume`、`load` 响应的 `_meta.antigravity.tier` | 实例页显示 `name`，保留套餐 `id`。无套餐信息时仍可独立显示额度 |
| 账户额度 | 独立命令 `agy usage --json` 的 `command.data.groups[].buckets[]` | 按组显示额度池名称、剩余比例、重置时间和刷新时间 |
| 会话上下文及轮次 Token | `usage_update` 的 `used/size`、`session/prompt` 响应的 `usage` | 继续走上下文环与轮次用量，不能用于推算账户余额 |

**实现路径**

[ACP 边界](../../crates/harn-agent/src/acp/agy.rs)在健康探测的 `session/new` 中按能力读取套餐，保留 ID 和名称。实例页通过重新探测更新套餐，聊天的恢复与加载不改写实例信息。套餐和登录状态相互独立。

仅对一等驱动 `DriverKind::Agy`（原注册 ID 为 `agy`）的实例执行 `agy usage --json`，与 ACP 共用可执行文件和账户环境。[实例页](../../apps/web/src/components/modals/settings/ProvidersSettingsSection.tsx)首次缺少快照时自动查询，支持单独刷新。Web 复用同一条并发主 WebSocket 调用 `provider.refresh_quota`（`harnd` 经 `FrameAction::Spawn` 并发派发，避免等待 CLI 时阻塞聊天）。成功后替换快照并广播 `quota.updated`。单实例刷新失败返回错误，批量刷新对失败实例返回缓存及错误信息。

`QuotaSnapshot.model_groups` 保留组名、额度池 ID、名称、剩余比例和重置时间。剩余量以百分之一百分点存储，只有确切的零会显示耗尽。单组数据不参与 [ledger](../../crates/harn-ledger/src/quota.rs) 层的账户限流判断（前端旧 `apps/web/src/lib/quota.ts` 已于 T2.2 退役，统一消费后端 `QuotaAvailability` SSOT）。Agy 轮末用量按轮累加，输入按总量减输出计算，包含缓存读取。上下文占用仍由 `usage_update` 独立报告。

**验收记录 · 2026-12-12**

- [x] 隔离 Harn Web、daemon 和 Git 工作区，使用 `agy 1.5.30` 与 Gemini 4 Neon。实例页显示真实套餐。逐项核对同一次 CLI 查询的两个模型组、四个额度池，比例及毫秒时间一致。没有重置时间的池不显示重置时间。[进程测试](../../crates/harn-agent/tests/agent/acp/live.rs)验证 0.25 显示为 25% 剩余、独立 HOME、无套餐查询、非 Agy 跳过命令。
- [x] 测试代理注入命令失败，确认页面报错、快照和原时间不变。注入另一组额度为零和缺失，页面分别显示 Exhausted 和 Unknown，Neon 仍能真实生成。屏蔽套餐扩展后真实额度刷新成功。延迟额度命令时，模型在刷新结束前完成回答。
- [x] 最终版本新线程两轮真实生成的输入合计 23,116，输出合计 61。重启 daemon 后恢复另一个线程，该轮普通输入 2,291、缓存读取 9,467、输出 32，线程增量与原始响应一致。此前已保存的汇总不回填。其他 ACP 保留累计语义。Codex 额度和限流行为通过自动化回归验证。

## A3 · 追加系统指令

**实现路径**

在[实例设置](../../apps/web/src/components/modals/settings/ProvidersSettingsSection.tsx)的 Agy 卡片中编辑 Additional system instructions。保存后从下次新建、恢复或加载会话开始应用，活动会话保留原指令。留空保存可清除。该设置由 `provider.set_system_prompt` 写入 Harn 数据库的 `provider_instances.system_prompt_append`，仅适用于 `DriverKind::Agy` 实例（原注册 ID 为 `agy`）。指令以明文保存在本机，实例列表也会返回该字段，勿填入密钥。

[daemon](../../crates/harn-daemon/src/runtime/turn/launch.rs) 通过 `SessionStartSpec` 传递设置。[ACP 驱动](../../crates/harn-agent/src/acp/driver.rs)在实际建连时核对 [Agy 能力](../../crates/harn-agent/src/acp/agy.rs)，仅在支持且已配置时随对应会话请求发送一次 `_meta.antigravity.systemPrompt.append`。健康探测和模型探测不传指令。缺少能力时实例页提示未应用，驱动记录不含正文的警告，聊天仍可继续。

**验收记录 · 2026-12-12**

- [x] 在独立 Web、daemon 和 Git 工作区使用 `agy 1.5.30`。Gemini 4 Carbon 新建会话返回第一枚随机校验码，保存第二枚后当前会话仍返回第一枚。重启 daemon 后走 `session/resume`，再选中 Carbon，当前轮和排队轮均返回第二枚。测试代理只从握手中隐藏 `resume`，让 Harn 使用真实 `session/load`，模型返回第三枚。三次指令与实际请求的摘要逐一匹配。
- [x] 测试代理隐藏追加能力时，实例页提示未应用，Gemini 4 Neon 正常生成。恢复能力并清空设置后，新会话也没有追加字段。以上七轮均收到 `end_turn`。逐一核对 ACP 请求、实际队列和 60 条 Harn 事件，用户消息不含校验码，队列和事件没有追加指令正文。模型按要求返回的校验码保留在回答中。
- [x] [进程测试](../../crates/harn-agent/tests/agent/acp/live.rs)与[回放](../../crates/harn-agent/tests/agent/acp/replay.rs)覆盖未配置、扩展缺失、其他 ACP、逐轮发送和错误回显脱敏。[RPC 测试](../../crates/harn-daemon/tests/integration/runtime/turns.rs)验证实例隔离、持久化读取和清空。

**审查后复验 · 2026-12-13**

- [x] 仅当会话发送追加指令时启用对应脱敏。单个普通词与整条诊断相同或有引号包围时遮盖，保留一般诊断中的同名词。包含空白的指令同时匹配原文和 JSON 转义形式。MCP 凭据仍按完整字面量匹配。
- [x] 用 `agy 1.5.30` 和 Gemini 4 Neon 生成三次，均收到原生 `end_turn`。测试代理将首次生成的结束响应替换为包含普通词和带引号指令的错误，后续在一次真实恢复握手后注入含多行指令的 JSON 错误。网页和事件记录都保留了普通的 `error`，遮盖了两处指令回显。去掉故障后，模型返回追加指令中的随机校验码。

## A4 · 自动审查信息

[ACP 驱动](../../crates/harn-agent/src/acp/turn.rs)按 `toolCallId` 合并 `tool_call`、`tool_call_update` 和 `session/request_permission` 中的 `_meta.antigravity.autoReview`。真实样本在待处理的工具更新中报告审查结果，转人工时权限请求再次携带同一结果，完成时省略该字段。

| 原生样本 | Web 展示 |
| --- | --- |
| `{"decision":"approved","mode":"accept-edits"}` | 工具完成后显示 Auto-approved 和模式 |
| `{"decision":"escalated","mode":"accept-edits","trigger":{"type":"default_fallback"}}` | 审批卡片和工具历史显示 Sent for review、模式及触发原因 |

[Agy 边界](../../crates/harn-agent/src/acp/agy.rs)在解析 `autoReview` 时仅构造决策、模式与转人工触发类型（`Approved { mode }` / `Escalated { mode, trigger, rationale: None }`），[daemon](../../crates/harn-daemon/src/runtime/mapping.rs)（与 [stream.rs](../../crates/harn-daemon/src/runtime/turn/stream.rs)）在 `approval_requested` 与最终 `tool_result` 中原样透传（共享 `ToolAutoReview` 另含 `rationale` 与 `Denied` 变体）。[工具记录](../../apps/web/src/components/stage/WorkRail.tsx)单独展示执行状态。缺少明确决策或模式时不标注来源，缺少原因时省略原因。只有权限请求会触发审批，沿用原有选项和权限模式。

**验收记录 · 2026-12-12**

- [x] 在独立 Web、daemon 和 Git 工作区使用 `agy 1.5.30`、Gemini 4 Neon、Low、`accept-edits`。六轮共 73 条事件，七次工具调用逐一核对原始 ACP 元数据。两次临时文件编辑自动放行，一次普通编辑成功但没有审查元数据，页面未标注来源。
- [x] 四次命令转人工，均保留单次允许和拒绝选项。允许一次得到 `42`，拒绝两次得到 `declined`，一次在等待审批时通过 `harn thread cancel` 取消得到 `cancelled`。四个请求各结算一次。刷新页面没有重新发起审批，重启 daemon 后前五轮 60 条事件完全一致。第六轮的自动放行和人工拒绝分别显示在对应工具上。
- [x] 直接用 ACP 在 `auto` 模式采集到 `escalated` 以及无元数据的执行样本。[进程测试](../../crates/harn-agent/tests/agent/acp/live.rs)覆盖按工具关联和重复元数据，[回放](../../crates/harn-agent/tests/agent/acp/replay.rs)覆盖无扩展的历史记录，[Web 测试](../../apps/web/src/test/transportAndProjection.test.ts)核对实时更新和历史回放的一致性。

## A5 · 方言底座、`elicitation.form` 问答与中断后重启

**实现路径**

- **方言底座与步末收敛**：在 [config.rs](../../crates/harn-agent/src/acp/config.rs) 新增 `AcpDialect`（仅 `AcpAgent::Agy` 开启，Qwen 与 Cursor 保持标准行为），在 [agy.rs](../../crates/harn-agent/src/acp/agy.rs) 与 [turn.rs](../../crates/harn-agent/src/acp/turn.rs) 中启用：非零 `usage_update` 先 `flush_text()` 再发出 `UsageReported`（避免模型等待内部 subagent 时界面长期停留 `Writing response`）；`invoke_subagent` 归类为 `ToolCallKind::SubAgent`（优先取 `Role`，回退 `TypeName` / `"invoke_subagent"`）；过滤未追踪的 `<childUuid>:` 转发子工具通知（不打断文本流；经 `session/request_permission` 提升的子工具保留跟踪直至完成）。所有 ACP 驱动统一按标准 ACP v1 `ContentChunk.message_id` 变更切分文本项。明确**不做**本地 `brain/` 目录轮询或 `conversations/<id>.db` 的 SQLite/protobuf 解析。
- **有界 Drift 诊断**：在 [drift.rs](../../crates/harn-agent/src/acp/drift.rs) 与 [transport.rs](../../crates/harn-agent/src/acp/transport.rs) 对未知 JSON-RPC request/notification、未知 `session/update` tag、未处理的已知 `SessionUpdate` 变体（跳过 `SessionState` 已处理的 `CurrentModeUpdate` / `ConfigOptionUpdate`）以及不支持的 elicitation mode/schema 做按会话去重（上限 `1024`）的 ASCII 白名单（`[A-Za-z0-9_./-]`）`tracing::debug!` 记录，不输出正文与密钥。
- **`elicitation.form` 问答**：[driver.rs](../../crates/harn-agent/src/acp/driver.rs) 握手声明 `clientCapabilities.elicitation.form`（不声明 `url`）。[elicitation.rs](../../crates/harn-agent/src/acp/elicitation.rs) 校验会话/请求作用域，拒绝 `url` / 未知 mode 与未知属性类型（回 `decline`），对失效/非活跃/取消状态回 `cancel`；支持空表单确认（`Accept`/`Decline`）、字符串（含 `enum`/`oneOf` 同名消歧）、布尔、整数、浮点与多选数组，识别 `writeOnly`、`format: "password"` 与 `_meta` 敏感标记（校验失败返回静态原因且不移除挂起表单；提交的敏感值同步加入 [redaction.rs](../../crates/harn-agent/src/redaction.rs) 的 `SecretRedactor`，`harnd` 持久化与广播仍替换为 `[REDACTED]`）。[agent.rs](../../crates/harn-protocol/src/agent.rs) 为 `QuestionItem` 提供 `allow_multiple`、`required` 与 `constraint`（`QuestionConstraint`，含 `QuestionAskedEvent.message` 透传）并同步生成 [protocol.ts](../../apps/web/src/generated/protocol.ts)；Web 侧由底部停靠的 [QuestionDock.tsx](../../apps/web/src/components/stage/question/QuestionDock.tsx)（配 [QuestionOptionList.tsx](../../apps/web/src/components/stage/question/QuestionOptionList.tsx) 与 [questionDraft.ts](../../apps/web/src/components/stage/question/questionDraft.ts)，替代原 `InlineDecisionCard` 问答路径）与 CLI [format.rs](../../crates/harn-cli/src/format.rs) 承接展示与校验。
- **Stop 后重启 Agy 运行时**：`DriverInstanceProfile::restart_session_after_interrupt` 仅对 `Agy` 为 `true`。[session.rs](../../crates/harn-agent/src/acp/session.rs) 在被取消/中断的 turn 排空后退出 actor 并回收子进程（跳过 `session/close`）；若上游在 `shutdown_timeout` 内未响应 `PromptResponse`，立即强杀进程组并补发 `TurnInterrupted`。[stream.rs](../../crates/harn-daemon/src/runtime/turn/stream.rs)（覆盖 `TurnInterrupted` 以及已请求取消后的 `TurnCompleted` / `TurnFailed`）与 [decisions.rs](../../crates/harn-daemon/src/runtime/turn/decisions.rs)（`CancelOwner::Caller` 无消费任务兜底路径）均在暴露 `Idle` 前驱逐并关闭旧会话槽位，确保后续 turn 或 `WorkerWake` 以 `existing_session_id` 拉起新进程。

**验证记录 · 2026-12-16**

- [x] 由 `agy 1.5.31` 25 帧实采报文脱敏生成 [acp_agy_1_5_31_subagent.ndjson](../../crates/harn-agent/tests/fixtures/acp_agy_1_5_31_subagent.ndjson)，在 [replay.rs](../../crates/harn-agent/tests/agent/acp/replay.rs) 验证 `invoke_subagent` 归类、两次模型步末在 `UsageReported` 前关闭与推理/正文分离。
- [x] [live.rs](../../crates/harn-agent/tests/agent/acp/live.rs)、[turn.rs](../../crates/harn-agent/src/acp/turn.rs)、[drift.rs](../../crates/harn-agent/src/acp/drift.rs)、[workers.rs](../../crates/harn-daemon/tests/integration/runtime/workers.rs) 与 [questionDock.test.tsx](../../apps/web/src/test/questionDock.test.tsx) / [liveInteraction.test.tsx](../../apps/web/src/test/liveInteraction.test.tsx) / [streamingMarkdown.test.tsx](../../apps/web/src/test/streamingMarkdown.test.tsx) 覆盖表单校验（含 `required`/`QuestionConstraint`）与脱敏、多选提交、drift 限流、`Agy` 协作/卡死取消回收、取消后 `TurnFailed` 驱逐、提升子工具完成态与 `LiveStatusBar` 10 s 静默回落（流式 Markdown 不再渲染尾光标或空转定时器）。
- [x] **2026-12-18 实机验收（`agy 1.5.32` · `Gemini 4 Neon` · `auto` 模式）**：在独立 `HARN_HOME`、临时 Git 仓库、未继承 `HARN_SOCKET` 的 `harnd` 与专用 Web 页面（经透明 stdio 代理核对原始 ACP 报文，复用本机登录）完成两条端到端用例，浏览器控制台与 `harnd` 均无 `WARN`/`ERROR`（drift 仅去重记录 `available_commands_update` 与 `session_info_update`）：
  - `elicitation/create` 表单问答（12 条事件）：提示调用 `ask_question` 后，`agy` 发出 `mode: "form"` 请求（单选 `oneOf` + 多选 `items.anyOf` 及可选 `*_other` 文本字段）；在 Web 勾选 `Blue` 与 `Alpha`/`Gamma` 提交后，报文返回 `{"action":"accept","content":{"q1":"2","q2":["1","3"]}}`，省略未填可选项，模型回复 `Color: Blue; Tags: Alpha, Gamma`（`end_turn`），落盘 `question_answered` 为 `{"q1":["Blue"],"q2":["Alpha","Gamma"]}`，刷新后回放无残留待决卡片。
  - Stop 后重启与 `session/resume` 续发（20 条事件）：首轮约定随机标记并收到 `ACK`；次轮在流式输出途中点击 Web `Stop`，报文确认 `session/cancel` → `stopReason: "cancelled"` → 直接关闭 stdin（0 条 `session/close`）→ 旧 `agy` 进程以 `exit_code=0` 退出，`harnd` 在线程转 `idle` 前记录 `closed agent session cleanly`；第三轮续发拉起新 `agy` 进程，以同一 `sessionId` 发送 `session/resume`（重新接入 `WorkerBridge` 并重设 `mode=auto`），成功回忆首轮标记（`end_turn`），刷新后三轮记录与 `Turn interrupted` 状态回放一致。
  - 仅由自动化 / mock / 回放覆盖的分支：敏感字段（`password`/`writeOnly`）脱敏、空表单确认与 `decline`、取消后卡死的 `shutdown_timeout` 超时强杀，以及 `CancelOwner::Caller` 兜底路径。

## 后续候选

| 优先级 | 能力 | 下一步需要解决的问题 |
| --- | --- | --- |
| P1 | 运行中引导 Steering | 实测追加 prompt 会改变当前回答，两个请求均可能返回 `end_turn`。先定义单轮归属、取消与用量结算。保留独立的 Queue next，引导失败保留草稿 |
| P1 | Slash Commands 与原生附件 | 命令使用会话下发列表。图片、音频、视频和 PDF 分别验证输入格式与队列持久化；`elicitation.form` 已在 A5 落地，`url` 形态暂未启用 |
| P2 | 分叉与原生会话列表 | 实测 `session/fork` 可通过 `_meta.jetbrains.air.fork.messageId` 指定消息。先验证多轮截断位置、历史映射及 SDK 的 `unstable_session_fork` 特性 |
| P2 | 多根工作区与 MCP 预加载 | 已验证 HTTP MCP 工具发现。后续验证额外目录访问范围和按需加载行为，再决定是否开放预加载配置 |

## 交付检查

1. 每项沿用 [ACP 回放](../../crates/harn-agent/tests/agent/acp/replay.rs) 和 [Mock 进程测试](../../crates/harn-agent/tests/agent/acp/live.rs)，新增最小脱敏样本，覆盖实际行为与扩展缺失。协议变更由 `harn-protocol` 同步生成 TypeScript。
2. 按仓库要求执行 `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo doc --workspace --no-deps`、`cargo test --workspace`。涉及 Web 时在 `apps/web` 执行 `npm run typecheck`、`npm test`、`npm run build`。
3. 使用临时 Git 工作区、独立 `HARN_HOME`、未继承 `HARN_SOCKET` 的 daemon 和专用 Web 页面，添加 `DriverKind::Agy` 实例。验证 Web → daemon → ACP → 真实模型，记录版本、实际模型、通过项和仅回放覆盖项。结束后清理测试资源，不改动体验服务。

## 协议依据

- [Google ACP 集成指南](https://antigravity.google/docs/ide/extensions/acp/) · [权限规则](https://antigravity.google/docs/permissions/) · [Google 更新日志](https://antigravity.google/docs/changelog/)
- [ACP v1 会话配置](https://agentclientprotocol.com/protocol/v1/session-config-options) · [ACP 扩展约定](https://agentclientprotocol.com/protocol/v1/extensibility)
