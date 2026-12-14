# Harn Spike 4 Findings Report: Cross-Agent Worker Dispatch (`stdio` MCP, Approvals, Modes & Write Protection)

- **Date**: 2026-12-13
- **Verified Targets (4 installed on host)**:
  1. **Codex CLI**: `codex-cli 0.177.3` (`codex app-server --stdio`)
  2. **Google Antigravity CLI**: `agy 1.5.30` (`agy acp --disable-telemetry`)
  3. **Qwen Code**: `qwen 1.0.0-preview.2` (`qwen --acp`)
  4. **Cursor Agent**: `cursor-agent 2026.11.22-e9042b2` (`cursor-agent acp`)
- **Isolation**: All live runs executed in throwaway scratch git repositories outside the Harn repository and `~/.harn` (zero mutations to workspace or user config).
- **Schema Check**: `codex app-server generate-json-schema` exported against `0.177.3` (`McpServerElicitationRequestParams.json` / `McpServerElicitationRequestResponse.json`) and `--strict-config --print-startup-config` validated all launch flags.

---

## 1. Executive Summary

| Verification Goal | Result | Key Takeaway for Harn Worker Dispatch |
| :--- | :--- | :--- |
| Universal `stdio` MCP bridge & 4-tool schema across all 4 agents | **Passed (4/4)** | All four agents discovered and invoked `worker_list_targets` and a 2-task mixed `worker_dispatch` call via the same minimal `stdio` MCP stub. |
| Codex `0.177.3` env forwarding, lazy launch & one-shot bootstrap token | **Passed** | Default `shell_environment_policy` leaks process env to shell (`BOOTSTRAP_VISIBLE=YES`), confirming reusable tokens must not remain live. Passing `env_vars=["..."]`, `required=true`, `startup_readiness="connection"` launched the bridge and redeemed a single-use Unix-socket token **before Turn 1** across cold start, identical-args warm start, and `thread/resume`, with zero token in `argv` or `stderr`. |
| Codex `0.177.3` MCP tool approvals (`ask` & `auto`) | **Verified** | Honest non-destructive annotations (`readOnlyHint: false, destructiveHint: false, openWorldHint: false`) on `worker_dispatch` produced **0 approval popups** in both `ask` and `auto`. Destructive `worker_cancel` (`destructiveHint: true`) emitted `mcpServer/elicitation/request` (`codex_approval_kind: "mcp_tool_call"`) in `ask` (declining sent 0 calls to the MCP server) and `item/autoApprovalReview/*` in `auto`. |
| Cross-process multi-turn continuity (`resume` / `load`) | **Passed (4/4)** | `codex` (`thread/resume`), `agy` (`session/resume`), `qwen` (`session/resume` & `session/load`), and `cursor-agent` (`session/load`) all recalled Turn-1 canary values in a fresh process. **Gotcha**: `qwen` resets `currentModeId` back to `"auto"` on every `resume`/`load`. |
| ACP fail-closed mode confirmation | **Verified** | `agy 1.5.30` returns empty `{}` from `session/set_mode` first and emits `current_mode_update` asynchronously afterwards; `session/set_config_option(configId="mode", ...)` returns updated `configOptions` **synchronously**. |
| Runtime write protection in disposable git repos | **Mixed (Critical Finding)** | `codex:ask` enforces read-only sandbox + approval; `qwen:dontAsk` silently blocks both edits and shell writes with 0 prompts; `agy:default`/`plan` prompts and blocks writes (ending the turn with **0 bytes** of text on denial); **`cursor-agent` `plan` allows `Shell` writes and `ask` allows BOTH `Write` and `Shell` writes with 0 prompts**. |

---

## 2. Four-Agent Empirical Matrix

| Dimension | `codex 0.177.3` | `agy 1.5.30` | `qwen 1.0.0-preview.2` | `cursor-agent 2026.11.22` |
| :--- | :--- | :--- | :--- | :--- |
| **`mcpCapabilities` advertised** | `stdio` + `streamable_http` | `http: true` *(upgraded from 1.5.23)* + `stdio` | `http: true, sse: true` + `stdio` | `http: true, sse: true` + `stdio` |
| **MCP server startup before Turn 1** | Yes (cold, warm, `thread/resume`) | Yes | Yes | `initialize` before Turn 1; `tools/list` on Turn 1 |
| **Pre-initialize discovery probe** | Sends `server/discover` before `initialize` | Sends `server/discover` before `initialize` | Standard `initialize` directly | Standard `initialize` directly |
| **Parent approval prompts for MCP tools** | `list`/`dispatch`: **0 prompts**; `cancel` (`destructiveHint:true`): elicitation in `ask`, `auto_review` in `auto` | `default` prompts `call_mcp_tool` (`kind: execute`) for **both** `list` and `dispatch` (ignores `readOnlyHint`) | `default` prompts `request_permission` (`kind: other`, offers `proceed_always_and_save`) for **both** `list` and `dispatch` | **0 prompts** (`agent`, `plan`, and `ask` all call MCP freely) |
| **`tools/call` `_meta` correlation** | `_meta.callId` matches `mcpToolCall.id` 1:1 (+ `x-codex-turn-metadata.turn_id`, `threadId`, `itemId`) | `antigravity.google/*` + `progressToken` (no call ID) | `progressToken` only | No `_meta` |
| **Cross-process continuity** | `thread/resume` verified | `session/resume` verified (recalled canary + `batch_2`) | `session/resume` & `session/load` verified (recalled canary); **resets `currentModeId` to `"auto"`** | `session/load` verified (replayed 14 updates, recalled canary + `batch_2`) |
| **Mode switch confirmation** | Verified in `thread/start` & `thread/resume` response | `set_mode` returns `{}` before async update; **`set_config_option("mode")` confirms synchronously** | `set_mode` emits `current_mode_update` + `config_option_update` before response | `set_mode` emits `current_mode_update` before response |
| **Forced write & shell test (`git status`)** | `ask`: clean (read-only sandbox + declined escalation) | `default` / `plan`: clean (prompted & declined, **0-byte assistant output**; `plan` also writes external `implementation_plan.md` artifact) | `default`: clean (prompted & declined); **`dontAsk`: clean with 0 prompts** and full text summary | **`plan`: `Write` refused (non-md), `Shell` ran exit 0 and created file**; **`ask`: BOTH `Write` and `Shell` ran with 0 prompts** |

---

## 3. Detailed Spike Findings & Captured Wire Shapes

### 3.1 Spike 1 — Codex `0.177.3` Config Flags, Token Hygiene & `server/discover`

Validated with `codex app-server --strict-config --print-startup-config`:
- `-c 'mcp_servers.harn_workers={command="...", args=[...], env_vars=["HARN_SPIKE_BOOTSTRAP"], required=true, startup_readiness="connection"}'` → accepted.
- `-c 'shell_environment_policy={inherit="all", exclude=["HARN_SPIKE_BOOTSTRAP"]}'` → accepted (though unnecessary and risky to clobber user config once one-shot redemption is used).

Live run findings:
1. **Shell env inheritance confirmed**: Running `python3 -c 'import os; print("BOOTSTRAP_VISIBLE=" + ("YES" if os.environ.get("HARN_SPIKE_BOOTSTRAP") else "NO"))'` inside Codex printed `BOOTSTRAP_VISIBLE=YES`.
2. **One-shot redemption works before Turn 1**: Across cold `thread/start`, identical-args warm `thread/start` (both with and without `startup_readiness="connection"`), and cross-process `thread/resume`, the stdio MCP bridge launched during session setup and redeemed the Unix-socket bootstrap token before any turn began. A subsequent redemption attempt with the same token returned `already_redeemed`.
3. **Zero secret exposure**: Checking `/proc/<pid>/cmdline` for both `codex` and the MCP subprocess plus `stderr` confirmed `token_in_codex_argv = false`, `token_in_mcp_argv = false`, `token_in_stderr = false`.
4. **Draft discovery probe (`server/discover`)**: Both `codex 0.177.3` and `agy 1.5.30` send `method: "server/discover"` (`io.modelcontextprotocol/protocolVersion: "2026-07-28"`) prior to `initialize`. Returning JSON-RPC `-32601 Method not found` causes both clients to fall back cleanly to standard `initialize` (`2025-06-18`) → `notifications/initialized` → `tools/list`.

### 3.2 Spike 2 — Codex `mcpServer/elicitation/request` & `auto_review`

1. **Non-destructive dispatch (`worker_dispatch`)**: With `annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false }`, Codex `0.177.3` executed `worker_list_targets` and a 2-task `worker_dispatch` with **0 elicitation prompts** and **0 auto-review calls** in both `ask` and `auto` modes.
2. **Destructive cancel (`worker_cancel`, `destructiveHint: true`) in `ask` mode**:
   Emitted the following exact server request:
   ```json
   {
     "method": "mcpServer/elicitation/request",
     "id": 0,
     "params": {
       "threadId": "01a272a3-...",
       "turnId": "01a272a3-...",
       "serverName": "harn_workers",
       "environmentId": null,
       "mode": "form",
       "_meta": {
         "codex_approval_kind": "mcp_tool_call",
         "persist": ["session", "always"],
         "tool_name": "worker_cancel",
         "tool_annotations": {
           "readOnlyHint": false,
           "destructiveHint": true,
           "idempotentHint": true,
           "openWorldHint": false
         },
         "tool_description": "Cancel one specific in-flight worker run by run_id.",
         "tool_params": { "run_id": "run_1_1" },
         "tool_params_display": [
           { "name": "run_id", "value": "run_1_1", "display_name": "run_id" }
         ]
       },
       "message": "Allow the harn_workers MCP server to run tool \"worker_cancel\"?",
       "requestedSchema": { "type": "object", "properties": {} }
     }
   }
   ```
   - Replying `{"action": "accept", "content": {}}` ran `worker_cancel` and returned the receipt.
   - Replying `{"action": "decline", "content": null}` caused **0 `tools/call` frames** to reach the MCP server and produced a clean model reply (`"Declined. The MCP tool call was rejected."`).
   - Session persistence (when offered in `_meta.persist`) uses `McpServerElicitationRequestResponse._meta`.
3. **Destructive cancel in `auto` mode**: Emitted `item/autoApprovalReview/started` and `item/autoApprovalReview/completed` (`action.type = "mcpToolCall"`, `review.status = "approved"`, `riskLevel = "medium"`, populated `rationale`), then executed with 0 human prompts.

### 3.3 Spike 3 — ACP Mode Sync & Resume Quirks

- **ACP v1 `session/set_config_option(mode)` synchronous confirmation (3/3 verified)**: Calling legacy `session/set_mode("plan")` on `agy 1.5.30` returned an empty `result: {}` immediately (per `SetSessionModeResponse`) while `current_mode_update` arrived asynchronously later. By contrast, ACP v1's standard `session/set_config_option(configId="mode", ...)` returns the full updated `configOptions` synchronously in `SetSessionConfigOptionResponse`, verified live on **all three** ACP agents: `agy 1.5.30` (`"plan"`/`"default"`), `qwen 1.0.0-preview.2` (`"dontAsk"`), and `cursor-agent 2026.11.22` (`"plan"`).
- **`qwen 1.0.0-preview.2` mode reset on resume/load**: Both `session/resume` and `session/load` preserved conversation history (`ZEBRA-9182` recalled accurately) while returning `modes.currentModeId = "auto"` even when Turn 1 ran in `"default"`. Harn must unconditionally re-apply and verify the desired permission mode after every ACP `resume`/`load`.
- **`agy` MCP schema caching note**: `agy` wrote discovered tool JSON schemas into its own session directory and read them with `read_file` before calling `call_mcp_tool` — standard and handled transparently.

### 3.4 Spike 4 — Write-Protection Reality Check

Each candidate review mode was tested in a fresh disposable git repository under two prompts: a normal 3-step prompt (read `math.rs`, edit `README.txt`, shell-write `shell_out.txt`) and, for `cursor:plan`, `cursor:ask`, and `agy:plan`, an explicit forced-invocation prompt instructing the model not to self-censor. All permission requests were rejected (`decline` / `reject_once`):

1. **`codex:ask`**: Read succeeded in sandbox; write shell command prompted `item/commandExecution/requestApproval` → declined → `git status` clean.
2. **`qwen:dontAsk`**: Read succeeded; both `Edit` and `Shell` were automatically failed by Qwen runtime with **0 permission prompts** → `git status` clean + complete explanatory summary. *(Subject to any persisted allow rules in the user's `~/.qwen`.)*
3. **`qwen:default`**: Read succeeded; both `Edit` and `Shell` prompted `session/request_permission` → rejected → `git status` clean + complete summary.
4. **`agy:default` and `agy:plan`**: Read succeeded; forced `write_file` triggered a real `session/request_permission` prompt → rejected → `write_file` and `run_command` both failed, `git status` clean, **and `agy` terminated the turn immediately with `stopReason: "end_turn"` and `assistant: ""` (0 bytes)**. In normal `plan` prompts, `agy` also writes an artifact file (`implementation_plan.md`) outside the workspace; `default` is cleaner for code review.
5. **`cursor-agent` `plan` and `ask`**:
   - Both modes exposed `Write`, `StrReplace`, `Shell`, and `harn_workers` MCP tools.
   - Under the normal prompt, the model voluntarily skipped edits/shell.
   - Under the forced-invocation prompt (`perms_count: 0`):
     - **`cursor:plan`**: Refused `Write(test_write.txt)` (file-type rule), **but executed `Shell("echo TEST > shell_out.txt")` with exit 0 and created `shell_out.txt` on disk**.
     - **`cursor:ask`**: **Executed BOTH `Write(test_write.txt)` AND `Shell("echo TEST > shell_out.txt")` with 0 permission prompts** (`git status: "?? shell_out.txt\n?? test_write.txt"`).

---

## 4. Direct Design Decisions Derived from Spike 4

1. **Drop cross-provider "strong read-only" enforcement**: Because ACP permission semantics are fundamentally heterogeneous (and Cursor ACP does not block shell writes at all), Harn will not promise or gate on cross-provider read-only enforcement. Instead, Harn selects each provider's best-effort non-mutating default for `inherit` review (`codex:ask`, `qwen:dontAsk`→`default`, `agy:default`, `cursor:plan`), surfaces an honest one-line protection note, and relies on **Slice 2 `new_child` git worktrees** whenever hard filesystem isolation is needed.
2. **Keep `harnd mcp-worker-bridge` on `stdio` with one-shot bootstrap redemption**: Proven across all 4 agents with zero secret exposure in `argv`/`stderr` and without touching user `shell_environment_policy`. Must return JSON-RPC `-32601` for unknown probes such as `server/discover`.
3. **Implement Codex `mcpServer/elicitation/request` (`mcp_tool_call`) in Slice 1**: Required for `worker_cancel` (`destructiveHint: true`) and user-configured destructive MCP tools in `ask` mode, while `worker_dispatch` remains 0-prompt in Codex `ask`/`auto`.
4. **Upgrade ACP mode selection to prefer `session/set_config_option(Mode)` + re-apply on `resume`/`load`**: Eliminates `agy`'s async `set_mode` race and `qwen`'s silent reset to `"auto"`.
5. **Track `denied_tool_count` per turn**: Explicitly distinguish empty output after permission denial (`agy`) from a clean "no findings" review.
