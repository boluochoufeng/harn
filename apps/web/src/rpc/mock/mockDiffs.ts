import type {
  ApprovalAction,
  ApprovalId,
  ApprovalOption,
  DiffDetail,
  DiffScope,
  FileDiff,
  PermissionModeOption,
  QuestionItem,
  Workspace,
  WorkspaceDiffResult,
} from "@/generated/protocol";

export type QueuedDecision =
  | {
      kind: "approval";
      approvalId: ApprovalId;
      toolCallId: string | null;
      action: ApprovalAction;
      options: ApprovalOption[];
    }
  | {
      kind: "question";
      approvalId: ApprovalId;
      toolCallId: string | null;
      message?: string;
      questions: QuestionItem[];
    };

export const CODEX_PERMISSION_MODES: PermissionModeOption[] = [
  {
    id: "read-only",
    label: "Read-only",
    description: "Read-only sandbox; asks the user before running escalated commands or editing files.",
    is_read_only_hint: true,
  },
  {
    id: "workspace-write",
    label: "Workspace write",
    description: "Workspace-write sandbox; asks the user before escalated actions or edits outside the workspace.",
    is_read_only_hint: false,
  },
  {
    id: "auto",
    label: "Approve for me",
    description: "Workspace-write sandbox with Codex auto-review screening escalated actions.",
    is_read_only_hint: false,
  },
  {
    id: "full-access",
    label: "Full access",
    description: "Unsandboxed host execution without approval prompts.",
    is_read_only_hint: false,
  },
];

export const ACP_PERMISSION_MODES: PermissionModeOption[] = [
  {
    id: "default",
    label: "Default (Ask)",
    description: "Ask for confirmation before running actions.",
    is_read_only_hint: false,
  },
  {
    id: "autoEdit",
    label: "Auto Edit",
    description: "Auto-approve workspace edits; prompt for command execution.",
    is_read_only_hint: false,
  },
  {
    id: "auto",
    label: "Auto",
    description: "Approve edits and safe commands; ask before irreversible actions.",
    is_read_only_hint: false,
  },
  {
    id: "yolo",
    label: "Yolo",
    description: "Driver-native unrestricted approval mode.",
    is_read_only_hint: false,
  },
];

function summarizeDiff(
  workspace: Workspace,
  scope: DiffScope,
  files: FileDiff[],
  isTruncated = false,
): WorkspaceDiffResult {
  let totalAdditions = 0;
  let totalDeletions = 0;
  for (const file of files) {
    totalAdditions += file.additions;
    totalDeletions += file.deletions;
  }
  return {
    workspace_id: workspace.id,
    scope,
    detail: "full",
    base_ref: workspace.base_ref,
    files,
    total_additions: totalAdditions,
    total_deletions: totalDeletions,
    is_truncated: isTruncated,
  };
}

export function buildMockWorkspaceDiff(
  workspace: Workspace,
  scope: DiffScope,
  detail: DiffDetail = "full",
): WorkspaceDiffResult {
  const full = buildFullMockWorkspaceDiff(workspace, scope);
  if (detail === "summary") {
    return {
      ...full,
      detail: "summary",
      files: full.files.map((file) => ({ ...file, hunks: [] })),
    };
  }
  return full;
}

function buildFullMockWorkspaceDiff(
  workspace: Workspace,
  scope: DiffScope,
): WorkspaceDiffResult {
  if (workspace.id === "ws_feat_auth") {
    const rpcFile: FileDiff = {
      status: "modified",
      old_path: "crates/harn-daemon/src/rpc.rs",
      new_path: "crates/harn-daemon/src/rpc.rs",
      additions: 3,
      deletions: 2,
      is_binary: false,
      is_truncated: false,
      hunks: [
        {
          header: "@@ -214,3 +214,4 @@ fn authorize_session",
          old_start: 214,
          old_count: 3,
          new_start: 214,
          new_count: 4,
          hunk_fingerprint: "v1:mock-rpc-auth-1",
          lines: [
            {
              kind: "context",
              old_line: 214,
              new_line: 214,
              content: '  let token = header.strip_prefix("Bearer ")',
            },
            {
              kind: "deleted",
              old_line: 215,
              new_line: null,
              content: '      .ok_or(RpcError::invalid_params("missing"))?;',
            },
            {
              kind: "added",
              old_line: null,
              new_line: 215,
              content: "      .ok_or_else(|| AuthError::MissingBearer)?;",
            },
            {
              kind: "added",
              old_line: null,
              new_line: 216,
              content: "  verify_pkce_state(&session, &params.verifier)?;",
            },
            {
              kind: "context",
              old_line: 216,
              new_line: 217,
              content: "  store.commit_session(&session).await?;",
            },
          ],
        },
        {
          header: "@@ -248,3 +249,3 @@ fn map_auth_error",
          old_start: 248,
          old_count: 3,
          new_start: 249,
          new_count: 3,
          hunk_fingerprint: "v1:mock-rpc-auth-2",
          lines: [
            {
              kind: "context",
              old_line: 248,
              new_line: 249,
              content: "  match err {",
            },
            {
              kind: "deleted",
              old_line: 249,
              new_line: null,
              content: '      AuthError::Expired => RpcError::internal("expired"),',
            },
            {
              kind: "added",
              old_line: null,
              new_line: 250,
              content: '      AuthError::MissingBearer => RpcError::invalid_params("missing"),',
            },
            {
              kind: "context",
              old_line: 250,
              new_line: 251,
              content: '      AuthError::InvalidVerifier => RpcError::invalid_params("bad verifier"),',
            },
          ],
        },
      ],
    };

    const wsTransportFile: FileDiff = {
      status: "modified",
      old_path: "apps/web/src/rpc/wsTransport.ts",
      new_path: "apps/web/src/rpc/wsTransport.ts",
      additions: 3,
      deletions: 0,
      is_binary: false,
      is_truncated: false,
      hunks: [
        {
          header: "@@ -41,2 +41,5 @@ subscribeEvents",
          old_start: 41,
          old_count: 2,
          new_start: 41,
          new_count: 5,
          hunk_fingerprint: "v1:mock-ws-transport-1",
          lines: [
            {
              kind: "context",
              old_line: 41,
              new_line: 41,
              content: "  subscribe(afterSeq: EventSeq) {",
            },
            {
              kind: "added",
              old_line: null,
              new_line: 42,
              content: "    return this.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, {",
            },
            {
              kind: "added",
              old_line: null,
              new_line: 43,
              content: "      after_seq: afterSeq,",
            },
            {
              kind: "added",
              old_line: null,
              new_line: 44,
              content: "    });",
            },
            {
              kind: "context",
              old_line: 42,
              new_line: 45,
              content: "  }",
            },
          ],
        },
      ],
    };

    if (scope === "against_base") {
      const renamedPkceFile: FileDiff = {
        status: "renamed",
        old_path: "crates/harn-daemon/src/legacy_auth.rs",
        new_path: "crates/harn-daemon/src/auth_pkce.rs",
        additions: 3,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -12,3 +12,5 @@ pub fn verify_pkce_state",
            old_start: 12,
            old_count: 3,
            new_start: 12,
            new_count: 5,
            hunk_fingerprint: "v1:mock-auth-pkce-rename-1",
            lines: [
              {
                kind: "context",
                old_line: 12,
                new_line: 12,
                content:
                  "pub fn verify_pkce_state(session: &Session, verifier: &str) -> Result<(), AuthError> {",
              },
              {
                kind: "deleted",
                old_line: 13,
                new_line: null,
                content: "    if verifier.is_empty() { return Err(AuthError::InvalidVerifier); }",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 13,
                content: "    if !(43..=128).contains(&verifier.len()) {",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 14,
                content: "        return Err(AuthError::InvalidVerifier);",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 15,
                content: "    }",
              },
              {
                kind: "context",
                old_line: 14,
                new_line: 16,
                content: "    verify_sha256_challenge(session, verifier)",
              },
            ],
          },
        ],
      };
      return summarizeDiff(workspace, scope, [rpcFile, wsTransportFile, renamedPkceFile]);
    }

    return summarizeDiff(workspace, scope, [rpcFile, wsTransportFile]);
  }

  if (workspace.id === "ws_fix_token") {
    return summarizeDiff(workspace, scope, [
      {
        status: "modified",
        old_path: "crates/harn-agent/src/refresh.rs",
        new_path: "crates/harn-agent/src/refresh.rs",
        additions: 2,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -88,3 +88,4 @@ async fn refresh_once",
            old_start: 88,
            old_count: 3,
            new_start: 88,
            new_count: 4,
            hunk_fingerprint: "v1:mock-refresh-1",
            lines: [
              {
                kind: "context",
                old_line: 88,
                new_line: 88,
                content: "  let _guard = self.refresh_lock.lock().await;",
              },
              {
                kind: "deleted",
                old_line: 89,
                new_line: null,
                content: "  self.fetch_new_token().await",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 89,
                content: "  if self.is_token_fresh() { return Ok(self.current_token()); }",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 90,
                content: "  self.fetch_new_token().await",
              },
              {
                kind: "context",
                old_line: 90,
                new_line: 91,
                content: "}",
              },
            ],
          },
        ],
      },
    ]);
  }

  if (workspace.id === "ws_chore_docs") {
    if (scope === "working_tree") {
      return summarizeDiff(workspace, scope, []);
    }
    return summarizeDiff(workspace, scope, [
      {
        status: "modified",
        old_path: "README.md",
        new_path: "README.md",
        additions: 2,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -34,3 +34,4 @@ ## CLI",
            old_start: 34,
            old_count: 3,
            new_start: 34,
            new_count: 4,
            hunk_fingerprint: "v1:mock-readme-1",
            lines: [
              { kind: "context", old_line: 34, new_line: 34, content: "```bash" },
              { kind: "deleted", old_line: 35, new_line: null, content: "harn thread ls" },
              {
                kind: "added",
                old_line: null,
                new_line: 35,
                content: "harn thread ls --json",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 36,
                content: "harn thread approve <thread_id> --allow-once",
              },
              { kind: "context", old_line: 36, new_line: 37, content: "```" },
            ],
          },
        ],
      },
    ]);
  }

  if (workspace.id === "ws_feat_billing") {
    return summarizeDiff(workspace, scope, [
      {
        status: "added",
        old_path: null,
        new_path: "src/webhooks/idempotency.rs",
        additions: 3,
        deletions: 0,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -0,0 +1,3 @@",
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: 3,
            hunk_fingerprint: "v1:mock-billing-idem-1",
            lines: [
              {
                kind: "added",
                old_line: null,
                new_line: 1,
                content: "pub fn dedupe_key(event_id: &str) -> String {",
              },
              {
                kind: "added",
                old_line: null,
                new_line: 2,
                content: '    format!("stripe:{event_id}")',
              },
              { kind: "added", old_line: null, new_line: 3, content: "}" },
            ],
          },
        ],
      },
    ]);
  }

  return summarizeDiff(workspace, scope, []);
}
