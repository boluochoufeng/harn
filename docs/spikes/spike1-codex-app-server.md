# Harn Spike 1 Findings Report: `codex app-server` Protocol & `CODEX_HOME` Isolation

- **Date**: 2026-12-03
- **Verified Target**: `~/.local/bin/codex` → **`codex-cli 0.173.0`** on Linux `x86_64` (`7.0.0-44-generic`)
- **Workspace Status**: `repository root` left completely untouched; all live probes ran in throwaway sandboxes (cleaned up after capture).
- **Schema & Fixture Validation**: All 7 scrubbed NDJSON fixtures passed both PII/secret redaction audits (**0 leaks**) and full Draft-07 `jsonschema` validation against `codex app-server generate-json-schema` (**0 errors**).

---

## 1. Executive Summary

| Verification Goal | Result | Key Takeaway for `harn-agent` / `harn-ledger` |
| :--- | :--- | :--- |
| Stdio JSON-RPC framing & handshake | **Verified** | Wire NDJSON **omits `"jsonrpc": "2.0"`** on server frames and appends `"emittedAtMs"` on notifications. Client/server `id` spaces overlap (`0, 1, ...` vs `1, 2, ...`). |
| Thread & Turn lifecycle (`start` / `resume` / `interrupt` / `delete`) | **Verified** | Cross-process `thread/resume` restores full conversation context after restarting `codex app-server`. `turn/completed` (not `thread/status/changed -> idle`) is the authoritative turn boundary. |
| Streaming items (text, reasoning, shell, fileChange) | **Verified** | `agentMessage` distinguishes `phase: "commentary" \| "final_answer"`. `turn/completed.turn.items` uses `itemsView: "summary"` (omits intermediate tool calls) — must stream and persist items incrementally. |
| Approval / Permission flows | **Verified** | `approvalPolicy` × `sandbox` plus `approvalsReviewer` (mapped to Harn's 4 modes: `own`/`ask`/`auto`/`full-access`). `item/fileChange/requestApproval` carries only `itemId` — file diffs must be joined from the prior `item/started(type="fileChange")` item. |
| Token usage, quota & error semantics | **Verified** | `account/rateLimits/updated` pushes automatically per model call (Unix seconds `resetsAt`, sparse fields). Transient `error` frames carry `willRetry: true`; terminal failures emit `systemError` → `error(willRetry: false)` → `turn/completed(failed)`. |
| `CODEX_HOME` multi-account isolation | **Passed** | 100% isolated across concurrent processes (independent config, `-c` overrides, login/logout) with **zero mutation** to `~/.codex` (`added=[] removed=[] changed=[]`). Pass `-c 'cli_auth_credentials_store="file"'` defensively for cross-platform safety; expect ~97 MB disk footprint per isolated account after plugin sync. |

---

## 2. CLI Surface & Dual-Layer Coexistence Findings

Confirmed via `codex app-server --help`:
- **Transport**: `codex app-server --stdio` (equivalent to `--listen stdio://`). Also supports `unix://PATH`, `ws://IP:PORT`, and `daemon`/`proxy` subcommands.
- **Built-in Schema Export**: `codex app-server generate-json-schema [--experimental] --out <DIR>` and `generate-ts` — invaluable for CI drift checks when upstream Codex CLI updates.
- **Launch-time Config Overlay (`-c key=value`)**: Verified working concurrently with per-account `CODEX_HOME/config.toml` without mutating any disk config (`-c 'model_reasoning_effort="low"'` vs `"high"` on two live processes). Directly enables Harn's Dual-Layer Coexistence for shared MCP servers and account overrides.
- **Zero Default Outbound Telemetry**: `--analytics-default-enabled` help explicitly confirms *"Analytics are disabled by default for app-server."* Harn should never pass that flag.

---

## 3. Verified Wire Protocol & Lifecycle

### 3.1 Wire Framing Gotchas
1. **No `"jsonrpc": "2.0"` key**: Server responses, notifications, errors, and server-initiated requests omit `"jsonrpc"` (matching `JSONRPCMessage.json`):
   - Response: `{"id":1,"result":{...}}`
   - Error response: `{"id":4,"error":{"code":-32600,"message":"..."}}`
   - Notification: `{"method":"turn/started","params":{...},"emittedAtMs":1796316863390}`
   - Server Request: `{"method":"item/commandExecution/requestApproval","id":0,"params":{...}}`
   - Inbound client requests with `"jsonrpc":"2.0"` are accepted and ignored, but `CodexDriver` should omit `"jsonrpc"` to match the schema and **must not require** `"jsonrpc"` on inbound frames.
2. **Tolerate unknown fields & informational notifications**: Top-level `"emittedAtMs"` appears on wire notifications even though it is outside `params`, and sessions emit non-chat notifications (`remoteControl/status/changed`, `account/updated`, `mcpServer/startupStatus/updated`, `hook/started`, `hook/completed`). Never apply `#[serde(deny_unknown_fields)]` to wire frames.
3. **Separate Client/Server Request ID Maps**: Server-initiated requests (`item/*/requestApproval`) assign independent integer IDs starting at `0` (`0, 1, 2...`), colliding with client request IDs (`1, 2, 3...`). Route inbound frames by structure:
   - Has `method` + `id` → **ServerRequest** (store in `pending_server_requests`)
   - Has `method`, no `id` → **ServerNotification**
   - Has `id` + (`result` or `error`), no `method` → **Response** to a client request (`pending_client_requests`)

### 3.2 Exact RPC Lifecycle Sequence
1. **Handshake**:
   - `C→S` `initialize`: `{"clientInfo":{"name":"harn","title":"Harn","version":"0.1.0"},"capabilities":{"experimentalApi":false}}`
   - `S→C` result: `{"userAgent":"...","codexHome":"...","platformFamily":"unix","platformOs":"linux"}`
   - `C→S` notification: `{"method":"initialized"}`
2. **Health / Discovery**:
   - `account/read` (`{"refreshToken":false}`) → `{ account: { type: "chatgpt" | "apiKey" | "amazonBedrock" | "gcp", ... } | null, requiresOpenaiAuth, userId, workspaceRouting }`
   - `model/list` (`{"includeHidden":false}`) → paginated `data[]` with `id`, `model`, `displayName`, `isDefault`, `defaultReasoningEffort`, `supportedReasoningEfforts`
   - `permissionProfile/list` (`{}`) → `[":read-only", ":workspace", ":danger-full-access"]` with `allowed: bool`
   - `configRequirements/read` → enterprise/managed policy constraints (`requirements`)
   - `account/rateLimits/read` → quota windows & credits (returns JSON-RPC `-32600` if unauthenticated)
3. **Thread & Turn**:
   - `thread/start`: `{ cwd, model?, approvalPolicy?, sandbox?, approvalsReviewer?, ephemeral }` → `{ thread: { id, ... }, approvalPolicy, approvalsReviewer, sandbox, ... }` (omitting `model`/`approvalPolicy`/`sandbox`/`approvalsReviewer` inherits `~/.codex/config.toml`)
   - `thread/resume`: `{ threadId, cwd, model?, approvalPolicy?, sandbox?, approvalsReviewer? }` → reloads persisted thread across process restarts (`turns` populated; verified memory retention on follow-up turn; omitting `model` or permission fields preserves existing/`config.toml` settings)
   - `thread/delete`: `{ threadId }` → `{}`
   - `turn/start`: `{ threadId, input: [{ type: "text", text }], effort?, summary?, approvalPolicy?, sandboxPolicy? }` → `{ turn: { id, status: "inProgress", ... } }` (Codex assigns its own UUIDv7 `turn.id`)
   - `turn/interrupt`: `{ threadId, turnId }` → `{}` followed by `thread/status/changed(idle)` and `turn/completed(status="interrupted")`

### 3.3 Streaming Items & Ordering Nuances
- **`agentMessage`**: Emits `item/started` → `item/agentMessage/delta` → `item/completed`. Contains `phase: "commentary" | "final_answer"`. A single turn frequently emits a `"commentary"` message before tool calls and a `"final_answer"` message afterward.
- **`reasoning`**: Emits `item/started(type="reasoning")` → `item/reasoning/summaryPartAdded(summaryIndex)` → `item/reasoning/summaryTextDelta(delta, summaryIndex)` → `item/completed(type="reasoning", summary: [...])`. Note: at `effort: "low"` some models emit 0 reasoning tokens and no reasoning item; `effort: "high"` + `summary: "detailed"` reliably streams reasoning summaries.
- **`commandExecution`**: Emits `item/started` (`command`, `cwd`, `commandActions[]`, `status: "inProgress"`) → optional `item/commandExecution/outputDelta` → `item/completed` (`aggregatedOutput`, `exitCode`, `durationMs`, `status: "completed" | "declined"`).
- **`fileChange`**: Emits `item/started` (`changes: [{ path, kind, diff }]`, `status: "inProgress"`) → approval (if required) → `item/completed` (`status: "completed"`) → `turn/diff/updated` (full unified git diff).
- **Turn completion**: `thread/status/changed({"type":"idle"})` fires **immediately before** `turn/completed`, and `turn/completed.turn` has `itemsView: "summary"` (containing only final answer items, not intermediate tool calls). Harn must record events from `item/started` / `item/completed` in real time and treat `turn/completed` as the end-of-turn barrier.

---

## 4. Honest Permission Modes & Approval Flow

### 4.1 Native Permission Axis Mapping (4-Mode Pattern)
Codex enforces permissions along `approvalPolicy` × `sandbox` plus `approvalsReviewer` (`"user"` vs `"auto_review"`). Rather than inventing a conflicting config layer, Harn exposes a clean 4-mode mapping so users keep their `~/.codex/config.toml` by default while explicit modes enforce exact wire axes:

| Harn Mode ID | Codex `approvalPolicy` | Codex `sandbox` | Codex `approvalsReviewer` | Enforcement Semantics |
| :--- | :--- | :--- | :--- | :--- |
| `own` *(default)* | *(omitted)* | *(omitted)* | *(omitted)* | Inherits the user's `~/.codex/config.toml` (or isolated `CODEX_HOME/config.toml`); Harn reads back effective `approvalPolicy` / `sandbox` / `approvalsReviewer` from `thread/start` & `thread/resume` responses to report the active mode honestly |
| `ask` *(Handoff target & fallback)* | `"on-request"` | `"read-only"` | `"user"` | Read-only sandbox with human approval on escalation; rejects silently enforced `"auto_review"` |
| `auto` | `"on-request"` | `"workspace-write"` | `"auto_review"` | Workspace-write sandbox with Codex's native automatic approval reviewer |
| `full-access` | `"never"` | `"danger-full-access"` | *(omitted)* | Full unsandboxed access without prompts; omits `approvalsReviewer` so managed org policies requiring `auto_review` do not reject `"never"`. Models listed in `configRequirements/read.autoReview.requiredOnModels` (including valid `<provider>/<slug>` aliases) can still have `danger-full-access` reduced to `workspaceWrite` even when `approvalsReviewer` is omitted, so Harn both filters those modes once the target model is known and verifies all requested axes on `thread/start` & `thread/resume` responses. Expose only when `:danger-full-access` is `allowed: true` in `permissionProfile/list` and permitted by `configRequirements/read` (which may also contain structured `{"granular": {...}}` policies) |

> [!NOTE]
> **Plan Mode**: In `codex-cli 0.173.0`, `turn/start.collaborationMode` (`mode: "plan" | "default"`) is gated behind `capabilities.experimentalApi: true`. Under the stable non-experimental handshake, `CodexDriver::capabilities().supports_plan_mode` truthfully reports `false` until Harn explicitly opts into experimental APIs.

### 4.2 Approval Requests & Response Mapping (Verified Live)
When waiting on human input, Codex emits `thread/status/changed` with `{"type":"active","activeFlags":["waitingOnApproval"]}` (or `"waitingOnUserInput"`), mapping cleanly to Harn's `ThreadStatus::NeedsDecision`.

| Server Request Method | Key Payload Fields | Harn `ApprovalDecision` → Codex Wire Response |
| :--- | :--- | :--- |
| `item/commandExecution/requestApproval` | `id`, `itemId`, `command?`, `cwd?`, `commandActions`, `networkApprovalContext?`, `reason?`, `kind?` | `AllowOnce` → `{"decision":"accept"}`<br>`AllowSession` → `{"decision":"acceptForSession"}`<br>`SelectOption` → matching native wire string<br>`Deny` → `{"decision":"decline"}` *(agent continues turn)*<br>*(Cancel turn)* → `{"decision":"cancel"}` |
| `item/fileChange/requestApproval` | `id`, `itemId`, `reason`, `grantRoot` | `AllowOnce` → `{"decision":"accept"}`<br>`AllowSession` → `{"decision":"acceptForSession"}`<br>`SelectOption` → matching native wire string<br>`Deny` → `{"decision":"decline"}` |
| `item/permissions/requestApproval` | `id`, `itemId`, `cwd`, `permissions`, `reason` | Grant with `{"permissions": ..., "scope": "turn" \| "session"}`; deny with empty `permissions` |
| `item/tool/requestUserInput` | `id`, `itemId`, `questions[]` (`options` nullable, `isOther`, `isSecret`), `isBlocking` | `{"answers": {"<question_id>": {"answers": [...]}}}` (maps to `question_asked` / `question_answered`) |

> [!IMPORTANT]
> **Critical Join Requirement for File Approvals**: Live capture (`codex_approval.ndjson` frames #85 & #89) proved that `item/fileChange/requestApproval` does **not** carry the file paths or diff hunks — it only sends `itemId`. The actual `changes: [{ path, kind, diff }]` array arrives in the preceding `item/started(type="fileChange")` notification. `CodexDriver` **must** cache in-flight `fileChange` items by `itemId` so the UI approval card can display the exact files and diff being approved.

Additional verified details:
- Every resolved server request triggers `serverRequest/resolved` (`{ threadId, requestId }`) followed by `thread/status/changed({"type":"active","activeFlags":[]})`.
- Neither `CommandExecutionApprovalDecision` nor `FileChangeApprovalDecision` accepts a free-text `reason` field on `"decline"`; `"decline"` cleanly lets the agent continue and adapt (verified live: declined `attempt-1`, agent immediately executed fallback `attempt-2-ok`), whereas `"cancel"` immediately interrupts the turn.
- Unsupported response-bearing server requests (e.g., `mcpServer/elicitation/request`, `item/tool/call`, `account/chatgptAuthTokens/refresh`) **must** receive a JSON-RPC `-32601` error response rather than being silently dropped, otherwise `codex app-server` hangs waiting for a reply.

---

## 5. Usage, Quota & Error Frame Semantics

### 5.1 Token Usage & Context Window
- `thread/tokenUsage/updated` arrives after each model call inside a turn:
  - `tokenUsage.total`: cumulative thread totals (`inputTokens`, `cachedInputTokens`, `cacheWriteInputTokens`, `outputTokens`, `reasoningOutputTokens`, `totalTokens`).
  - `tokenUsage.last`: latest model request usage (compare `last.totalTokens` / `last.inputTokens` against `modelContextWindow` for context-window occupancy HUD).

### 5.2 Quota / Rate-Limit Snapshots
- Pulled via `account/rateLimits/read` and pushed automatically per model call via `account/rateLimits/updated`:
  - Supports multiple quota buckets via `rateLimitsByLimitId` (e.g. `"codex"`, model-specific aliases), each with `primary` and optional `secondary` windows (`usedPercent`, `windowDurationMins`, `resetsAt`), `credits` (`hasCredits`, `unlimited`, `balance`), `planType`, and `rateLimitReachedType` (`snake_case`, e.g. `"rate_limit_reached"`).
  - **Unit conversion**: `resetsAt` is **Unix seconds** (`int64`), whereas Harn uses `*_ms` — multiply by `1000`.
  - **Sparse push updates**: `account/rateLimits/updated` may emit `null` for fields populated in `account/rateLimits/read` (observed live: `spendControlReached: false` in read vs `null` in push). Merge non-null fields onto cached snapshots rather than overwriting blindly.

### 5.3 Error & Rate-Limit Lifecycle
Verified live via unauthenticated isolated `CODEX_HOME` (`codex_auth_error.ndjson`):
1. `account/rateLimits/read` fails fast with JSON-RPC error `code: -32600` (`"codex account authentication required to read rate limits"`).
2. `turn/start` without credentials does **not** fail synchronously; it retries upstream WebSocket (`wss://`) 5 times and HTTPS (`https://`) 5 times (~25s total), emitting `error` notifications with `willRetry: true`.
3. Terminal failure emits three frames in order:
   1. `thread/status/changed` (`{"type":"systemError"}`)
   2. `error` (`willRetry: false`, `error: TurnError`)
   3. `turn/completed` (`status: "failed"`, `error: TurnError` — duplicate of the same `TurnError`)
4. `TurnError.codexErrorInfo` exposes structured variants (`"usageLimitExceeded"`, `"rateLimitExceeded"`, `"contextWindowExceeded"`, `"unauthorized"`, `"serverOverloaded"`, `"sandboxError"`, `{"httpConnectionFailed":{"httpStatusCode":401}}`, etc.).
5. **Driver rules**:
   - Ignore `error` notifications with `willRetry: true` for state-machine failure transitions (optionally surface as transient status text).
   - Deduplicate `error(willRetry: false)` and `turn/completed(status="failed")` into a single Harn `error` event.
   - Check `account/read` inside `probe_health` / pre-flight to fail fast with `-32020 driver_unavailable` on unauthenticated `ProviderInstance`s.

---

## 6. `CODEX_HOME` Multi-Account Isolation Results

Executed concurrent dual-account isolation test (`HOME_A`, `HOME_B`, plus `HOME_EMPTY`) while snapshotting `~/.codex` file paths, sizes, and `mtime_ns` before and after (without ever reading real credential files):

1. **Zero fallback to `~/.codex`**: Empty `CODEX_HOME` reported `InitializeResponse.codexHome == <CODEX_HOME>`, `account/read` returned `account: null` (`requiresOpenaiAuth: true`), and `config/read` reported only `[<CODEX_HOME>/config.toml, /etc/codex/config.toml]`.
2. **Concurrent independent accounts**: Simultaneous `app-server` processes for `HOME_A` (`model="gpt-6.2-sol"`, `-c model_reasoning_effort="low"`) and `HOME_B` (`model="gpt-6.1-sol"`, `-c model_reasoning_effort="high"`) independently logged in via `account/login/start(type="apiKey")`; calling `account/logout` in `HOME_A` cleared only `HOME_A` while `HOME_B` remained authenticated.
3. **Zero host side effects**: Before/after `stat` comparison of `~/.codex` confirmed `added=[] removed=[] changed=[]`.
4. **Two operational guardrails for `harn-ledger`**:
   - **Explicit file credential store**: `cli_auth_credentials_store` defaults to `"file"` on Linux, but Harn should always launch isolated Codex instances with `-c 'cli_auth_credentials_store="file"'` so macOS Keychain cannot share tokens across `CODEX_HOME` directories.
   - **Per-account disk footprint**: Initialized `CODEX_HOME` starts at ~1.2 MB and expands to **~97 MB** once background `.tmp/plugins/` sync finishes. Keep `isolated_home_dir` strictly **per `ProviderInstance` (account)** — never per workspace or per thread.

---

## 7. Recommended Adjustments to `harn-protocol-and-schema.md` (Slice 0/1)

The existing architecture & Turso DDL (`0001_init.sql`) hold up cleanly without any table schema breakage. Five targeted refinements should be applied when authoring `crates/harn-protocol` and `crates/harn-agent`:

1. **Decouple `TurnId` from provider turn IDs**: `turn/start` returns Codex's own UUIDv7 `turn.id`. `AgentSession::send_turn` should treat Harn's `TurnId` as the canonical app ID and maintain an internal `provider_turn_id <-> TurnId` mapping inside `CodexSession` (needed for `turn/interrupt`).
2. **Make capabilities instance-aware in `DriverHealth`**: Keep static baseline capabilities on `AgentDriver::capabilities()`, and report resolved instance-specific `allowed_permission_modes` + available `models` inside `DriverHealth` (populated from `permissionProfile/list`, `configRequirements/read`, and `model/list`).
3. **Refine `ApprovalDecision` & approval payloads**:
   - Clarify that `ApprovalDecision::Deny { reason }` maps to Codex `"decline"` (agent continues turn; free-text `reason` is persisted in Harn's `approval_resolved` event even though Codex's wire schema does not accept it). Consider whether to add `DenyAndCancel` (→ Codex `"cancel"`) or keep cancellation exclusively on `thread.cancel_turn`.
   - Enrich `DriverEvent::ApprovalRequested` with a structured `ApprovalAction` enum (`CommandExecution { command, cwd, actions }`, `FileChange { changes }`, `Permissions { requested }`) so the UI renders diffs for file approvals reliably.
4. **Enrich `usage_reported` & `assistant_message` event payloads**:
   - Add optional `phase` (`commentary` | `final_answer`) on `assistant_message` payloads.
   - Include `cached_input_tokens`, `reasoning_output_tokens`, `last_input_tokens`, and `model_context_window` inside `usage_reported` `payload_json` (no DDL change needed).
5. **Expand `QuotaSnapshot` for multi-bucket/multi-window data**:
   - Store `plan_type`, `ordinary_usage_allowed`, `buckets[]` (`limit_id`, `primary`, `secondary`, `credits`, `rate_limit_reached_type`) with `resets_at_ms: Option<i64>` and sparse-merge semantics for `account/rateLimits/updated`.

---

## 8. Scrubbed Replay Fixtures Inventory

All fixtures are stored under [crates/harn-agent/tests/fixtures/](../../crates/harn-agent/tests/fixtures/) in bidirectional NDJSON envelope format (`{"direction":"client_to_server"|"server_to_client","frame":{...}}`):

| Fixture File | Provenance | Frames | Verified Coverage |
| :--- | :--- | ---: | :--- |
| [codex_basic_turn.ndjson](../../crates/harn-agent/tests/fixtures/codex_basic_turn.ndjson) | **Live capture** | 62 | Handshake, `account/rateLimits/read`, `thread/start`, commentary + `commandExecution` (`cat hello.txt`) + `final_answer` streaming deltas, `thread/tokenUsage/updated`, `account/rateLimits/updated`, `turn/completed` |
| [codex_reasoning_turn.ndjson](../../crates/harn-agent/tests/fixtures/codex_reasoning_turn.ndjson) | **Live capture** | 33 | `item/started(reasoning)` → `item/reasoning/summaryPartAdded` → `item/reasoning/summaryTextDelta` → `item/completed(reasoning)`, `reasoningOutputTokens` |
| [codex_approval.ndjson](../../crates/harn-agent/tests/fixtures/codex_approval.ndjson) | **Live capture** | 176 | `waitingOnApproval`, `item/commandExecution/requestApproval` (`decline` + continuation & `accept`), `item/started(fileChange)` + `item/fileChange/requestApproval` (`acceptForSession`), `serverRequest/resolved`, `turn/diff/updated` |
| [codex_turn_interrupt.ndjson](../../crates/harn-agent/tests/fixtures/codex_turn_interrupt.ndjson) | **Live capture** | 32 | Mid-command `turn/interrupt` → `turn/completed(status="interrupted")` |
| [codex_thread_resume.ndjson](../../crates/harn-agent/tests/fixtures/codex_thread_resume.ndjson) | **Live capture** | 42 | Fresh `app-server` process `thread/resume` retaining Turn 1 memory, follow-up turn, and `thread/delete` |
| [codex_auth_error.ndjson](../../crates/harn-agent/tests/fixtures/codex_auth_error.ndjson) | **Live capture** | 30 | Isolated empty `CODEX_HOME`: `account/read` null, `account/rateLimits/read` error `-32600`, `error(willRetry: true)` retries, `systemError` → `error(willRetry: false)` → `turn/completed(failed)` |
| [codex_rate_limit.synthetic.ndjson](../../crates/harn-agent/tests/fixtures/codex_rate_limit.synthetic.ndjson) | **Schema-validated synthetic** *(not live-triggered to avoid burning quota)* | 13 | `account/rateLimits/updated` (`usedPercent: 100`, `rateLimitReachedType: "rate_limit_reached"`), `systemError`, `error(codexErrorInfo: "usageLimitExceeded", willRetry: false)`, `turn/completed(failed)` |
