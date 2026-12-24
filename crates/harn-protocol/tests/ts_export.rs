use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::PathBuf;

use harn_protocol::render_typescript;

const EXPECTED_TYPES: &[&str] = &[
    "ThreadRole",
    "WorkerTaskSpec",
    "WorkerTaskTarget",
    "DispatchOrigin",
    "WorkerProviderSnapshot",
    "WorkerRunStatus",
    "WorkerRunOutcome",
    "WorkerResultSummary",
    "WorkerDeliveryState",
    "WorkerWakeMode",
    "WorkerAccess",
    "AutoWakeHold",
    "WorkerCancelReason",
    "WorkerOutcomeKind",
    "WorkerTurnUsage",
    "WorkerRunSummary",
    "WorkerBatchSummary",
    "WorkerDispatchedRun",
    "WorkerDispatchedEvent",
    "WorkerBriefEvent",
    "WorkerWakeItem",
    "WorkerWakeEvent",
    "WorkerListTargetsParams",
    "WorkerTarget",
    "WorkerListTargetsResult",
    "WorkerDispatchParams",
    "WorkerDispatchResult",
    "WorkerStatusParams",
    "WorkerStatusResult",
    "WorkerCancelParams",
    "WorkerCancelResult",
    "WorkerWakeNowParams",
    "WorkerWakeNowResult",
    "WorkerStopAllParams",
    "WorkerStopAllResult",
    "WorkerBatchId",
    "WorkerRunId",
    "ProjectionSnapshotEndNotification",
    "WorkerBatchChangedNotification",
    "AgentActivity",
    "AgentActivityEvent",
    "AnnotationAnchorSnapshot",
    "AnnotationCreateParams",
    "AnnotationCreateResult",
    "AnnotationDeleteParams",
    "AnnotationDeleteResult",
    "AnnotationId",
    "AnnotationListParams",
    "AnnotationListResult",
    "AnnotationReconcileMode",
    "AnnotationSendBatchParams",
    "AnnotationSendBatchResult",
    "AnnotationStatus",
    "AnnotationUpdateParams",
    "AnnotationUpdateResult",
    "ToolAutoReview",
    "ToolCallEvent",
    "ToolCallInput",
    "ToolCallKind",
    "ToolCallStatus",
    "ToolResultEvent",
    "SubAgentActivityKind",
    "ApprovalAction",
    "ApprovalDecision",
    "ApprovalId",
    "ApprovalOption",
    "ApprovalOptionKind",
    "ApprovalRequestedEvent",
    "ApprovalResolution",
    "ApprovalResolvedEvent",
    "ArtifactId",
    "AssistantMessageEvent",
    "AssistantMessagePhase",
    "AuthAction",
    "AuthGuidance",
    "DriverDescriptor",
    "DriverInstallGuidance",
    "DriverIsolationKind",
    "SystemPromptSupport",
    "ReasoningEffortScope",
    "ModelProbeSupport",
    "ProviderIsolation",
    "ProviderSettings",
    "ProviderUpdateInstanceParams",
    "ProviderRemovalImpactParams",
    "ProviderRemovalImpact",
    "ProviderReferencingThread",
    "ProviderQuota",
    "DriverDiscovery",
    "DriverAvailability",
    "ProviderDiscoverDriversParams",
    "AuthStatus",
    "CatalogChangedNotification",
    "CatalogSnapshotNotification",
    "CheckpointId",
    "ClientKind",
    "CommandAction",
    "ContextCompactionPhase",
    "DiffAnnotation",
    "DiffDetail",
    "DiffFileStatus",
    "DiffHunk",
    "DiffLine",
    "DiffLineKind",
    "DiffNoteAttachmentOrigin",
    "DiffNoteAttachmentRef",
    "DiffScope",
    "DiffSide",
    "DriverKind",
    "EnvVar",
    "EnvironmentId",
    "ErrorEvent",
    "EventAppendedNotification",
    "EventKind",
    "EventPayload",
    "EventSeq",
    "FileChangeEntry",
    "FileChangeKind",
    "FileDiff",
    "DaemonIdentity",
    "DaemonInstanceId",
    "DaemonLogging",
    "LaunchOrigin",
    "FocusCounts",
    "FsDirEntry",
    "FsListDirParams",
    "FsListDirResult",
    "HandoffInEvent",
    "HomeIsolation",
    "HttpHeader",
    "JsonValue",
    "McpServerSpec",
    "ModelInfo",
    "PermissionModeOption",
    "PlanStep",
    "PlanStepStatus",
    "PlanUpdatedEvent",
    "ProbeFreshness",
    "PromptAttachment",
    "PromptContext",
    "Project",
    "ProjectAddParams",
    "ProjectAddResult",
    "ProjectId",
    "ProjectListParams",
    "ProjectListResult",
    "ProjectRemoveParams",
    "ProjectRemoveResult",
    "ProviderAddInstanceParams",
    "ProviderHealthStatus",
    "ProviderQuotaSupport",
    "ProviderInstance",
    "ProviderInstanceHealth",
    "ProviderInstanceId",
    "ProviderProbeHealthParams",
    "ProviderRefreshQuotaParams",
    "QuestionAnsweredEvent",
    "QuestionAskedEvent",
    "QuestionConstraint",
    "QuestionItem",
    "QuestionOption",
    "QuotaDisplayState",
    "QuotaBucket",
    "QuotaCredits",
    "QuotaSnapshot",
    "QuotaWindow",
    "ReasoningEffortCatalog",
    "ReasoningEffortOption",
    "ReasoningEvent",
    "RemoveMode",
    "RequestId",
    "RpcErrorData",
    "RpcErrorKind",
    "RpcErrorObject",
    "RpcFrame",
    "RpcNotification",
    "RpcRequest",
    "RpcResponse",
    "SystemHelloParams",
    "SystemHelloResult",
    "SystemStatusResult",
    "SystemSubscribeEventsParams",
    "SystemSubscribeEventsResult",
    "QueueAction",
    "QueuedMessage",
    "ThreadQueue",
    "ThreadQueueChangedNotification",
    "ThreadQueueParams",
    "Thread",
    "ThreadAnswerQuestionParams",
    "ThreadAnswerQuestionResult",
    "ClientRequestId",
    "ThreadRequestTarget",
    "ThreadReconcileRequestParams",
    "ThreadReconcileRequestResult",
    "CancelTarget",
    "ThreadCancelTurnParams",
    "ThreadCancelTurnResult",
    "ThreadCreateParams",
    "ThreadCreateResult",
    "ThreadEvent",
    "MarkReadMode",
    "MarkReadOutcome",
    "ThreadEventCursor",
    "ThreadEventsParams",
    "ThreadEventsResult",
    "ThreadId",
    "ThreadListParams",
    "ThreadListResult",
    "ThreadDeleteParams",
    "ThreadDeleteResult",
    "ThreadMarkReadParams",
    "ThreadMarkReadResult",
    "ThreadResolveApprovalParams",
    "ThreadResolveApprovalResult",
    "ThreadSendMessageParams",
    "ThreadSendMessageResult",
    "ThreadStatus",
    "StreamDelta",
    "StreamSnapshotItem",
    "ThreadStreamDeltaNotification",
    "ThreadStreamSnapshotNotification",
    "ThreadStatusChangedNotification",
    "TurnCancelledEvent",
    "TurnCompletedEvent",
    "TurnId",
    "TurnStartedEvent",
    "UsageReport",
    "UsageReportedEvent",
    "UsageScope",
    "UserMessageEvent",
    "VcsHeadRef",
    "VcsKind",
    "VcsSnapshotFacts",
    "Workspace",
    "WorkspaceChildPolicy",
    "WorkspaceCreateMode",
    "WorkspaceCreateParams",
    "WorkspaceCreateResult",
    "WorkspaceDiffParams",
    "WorkspaceDiffResult",
    "WorkspaceId",
    "WorkspaceListParams",
    "WorkspaceListResult",
    "WorkspaceCreatePreflightParams",
    "WorkspaceCreatePreflightResult",
    "WorkspaceRemoveParams",
    "WorkspaceRemoveResult",
];

const EXPECTED_CONSTS: &[&str] = &[
    "METHOD_WORKER_LIST_TARGETS",
    "METHOD_WORKER_DISPATCH",
    "METHOD_WORKER_STATUS",
    "METHOD_WORKER_CANCEL",
    "METHOD_WORKER_WAKE_NOW",
    "METHOD_WORKER_STOP_ALL",
    "NOTIF_PROJECTION_SNAPSHOT_END",
    "NOTIF_WORKER_BATCH_CHANGED",
    "PROTOCOL_VERSION",
    "MAX_FRAME_BYTES",
    "JSONRPC_VERSION",
    "METHOD_SYSTEM_HELLO",
    "METHOD_SYSTEM_STATUS",
    "METHOD_SYSTEM_SUBSCRIBE_EVENTS",
    "METHOD_FS_LIST_DIR",
    "METHOD_PROJECT_LIST",
    "METHOD_PROJECT_ADD",
    "METHOD_PROJECT_REMOVE",
    "METHOD_WORKSPACE_LIST",
    "METHOD_WORKSPACE_CREATE",
    "METHOD_WORKSPACE_REMOVE",
    "METHOD_WORKSPACE_PREFLIGHT_CREATE",
    "METHOD_WORKSPACE_DIFF",
    "METHOD_ANNOTATION_LIST",
    "METHOD_ANNOTATION_CREATE",
    "METHOD_ANNOTATION_UPDATE",
    "METHOD_ANNOTATION_DELETE",
    "METHOD_ANNOTATION_SEND_BATCH",
    "METHOD_PROVIDER_LIST_INSTANCES",
    "METHOD_PROVIDER_ADD_INSTANCE",
    "METHOD_PROVIDER_PROBE_HEALTH",
    "METHOD_PROVIDER_REFRESH_QUOTA",
    "METHOD_THREAD_LIST",
    "METHOD_THREAD_CREATE",
    "METHOD_THREAD_QUEUE",
    "METHOD_THREAD_SEND_MESSAGE",
    "METHOD_THREAD_RECONCILE_REQUEST",
    "METHOD_THREAD_CANCEL_TURN",
    "METHOD_THREAD_DELETE",
    "METHOD_THREAD_MARK_READ",
    "METHOD_THREAD_RESOLVE_APPROVAL",
    "METHOD_THREAD_ANSWER_QUESTION",
    "METHOD_THREAD_EVENTS",
    "NOTIF_CATALOG_SNAPSHOT",
    "NOTIF_CATALOG_CHANGED",
    "NOTIF_EVENT_APPENDED",
    "NOTIF_THREAD_QUEUE_CHANGED",
    "NOTIF_THREAD_STREAM_DELTA",
    "NOTIF_THREAD_STREAM_SNAPSHOT",
    "NOTIF_THREAD_STATUS_CHANGED",
    "NOTIF_FOCUS_COUNTS_CHANGED",
    "NOTIF_QUOTA_UPDATED",
    "RPC_CODE_PARSE_ERROR",
    "RPC_CODE_INVALID_REQUEST",
    "RPC_CODE_METHOD_NOT_FOUND",
    "RPC_CODE_INVALID_PARAMS",
    "RPC_CODE_INTERNAL_ERROR",
    "RPC_CODE_NOT_FOUND",
    "RPC_CODE_INVALID_STATE_TRANSITION",
    "RPC_CODE_WORKSPACES_CHANGED",
    "RPC_CODE_DIRTY_WORKSPACE",
    "RPC_CODE_BRANCH_IN_USE",
    "RPC_CODE_ANNOTATION_DETACHED",
    "METHOD_PROVIDER_UPDATE_INSTANCE",
    "METHOD_PROVIDER_REMOVAL_IMPACT",
    "METHOD_PROVIDER_DISCOVER_DRIVERS",
    "RPC_CODE_PROVIDER_CONFLICT",
    "RPC_CODE_AUTHENTICATION_REQUIRED",
    "RPC_CODE_DRIVER_UNAVAILABLE",
    "RPC_CODE_RATE_LIMITED",
    "RPC_CODE_CGROUP_OOM",
    "RPC_CODE_SSH_BOOTSTRAP_FAILED",
];

fn generated_protocol_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/src/generated/protocol.ts")
}

fn strip_ts_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("/*") {
            let end = after
                .find("*/")
                .expect("unterminated block comment in generated protocol.ts");
            rest = &after[end + 2..];
        } else if let Some(after) = rest.strip_prefix("//") {
            match after.find('\n') {
                Some(nl) => {
                    out.push('\n');
                    rest = &after[nl + 1..];
                }
                None => break,
            }
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn collect_exports(rendered: &str) -> (HashSet<String>, HashSet<String>) {
    let mut exported_types = HashSet::new();
    let mut exported_consts = HashSet::new();
    for line in rendered.lines() {
        if let Some(rest) = line.strip_prefix("export type ") {
            let ident = rest
                .split([' ', '=', '<'])
                .next()
                .expect("export type must have an identifier");
            assert!(
                exported_types.insert(ident.to_owned()),
                "duplicate exported type `{ident}`"
            );
        } else if let Some(rest) = line.strip_prefix("export const ") {
            let ident = rest
                .split([' ', '=', ':'])
                .next()
                .expect("export const must have an identifier");
            assert!(
                exported_consts.insert(ident.to_owned()),
                "duplicate exported const `{ident}`"
            );
        }
    }
    (exported_types, exported_consts)
}

#[test]
fn typescript_bindings_have_valid_structure_and_references() {
    let rendered = render_typescript();
    assert_eq!(
        rendered,
        render_typescript(),
        "render_typescript must be deterministic"
    );
    assert!(rendered.starts_with("// @generated"));
    assert!(rendered.ends_with('\n'));
    assert!(!rendered.ends_with("\n\n"));

    // Runtime JSON.parse over NDJSON yields JS `number`, never `bigint`.
    assert!(
        !rendered.contains("bigint"),
        "generated TypeScript must not contain `bigint`:\n{rendered}"
    );

    assert!(rendered.contains("incomplete?: boolean"));

    // Wire envelope branches must declare mutually exclusive `?: never` guards and structured params.
    assert!(rendered.contains("id?: never"));
    assert!(rendered.contains("result?: never"));
    assert!(rendered.contains("error?: never"));
    assert!(rendered.contains("method?: never"));
    assert!(rendered.contains("params?: { [key in string]: JsonValue } | Array<JsonValue>"));

    let (exported_types, exported_consts) = collect_exports(&rendered);
    for name in EXPECTED_TYPES {
        assert!(
            exported_types.contains(*name),
            "missing exported TypeScript type `{name}`"
        );
    }
    for name in EXPECTED_CONSTS {
        assert!(
            exported_consts.contains(*name),
            "missing exported TypeScript const `{name}`"
        );
    }

    // Verify every PascalCase type reference across full (including multi-line) declarations
    // resolves to an exported type in protocol.ts.
    let without_comments = strip_ts_comments(&rendered);
    for decl in without_comments.split("export type ").skip(1) {
        let rhs = decl
            .split_once('=')
            .expect("export type declaration must contain `=`")
            .1
            .split_once(';')
            .expect("export type declaration must end with `;`")
            .0;
        let mut in_string = false;
        let mut token = String::new();
        for ch in rhs.chars().chain(std::iter::once(' ')) {
            if ch == '"' {
                in_string = !in_string;
                token.clear();
                continue;
            }
            if in_string {
                continue;
            }
            if ch.is_ascii_alphanumeric() || ch == '_' {
                token.push(ch);
            } else if !token.is_empty() {
                let starts_upper = token.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                if starts_upper && !matches!(token.as_str(), "Array" | "Record") {
                    assert!(
                        exported_types.contains(&token),
                        "referenced TypeScript type `{token}` is not exported in protocol.ts"
                    );
                }
                token.clear();
            }
        }
    }
}

#[test]
fn typescript_bindings_file_matches_generated_output() {
    let rendered = render_typescript();
    let path = generated_protocol_path();
    let should_update = env::var("HARN_UPDATE_TS").is_ok_and(|v| !v.is_empty() && v != "0");
    if should_update {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, &rendered).unwrap();
    }

    let on_disk = fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "failed to read {}: {err}; generate with `HARN_UPDATE_TS=1 cargo test -p harn-protocol`",
            path.display()
        )
    });
    assert_eq!(
        on_disk,
        rendered,
        "{} drifted from Rust definitions; regenerate with `HARN_UPDATE_TS=1 cargo test -p harn-protocol`",
        path.display()
    );
}
