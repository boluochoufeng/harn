# Harn Spike 2 Findings Report: `agent-client-protocol` (`5.6.1`) Multi-Agent Verification

- **Date**: 2026-12-03
- **Rust SDK Verified**: `agent-client-protocol = { version = "5.6.1", features = ["process", "unstable_end_turn_token_usage"] }` (`agent-client-protocol-schema 1.22.0`) on `rustc 1.100.0` (Edition 2024)
- **Native ACP Agents Tested (3 installed on host)**:
  1. **Google Antigravity CLI (`agy 1.5.23`)** → `agy acp --disable-telemetry`
  2. **Qwen Code 1.0 Preview (`qwen 1.0.0-preview.2`)** → `qwen --acp` *(undocumented/hidden flag; `--experimental-acp` is rejected)*
  3. **Cursor Agent (`cursor-agent 2026.11.22-e9042b2`)** → `cursor-agent acp`
  - *Note*: `opencode` is not installed on this host and was not installed unprompted; all 3 installed native ACP agents ran end-to-end through the **same vendor-neutral Rust binary** with zero vendor branches.
- **Fixture Validation**: All 4 scrubbed NDJSON fixtures passed PII/secret audits (**0 leaks**) and typed Rust deserialization via `agent_client_protocol::v1::schema` (**202/202 typed frames passed**).

---

## 1. Executive Summary

- **`agent-client-protocol 5.6.1` SDK verdict**: Clean, production-ready Rust 2024 ergonomics. `Client.v1()` + `AcpAgent::with_debug` supports typed handlers (`SessionNotification`, `RequestPermissionRequest`), native Unix process-group teardown (`process_group(0)` + `ChildGuard`), and built-in line-level wire tracing for fixture capture.
- **No vendor hacks required in `AcpDriver`**, **provided** `harn-agent` treats `agentInfo`, `modes`, `config_options`, `toolCallId`, `RequestId`, and `usage` defensively according to the real cross-agent differences documented below.

---

## 2. Cross-Agent Empirical Comparison Matrix

All three agents completed `initialize → session/new → session/prompt → session/update` under default `ClientCapabilities` (agent uses its own built-in tools; no client `fs`/`terminal` callbacks required):

| Dimension | `agy acp --disable-telemetry` (`1.5.23`) | `qwen --acp` (`1.0.0-preview.2`) | `cursor-agent acp` (`2026.11.22`) |
| :--- | :--- | :--- | :--- |
| **`agentInfo`** | `Antigravity ACP Server` (`1.5.23`) | `qwen-code` / `Qwen Code` (`1.0.0-preview.2`) | **`null` (`None`)** |
| **`authMethods`** | 4 (`oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform`) | `[]` *(uses local CLI auth)* | 1 (`cursor_login`) |
| **`mcpCapabilities`** | `http: false, sse: false` *(stdio only)* | `http: true, sse: true` | `http: true, sse: true` |
| **`sessionCapabilities`** | `loadSession`, `list`, `resume`, `close`, `additionalDirectories`, `auth.logout` | `loadSession`, `list`, `resume`, `close`, `delete`, `additionalDirectories` | `loadSession`, `list` only *(no `resume`/`close`/`additionalDirectories`)* |
| **Initial `mode` on `session/new`** | `"default"` *(ask before edits/commands)* | **`"auto"`** *(safety classifier auto-approves!)* | `"agent"` *(full tool access)* |
| **Available `modes`** | `default`, `accept-edits`, `auto`, `plan` | `default`, `acceptEdits`, `auto`, `dontAsk`, `yolo` | `agent`, `plan`, **`ask`** *(Q&A only — no edits/commands!)* |
| **`config_options`** | `model` (8), `thought_level` (4), `mode` (4) | `mode` (5), `model` (1) | `mode` (3), `model` (52, bracketed variants e.g. `grok-4.6[effort=high,fast=true]`) |
| **Reasoning (`agent_thought_chunk`)** | Yes *(when reasoning triggers)* | Yes *(36–62 chunks/turn)* | Yes *(4 chunks/turn)* |
| **Tool call lifecycle** | `InProgress` → `Pending` (perm) → `InProgress` → `Completed`/`Failed` | `Pending` → `Completed`/`Failed` *(parallel Read + Execute)* | `Pending` → `InProgress` → `Completed` *(opaque `toolCallId` contains `\n`!)* |
| **`request_permission` options** | `[Allow(AllowOnce), Deny(RejectOnce)]` *(string req `id`)* | `[Always allow "python3"(AllowAlways, optionId="proceed_always_and_save"), Allow(AllowOnce), Reject(RejectOnce)]` *(int req `id`)* | Not triggered in `agent` mode for read/python3 |
| **Behavior on `RejectOnce`** | Tool `Failed` → **ends turn immediately** (`stopReason: end_turn`, 0 text) | Tool `Failed` → **continues turn** & runs fallback command | N/A |
| **Cancellation (`session/cancel`)** | Verified live → `stopReason: "cancelled"` | Supported by ACP v1 *(not separately captured)* | Supported by ACP v1 *(not separately captured)* |
| **Token / Context Usage** | Live `UsageUpdate(used, size=1048576)` **and** `PromptResponse.usage` (`input`, `output`, `thought`, `cached_read`) | `PromptResponse.usage` + `_meta.quota` present but **all `0`** on `token-plan/qwen4-max`; no `UsageUpdate` | **`usage: None`**, no `UsageUpdate` |

---

## 3. Critical Real-World Gotchas for `harn-agent`

1. **Never assume `session/new` starts in an interactive-approval mode**:
   - `qwen --acp` defaults to `currentModeId = "auto"`, so commands run without prompting unless the client explicitly invokes `session/set_mode` (`mode_id = "default"`). Verified live: calling `session/set_mode("default")` emitted `current_mode_update` + `config_option_update` and immediately caused shell tools to block on `session/request_permission`.
2. **Never hardcode `"ask"` as a universal ACP mode ID**:
   - Mode IDs and semantics are strictly agent-defined (`agy`: `"default"`, `qwen`: `"default"` vs `"dontAsk"`, `cursor-agent`: `"ask"` means **read-only Q&A without tools**, NOT per-tool approval).
   - **Rule**: Populate `DriverCapabilities.native_permission_modes` dynamically from `NewSessionResponse.modes` / `config_options(category="mode")` (carrying `id`, `name`, and `description`). On **Tab Hand Off**, map to the target ACP agent's safest interactive mode (`"default"` if present, else avoid `"yolo"`/`"auto"`/`"bypass*"` and let the Hand Off modal display the resolved target mode explicitly).
3. **`AllowAlways` may persist beyond the current session**:
   - `qwen --acp` exposes `kind: allow_always` with `optionId: "proceed_always_and_save"` (`Always allow "python3"`). Harn's approval card should render each ACP `PermissionOption.name` verbatim (grouped by `PermissionOptionKind`) rather than relabeling every `AllowAlways` as "session-only".
4. **Defensive parsing for optional/opaque ACP fields**:
   - `InitializeResponse.agent_info` can be `None` (`cursor-agent`). Fall back to configured `acp_registry_id` / binary name for display.
   - `ToolCallId` is an opaque string that can contain newlines (`cursor-agent`: `"call-...-0\nfc_..._0"`). Never split logs/keys on `\n` or assume URL-safe IDs.
   - `RequestPermissionRequest` uses `RequestId` (string in `agy`, integer in `qwen`) — already handled cleanly by `agent-client-protocol`.
   - `Usage` is optional and may be `None` or all-zero (`qwen` token-plan). Enable `unstable_end_turn_token_usage` on `agent-client-protocol` so `PromptResponse.usage` is parsed when available, and render `—` in the HUD when unreported.
5. **Dual-Layer Coexistence via ACP `NewSessionRequest`**:
   - `NewSessionRequest` natively accepts `mcp_servers`, `additional_directories`, `system_prompt`, and `config_options` — allowing Harn to overlay shared MCP servers and workspace instructions at launch time without mutating `~/.config/opencode`, `~/.qwen`, or `~/.gemini` on disk. Check `agentCapabilities.mcpCapabilities` (`http`/`sse`) before passing non-stdio MCP servers (e.g., `agy` advertises `http: false, sse: false`).

---

## 4. `AgentDriver` / `harn-protocol` Refinement Summary

Combined with Spike 1, `AgentDriver` cleanly abstracts both **Native Codex** and **Generic ACP** with zero vendor-specific branches in `harnd` / UI once three small refinements are applied in Slice 0/1:
1. **Rich `PermissionModeOption` metadata** (`id`, `label`, `description`, `is_read_only_hint?`) inside `DriverHealth` / session state rather than bare `Vec<String>`, so UI renders honest native descriptions for both Codex and arbitrary ACP agents.
2. **Dynamic `ApprovalOption[]` on `ApprovalRequested`** (or structured `ApprovalPrompt`): preserve ACP's native `PermissionOption { option_id, name, kind }` alongside Codex's fixed actions so `AllowAlways` labels like `Always allow "python3"` stay honest.
3. **Optional `UsageReport`**: treat both streaming context usage (`used` / `context_window`) and end-of-turn token counts (`input`, `output`, `cached_read`, `thought`) as optional fields so Codex, Antigravity, Qwen, and Cursor map uniformly without fake zeros.

---

## 5. Scrubbed ACP Replay Fixtures Inventory

Stored under [crates/harn-agent/tests/fixtures/](../../crates/harn-agent/tests/fixtures/):

| Fixture File | Agent & Version | Frames | Verified Coverage |
| :--- | :--- | ---: | :--- |
| [acp_agy_turn.ndjson](../../crates/harn-agent/tests/fixtures/acp_agy_turn.ndjson) | `agy 1.5.23` | 25 | Handshake, `modes`+`configOptions`, live `usage_update`, `tool_call` (Read + Execute), `request_permission` (`AllowOnce`), `agent_message_chunk`, `PromptResponse.usage`, Turn 2 `session/cancel` → `cancelled` |
| [acp_agy_deny.ndjson](../../crates/harn-agent/tests/fixtures/acp_agy_deny.ndjson) | `agy 1.5.23` | 20 | `agent_thought_chunk`, `request_permission` (`RejectOnce`) → tool `failed` + immediate `end_turn` |
| [acp_agy_1_5_31_subagent.ndjson](../../crates/harn-agent/tests/fixtures/acp_agy_1_5_31_subagent.ndjson) | `agy 1.5.31` | 25 | `invoke_subagent` (`kind: other`, `Role: File Reader`), `messageId` (`step-1`/`step-3`/`step-5`), step-ending `usage_update` with `_meta.antigravity.turnUsage`, multi-step reasoning/message separation |
| [acp_qwen_turn.ndjson](../../crates/harn-agent/tests/fixtures/acp_qwen_turn.ndjson) | `qwen 1.0.0-preview.2` | 101 | Initial `auto` mode → `session/set_mode("default")` (`current_mode_update` + `config_option_update`), 62 `agent_thought_chunk`, parallel tools, `request_permission` #1 (`RejectOnce` + continuation) & #2 (`AllowOnce`), `agent_message_chunk`, zero-token `usage` |
| [acp_cursor_turn.ndjson](../../crates/harn-agent/tests/fixtures/acp_cursor_turn.ndjson) | `cursor-agent 2026.11.22` | 57 | `agentInfo: null`, `modes: [agent, plan, ask]`, 52 config models, newline `toolCallId`, `agent_thought_chunk` + `agent_message_chunk`, `usage: None` |
