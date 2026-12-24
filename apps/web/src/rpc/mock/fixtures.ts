import type {
  DiffAnnotation,
  EventPayload,
  EventSeq,
  Project,
  ProviderHealthStatus,
  ProviderInstance,
  ProviderInstanceId,
  QuotaSnapshot,
  ProviderQuota,
  Thread,
  ThreadEvent,
  ThreadId,
  TurnId,
  Workspace,
  WorkspaceId,
} from "@/generated/protocol";
import type { EnvironmentInfo, SshConfigCandidate } from "../types";
import { ACP_PERMISSION_MODES, CODEX_PERMISSION_MODES, type QueuedDecision } from "./mockDiffs";

export interface InitialMockState {
  environments: EnvironmentInfo[];
  sshCandidates: SshConfigCandidate[];
  projects: Project[];
  workspaces: Workspace[];
  dirtyFilesByWs: Map<WorkspaceId, number>;
  providerInstances: ProviderInstance[];
  quotasById: Record<ProviderInstanceId, ProviderQuota>;
  providerHealth: Map<ProviderInstanceId, ProviderHealthStatus>;
  threads: Thread[];
  events: ThreadEvent[];
  pendingDecisions: Map<ThreadId, QueuedDecision[]>;
  annotations: DiffAnnotation[];
  nextSeq: EventSeq;
}

export function createInitialMockState(): InitialMockState {
  const now = Date.now();
  const min = 60_000;
  let nextSeq: EventSeq = 1;

  const environments: EnvironmentInfo[] = [
    {
      id: "local",
      kind: "local",
      label: "Local",
      hostSummary: "127.0.0.1 · ~/.harn/run/harnd.sock",
      arch: "x86_64",
      harndVersion: "0.1.0",
      status: "online",
    },
    {
      id: "ssh:dev-box",
      kind: "ssh",
      label: "ssh:dev-box",
      sshAlias: "dev-box",
      hostSummary: "dev@10.0.2.18 · ControlMaster",
      arch: "x86_64",
      harndVersion: "0.1.0",
      status: "online",
    },
  ];

  const sshCandidates: SshConfigCandidate[] = [
    {
      alias: "dev-box",
      hostSpec: "dev@10.0.2.18:22",
      archHint: "x86_64",
      connected: true,
    },
    {
      alias: "gpu-train-01",
      hostSpec: "ubuntu@10.0.4.12:22",
      archHint: "x86_64",
      connected: false,
    },
    {
      alias: "staging-arm64",
      hostSpec: "deploy@10.0.8.40:22",
      archHint: "aarch64",
      connected: false,
    },
    {
      alias: "legacy-box",
      hostSpec: "ops@192.168.1.99:22",
      archHint: "x86_64",
      connected: false,
      simulateFailure: true,
    },
  ];

  const workQuota: QuotaSnapshot = {
    plan_type: "pro",
    ordinary_usage_allowed: true,
    buckets: [
      {
        limit_id: "codex",
        limit_name: "Codex",
        plan_type: "pro",
        primary: {
          used_percent: 42,
          window_duration_mins: 300,
          resets_at_ms: now + 134 * min,
        },
        secondary: {
          used_percent: 28,
          window_duration_mins: 10_080,
          resets_at_ms: now + 4 * 24 * 60 * min,
        },
      },
    ],
  };

  const backupQuota: QuotaSnapshot = {
    plan_type: "plus",
    ordinary_usage_allowed: false,
    buckets: [
      {
        limit_id: "codex",
        limit_name: "Codex",
        plan_type: "plus",
        rate_limit_reached_type: "rate_limit_reached",
        primary: {
          used_percent: 100,
          window_duration_mins: 300,
          resets_at_ms: now + 38 * min,
        },
      },
    ],
  };

  const providerInstances: ProviderInstance[] = [
    {
      id: "prov_codex_work",
      driver_kind: "codex",
      settings: { label: "Codex · Work", worker_access: "enabled" },
      revision: 1,
      isolation: { mode: "managed", home_dir: "~/.harn/accounts/prov_codex_work" },
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 2 * min,
    },
    {
      id: "prov_codex_backup",
      driver_kind: "codex",
      settings: { label: "Codex · Backup", worker_access: "enabled" },
      revision: 1,
      isolation: { mode: "managed", home_dir: "~/.harn/accounts/prov_codex_backup" },
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 5 * min,
    },
    {
      id: "prov_agy",
      driver_kind: "agy",
      settings: { label: "Antigravity · Personal", worker_access: "enabled" },
      revision: 1,
      isolation: { mode: "host_default" },
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 10 * min,
    },
    {
      id: "prov_qwen",
      driver_kind: "qwen",
      settings: { label: "Qwen Code · Personal", worker_access: "enabled" },
      revision: 1,
      isolation: { mode: "host_default" },
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 10 * min,
    },
  ];

  const providerHealth = new Map<ProviderInstanceId, ProviderHealthStatus>([
    [
      "prov_codex_work",
      {
        state: "healthy",
        cli_version: "codex-cli 0.173.0",
        auth: { state: "authenticated", auth_mode: "chatgpt", plan_type: "pro" },
        models: [
          {
            id: "gpt-5.4",
            display_name: "gpt-5.4",
            is_default: true,
            reasoning_efforts: {
              state: "supported",
              options: [{ id: "low" }, { id: "medium" }, { id: "high" }],
              default: "high",
            },
          },
          {
            id: "o4-mini",
            display_name: "o4-mini",
            is_default: false,
            reasoning_efforts: {
              state: "supported",
              options: [{ id: "low" }, { id: "medium" }, { id: "high" }],
              default: "medium",
            },
          },
        ],
        allowed_permission_modes: CODEX_PERMISSION_MODES,
        default_permission_mode: "auto",
      },
    ],
    [
      "prov_codex_backup",
      {
        state: "healthy",
        cli_version: "codex-cli 0.173.0",
        auth: { state: "authenticated", auth_mode: "chatgpt", plan_type: "plus" },
        models: [
          {
            id: "gpt-5.4",
            display_name: "gpt-5.4",
            is_default: true,
            reasoning_efforts: {
              state: "supported",
              options: [{ id: "low" }, { id: "medium" }, { id: "high" }],
              default: "high",
            },
          },
        ],
        allowed_permission_modes: CODEX_PERMISSION_MODES,
        default_permission_mode: "auto",
      },
    ],
    [
      "prov_agy",
      {
        state: "healthy",
        supports_system_prompt_append: true,
        cli_version: "agy 1.5.23",
        auth: { state: "authenticated", auth_mode: "oauth-personal", plan_type: null },
        models: [{ id: "gemini-2.5-pro", display_name: "Gemini 2.5 Pro", is_default: true, reasoning_efforts: { state: "unsupported" } }],
        allowed_permission_modes: ACP_PERMISSION_MODES,
        default_permission_mode: "auto",
      },
    ],
    [
      "prov_qwen",
      {
        state: "healthy",
        cli_version: "qwen 1.0.0-preview.2",
        auth: {
          state: "unauthenticated",
          guidance: { instructions: "Open Qwen Code to sign in.", action: { kind: "open_cli", command: "qwen" } },
        },
        models: [{ id: "default", display_name: "Qwen Code Default", is_default: true, reasoning_efforts: { state: "unsupported" } }],
        allowed_permission_modes: ACP_PERMISSION_MODES,
        default_permission_mode: "auto",
      },
    ],
  ]);

  const projects: Project[] = [
    {
      id: "proj_harn",
      environment_id: "local",
      name: "harn",
      root_path: "/home/demo/Code/Rust/harn",
      root_workspace_id: "ws_main",
      default_base_ref: "main",
      created_at_ms: now - 3 * 86_400_000,
      updated_at_ms: now - 10 * min,
    },
    {
      id: "proj_billing",
      environment_id: "ssh:dev-box",
      name: "billing-api",
      root_path: "/srv/repos/billing-api",
      root_workspace_id: "ws_billing_main",
      default_base_ref: "main",
      created_at_ms: now - 2 * 86_400_000,
      updated_at_ms: now - 15 * min,
    },
  ];

  const workspaces: Workspace[] = [
    {
      id: "ws_main",
      project_id: "proj_harn",
      parent_workspace_id: null,
      name: "harn",
      vcs_kind: "project_folder",
      path: "/home/demo/Code/Rust/harn",
      branch_or_change: "main",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: 4096,
      sort_order: 0,
      created_at_ms: now - 3 * 86_400_000,
      updated_at_ms: now - 60 * min,
    },
    {
      id: "ws_feat_auth",
      project_id: "proj_harn",
      parent_workspace_id: null,
      name: "feat/auth",
      vcs_kind: "git_worktree",
      path: "/home/demo/Code/Rust/harn/.worktrees/feat-auth",
      branch_or_change: "feat/auth",
      base_ref: "main",
      preview_port: 5173,
      memory_limit_mb: 4096,
      sort_order: 1,
      created_at_ms: now - 2 * 86_400_000,
      updated_at_ms: now - 2 * min,
    },
    {
      id: "ws_fix_token",
      project_id: "proj_harn",
      parent_workspace_id: "ws_feat_auth",
      name: "fix/token",
      vcs_kind: "git_worktree",
      path: "/home/demo/Code/Rust/harn/.worktrees/fix-token",
      branch_or_change: "fix/token",
      base_ref: "feat/auth",
      preview_port: null,
      memory_limit_mb: 4096,
      sort_order: 2,
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 12 * min,
    },
    {
      id: "ws_chore_docs",
      project_id: "proj_harn",
      parent_workspace_id: null,
      name: "chore/docs",
      vcs_kind: "git_worktree",
      path: "/home/demo/Code/Rust/harn/.worktrees/chore-docs",
      branch_or_change: "chore/docs",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: 4096,
      sort_order: 3,
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 22 * min,
    },
    {
      id: "ws_billing_main",
      project_id: "proj_billing",
      parent_workspace_id: null,
      name: "billing-api",
      vcs_kind: "project_folder",
      path: "/srv/repos/billing-api",
      branch_or_change: "main",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: 4096,
      sort_order: 0,
      created_at_ms: now - 2 * 86_400_000,
      updated_at_ms: now - 60 * min,
    },
    {
      id: "ws_feat_billing",
      project_id: "proj_billing",
      parent_workspace_id: null,
      name: "feat/billing",
      vcs_kind: "git_worktree",
      path: "/srv/repos/billing-api/.worktrees/feat-billing",
      branch_or_change: "feat/billing",
      base_ref: "main",
      preview_port: 3000,
      memory_limit_mb: 4096,
      sort_order: 1,
      created_at_ms: now - 86_400_000,
      updated_at_ms: now - 4 * min,
    },
  ];

  const dirtyFilesByWs = new Map<WorkspaceId, number>([
    ["ws_main", 0],
    ["ws_billing_main", 0],
    ["ws_feat_auth", 2],
    ["ws_fix_token", 1],
    ["ws_chore_docs", 0],
    ["ws_feat_billing", 3],
  ]);

  const thrMain: Thread = {
    id: "thr_main",
    workspace_id: "ws_main",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_codex_work",
    model_id: "gpt-5.4",
    permission_mode: "auto",
    provider_session_id: "codex-sess-main",
    title: "Architecture",
    status: { state: "idle" },
    total_input_tokens: 4800,
    total_output_tokens: 1620,
    created_at_ms: now - 3 * 3600_000,
    updated_at_ms: now - 60 * min,
  };

  const thrAuthCodex: Thread = {
    id: "thr_auth_codex",
    workspace_id: "ws_feat_auth",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_codex_work",
    model_id: "gpt-5.4",
    permission_mode: "read-only",
    provider_session_id: "codex-sess-auth",
    title: "OAuth PKCE",
    status: { state: "needs_decision", turn_id: "turn_auth_1", approval_id: "apr_auth_cmd_1" },
    total_input_tokens: 11_240,
    total_output_tokens: 2960,
    created_at_ms: now - 25 * min,
    updated_at_ms: now - 2 * min,
  };

  const thrAuthAgy: Thread = {
    id: "thr_auth_agy",
    workspace_id: "ws_feat_auth",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_agy",
    model_id: "gemini-2.5-pro",
    permission_mode: "default",
    provider_session_id: "agy-sess-review",
    title: "Diff Review",
    status: { state: "running", turn_id: "turn_review_1" },
    total_input_tokens: 7400,
    total_output_tokens: 1520,
    created_at_ms: now - 16 * min,
    updated_at_ms: now - min,
  };

  const thrFixToken: Thread = {
    id: "thr_fix_token",
    workspace_id: "ws_fix_token",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_codex_backup",
    model_id: "gpt-5.4",
    permission_mode: "workspace-write",
    provider_session_id: "codex-sess-token",
    title: "Refresh race",
    status: {
      state: "error",
      code: "rate_limited",
      message: "Codex · Backup reached the 5-hour quota window.",
    },
    total_input_tokens: 18_300,
    total_output_tokens: 3540,
    created_at_ms: now - 35 * min,
    updated_at_ms: now - 10 * min,
  };

  const thrChoreDocs: Thread = {
    id: "thr_chore_docs",
    workspace_id: "ws_chore_docs",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_agy",
    model_id: "gemini-2.5-pro",
    permission_mode: "default",
    provider_session_id: "agy-sess-docs",
    title: "CLI Spec sync",
    status: { state: "ready" },
    total_input_tokens: 3120,
    total_output_tokens: 980,
    created_at_ms: now - 40 * min,
    updated_at_ms: now - 18 * min,
  };

  const thrBilling: Thread = {
    id: "thr_billing",
    workspace_id: "ws_feat_billing",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_codex_work",
    model_id: "gpt-5.4",
    permission_mode: "auto",
    provider_session_id: "codex-sess-billing",
    title: "Ledger sync",
    status: { state: "running", turn_id: "turn_bill_1" },
    total_input_tokens: 24_100,
    total_output_tokens: 6900,
    created_at_ms: now - 50 * min,
    updated_at_ms: now - 3 * min,
  };

  const thrBillingOom: Thread = {
    id: "thr_billing_oom",
    workspace_id: "ws_feat_billing",
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prov_codex_work",
    model_id: "gpt-5.4",
    permission_mode: "read-only",
    provider_session_id: "codex-sess-oom",
    title: "Cargo bench",
    status: {
      state: "error",
      code: "cgroup_oom",
      message: "Workspace process tree exceeded 4096 MiB cgroups v2 memory cap.",
    },
    total_input_tokens: 5100,
    total_output_tokens: 890,
    created_at_ms: now - 30 * min,
    updated_at_ms: now - 9 * min,
  };

  const threads: Thread[] = [
    thrMain,
    thrAuthCodex,
    thrAuthAgy,
    thrFixToken,
    thrChoreDocs,
    thrBilling,
    thrBillingOom,
  ];

  const events: ThreadEvent[] = [];
  const seedEv = (
    thread: Thread,
    turnId: TurnId | null,
    body: EventPayload,
    offsetMs: number,
  ) => {
    events.push({
      seq: nextSeq++,
      thread_id: thread.id,
      turn_id: turnId,
      created_at_ms: now - offsetMs,
      ...body,
    });
  };

  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "user_message",
      payload: {
        text: "Wire OAuth PKCE verifier checks into `crates/harn-daemon/src/rpc.rs` and split missing Bearer header into a dedicated `AuthError::MissingBearer` variant.",
      },
    },
    12 * min,
  );
  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    { kind: "turn_started", payload: { turn_id: "turn_auth_1" } },
    12 * min,
  );
  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "reasoning",
      payload: {
        item_id: "rsn_auth_1",
        summary_parts: [
          "Checked `crates/harn-daemon/src/rpc.rs` error mapping. Keeping wire code mapped to `RPC_CODE_INVALID_PARAMS` while preserving typed `AuthError` internally.",
        ],
      },
    },
    11 * min,
  );
  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "tool_call",
      payload: {
        tool_call_id: "tc_edit_rpc",
        kind: "file_change",
        input: {
          kind: "file_change",
          changes: [{ path: "crates/harn-daemon/src/rpc.rs", change: { kind: "update" } }],
        },
      },
    },
    10 * min,
  );
  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "tool_result",
      payload: {
        tool_call_id: "tc_edit_rpc",
        kind: "file_change",
        status: "completed",
        output: "Updated crates/harn-daemon/src/rpc.rs (+18 -2)",
        duration_ms: 340,
        file_changes: [
          {
            path: "crates/harn-daemon/src/rpc.rs",
            change: { kind: "update" },
            diff: '- .ok_or(RpcError::invalid_params("missing"))?;\n+ .ok_or_else(|| AuthError::MissingBearer)?;\n+ verify_pkce_state(&session, &params.verifier)?;',
          },
        ],
      },
    },
    10 * min,
  );
  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "assistant_message",
      payload: {
        item_id: "msg_auth_commentary",
        text: "Refactored `authorize_session` in `rpc.rs`. Ready to run targeted unit tests to verify error-code mapping.",
        phase: "commentary",
      },
    },
    9 * min,
  );
  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "usage_reported",
      payload: {
        usage: {
          scope: "cumulative",
          input_tokens: 11_240,
          output_tokens: 2960,
          context_used_tokens: 14_200,
          context_window_tokens: 128_000,
        },
        delta_input_tokens: 0,
        delta_output_tokens: 0,
      },
    },
    9 * min,
  );

  const firstApproval: QueuedDecision = {
    kind: "approval",
    approvalId: "apr_auth_cmd_1",
    toolCallId: "tc_auth_test",
    action: {
      kind: "command_execution",
      command: "cargo test -p harn-daemon auth_pkce -- --nocapture",
      cwd: "/home/demo/Code/Rust/harn/.worktrees/feat-auth",
      reason: "Verify PKCE verifier length bounds and MissingBearer RPC mapping",
    },
    options: [
      { option_id: "accept", label: "Allow once", kind: "allow_once" },
      { option_id: "acceptForSession", label: "Allow for session", kind: "allow_session" },
      { option_id: "decline", label: "Deny", kind: "deny_once" },
    ],
  };

  const queuedQuestion: QueuedDecision = {
    kind: "question",
    approvalId: "q_auth_ttl_2",
    toolCallId: null,
    questions: [
      {
        id: "pkce_ttl",
        header: "PKCE state lifetime",
        question:
          "Should expired PKCE state entries be pruned lazily on lookup or on a background timer?",
        options: [
          { label: "Lazy on lookup", description: "Zero background tasks; simpler lock discipline." },
          {
            label: "60s sweep task",
            description: "Bounds memory even under uncompleted OAuth bursts.",
          },
        ],
        allow_other: true,
        allow_multiple: false,
        is_secret: false,
      },
    ],
  };

  const pendingDecisions = new Map<ThreadId, QueuedDecision[]>([
    [thrAuthCodex.id, [firstApproval, queuedQuestion]],
  ]);

  seedEv(
    thrAuthCodex,
    "turn_auth_1",
    {
      kind: "approval_requested",
      payload: {
        approval_id: firstApproval.approvalId,
        tool_call_id: firstApproval.toolCallId ?? undefined,
        action: firstApproval.action,
        options: firstApproval.options,
      },
    },
    2 * min,
  );

  seedEv(
    thrAuthAgy,
    "turn_review_1",
    {
      kind: "user_message",
      payload: {
        text: "Review the current worktree diff in `feat/auth` for lock ordering issues or leaked async tasks.",
      },
    },
    5 * min,
  );
  seedEv(
    thrAuthAgy,
    "turn_review_1",
    {
      kind: "tool_call",
      payload: {
        tool_call_id: "tc_git_diff",
        kind: "command_execution",
        input: { kind: "command", command: "git diff main --stat" },
      },
    },
    4 * min,
  );
  seedEv(
    thrAuthAgy,
    "turn_review_1",
    {
      kind: "tool_result",
      payload: {
        tool_call_id: "tc_git_diff",
        kind: "command_execution",
        status: "completed",
        output:
          " crates/harn-daemon/src/rpc.rs | 20 ++++++++++++++++++--\n apps/web/src/rpc/wsTransport.ts | 10 ++++++++--",
      },
    },
    3 * min,
  );
  seedEv(
    thrAuthAgy,
    "turn_review_1",
    {
      kind: "assistant_message",
      payload: {
        item_id: "msg_review_delta",
        text:
          "Checking `projection_barrier` acquisition order relative to `event_append_lock` across `runtime.rs`...",
        phase: "commentary",
      },
    },
    1 * min,
  );

  seedEv(
    thrFixToken,
    "turn_token_1",
    {
      kind: "user_message",
      payload: {
        text: "Investigate the concurrent refresh-token 401 race condition and add a deterministic replay test.",
      },
    },
    20 * min,
  );
  seedEv(
    thrFixToken,
    "turn_token_1",
    {
      kind: "error",
      payload: {
        code: "rate_limited",
        message: "Codex · Backup reached the 5-hour quota window.",
        reset_at_ms: now + 38 * min,
        transient: false,
      },
    },
    10 * min,
  );

  seedEv(
    thrChoreDocs,
    "turn_docs_1",
    {
      kind: "user_message",
      payload: {
        text: "Sync CLI subcommand examples in README with the actual Gate 1 `harn-cli` flags.",
      },
    },
    24 * min,
  );
  seedEv(
    thrChoreDocs,
    "turn_docs_1",
    {
      kind: "assistant_message",
      payload: {
        item_id: "msg_docs_final",
        text: "Updated the README CLI section to match `harn thread ls/new/send/read/approve/cancel --json` and verified all `--env` flags against `crates/harn-cli/src/main.rs`.",
        phase: "final_answer",
      },
    },
    18 * min,
  );
  seedEv(
    thrChoreDocs,
    "turn_docs_1",
    {
      kind: "turn_completed",
      payload: { turn_id: "turn_docs_1", duration_ms: 8200 },
    },
    18 * min,
  );

  seedEv(
    thrMain,
    "turn_main_1",
    {
      kind: "user_message",
      payload: {
        text: "Summarize the Gate 1 protocol surface exported to `apps/web/src/generated/protocol.ts`.",
      },
    },
    70 * min,
  );
  seedEv(
    thrMain,
    "turn_main_1",
    {
      kind: "assistant_message",
      payload: {
        item_id: "msg_main_final",
        text: "Gate 1 exports 19 RPC methods (`system.*`, `project.*`, `workspace.*`, `provider.*`, `thread.*`) and 4 push notifications (`event.appended`, `thread.status_changed`, `focus.counts_changed`, `quota.updated`).",
        phase: "final_answer",
      },
    },
    68 * min,
  );

  seedEv(
    thrBillingOom,
    "turn_oom_1",
    {
      kind: "user_message",
      payload: { text: "Run the full criterion benchmark suite with release LTO enabled." },
    },
    14 * min,
  );
  seedEv(
    thrBillingOom,
    "turn_oom_1",
    {
      kind: "error",
      payload: {
        code: "cgroup_oom",
        message:
          "Workspace process tree exceeded 4096 MiB cgroups v2 memory cap and was terminated; host and SSH tunnel remain unaffected.",
        limit_mb: 4096,
        transient: false,
      },
    },
    9 * min,
  );

  seedEv(
    thrBilling,
    "turn_bill_1",
    {
      kind: "user_message",
      payload: {
        text: "Add idempotency key deduplication to the Stripe webhook ledger ingest handler.",
      },
    },
    8 * min,
  );
  seedEv(
    thrBilling,
    "turn_bill_1",
    {
      kind: "assistant_message",
      payload: {
        item_id: "msg_bill_1",
        text: "Inspecting `ledger_entries` unique constraints on remote `ssh:dev-box`...",
        phase: "commentary",
      },
    },
    3 * min,
  );

  const annotations: DiffAnnotation[] = [
    {
      id: "ann_1",
      workspace_id: "ws_feat_auth",
      file_path: "crates/harn-daemon/src/rpc.rs",
      side: "new",
      scope: "working_tree",
      start_line: 215,
      end_line: 216,
      hunk_fingerprint: "v1:mock-rpc-auth-1",
      body_md:
        "Add a unit test for oversized PKCE verifier lengths and assert `RPC_CODE_INVALID_PARAMS`.",
      revision: 1,
      status: "open",
      sent_thread_id: null,
      sent_turn_id: null,
      anchor: {
        target_lines: [
          "      .ok_or_else(|| AuthError::MissingBearer)?;",
          "  verify_pkce_state(&session, &params.verifier)?;",
        ],
        before_context: ['  let token = header.strip_prefix("Bearer ")'],
        after_context: ["  store.commit_session(&session).await?;"],
      },
      created_at_ms: now - 6 * min,
      updated_at_ms: now - 6 * min,
    },
    {
      id: "ann_detached_1",
      workspace_id: "ws_feat_auth",
      file_path: "crates/harn-daemon/src/rpc.rs",
      side: "old",
      scope: "working_tree",
      start_line: 184,
      end_line: 186,
      hunk_fingerprint: "v1:mock-rpc-auth-legacy",
      body_md:
        "Old legacy bearer fallback helper can be removed once `AuthError::MissingBearer` lands.",
      revision: 1,
      status: "detached",
      sent_thread_id: null,
      sent_turn_id: null,
      anchor: {
        target_lines: ["  fn legacy_bearer_fallback(header: &str) -> Option<&str> {"],
        before_context: [],
        after_context: [],
      },
      created_at_ms: now - 35 * min,
      updated_at_ms: now - 10 * min,
    },
  ];

  return {
    environments,
    sshCandidates,
    projects,
    workspaces,
    dirtyFilesByWs,
    providerInstances,
    quotasById: {
      prov_codex_work: {
        instance_id: "prov_codex_work", state: { state: "available" },
        snapshot: workQuota, snapshot_at_ms: now - 2 * min,
      },
      prov_codex_backup: {
        instance_id: "prov_codex_backup",
        state: { state: "rate_limited", earliest_reset_at_ms: now + 38 * min },
        snapshot: backupQuota, snapshot_at_ms: now - 5 * min,
      },
      prov_agy: { instance_id: "prov_agy", state: { state: "unknown" } },
      prov_qwen: { instance_id: "prov_qwen", state: { state: "unsupported" } },
    },
    providerHealth,
    threads,
    events,
    pendingDecisions,
    annotations,
    nextSeq,
  };
}
