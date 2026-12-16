//! Native Codex `app-server --stdio` wire framing, permission mapping, state translation, and
//! live subprocess driver/session implementation.

mod config;
mod driver;
mod frame;
mod permission;
mod protocol;
mod session;
mod translator;

pub use crate::isolation::{CODEX_FILE_CREDENTIAL_STORE_OVERRIDE, ENV_CODEX_HOME};
pub use config::{
    CodexDriverConfig, DEFAULT_CODEX_EXECUTABLE, DEFAULT_HANDSHAKE_TIMEOUT,
    DEFAULT_SHUTDOWN_TIMEOUT, DEFAULT_WRITE_TIMEOUT, encode_mcp_servers_override,
};
pub use driver::CodexDriver;
pub use frame::{
    CodexInboundFrame, CodexOutboundFrame, CodexRpcError, CodexRpcResponse,
    CodexServerNotification, CodexServerRequest, CodexWireId, decode_inbound_line,
    decode_inbound_value, decode_outbound_line, decode_outbound_value, encode_outbound_frame,
    encode_outbound_line, outbound_frame_to_value,
};
pub use permission::{
    CodexAllowedApprovalPolicy, CodexApprovalPolicy, CodexApprovalsReviewer,
    CodexAutoReviewRequirements, CodexConfigRequirements, CodexExpectedPermissions,
    CodexPermissionAxes, CodexPermissionMode, CodexPermissionProfileEntry, CodexSandboxMode,
    PROFILE_DANGER_FULL_ACCESS, PROFILE_READ_ONLY, PROFILE_WORKSPACE, codex_approval_options,
    codex_decision_wire_str, default_codex_permission_mode, reported_codex_permission_mode,
    resolve_allowed_permission_modes, resolve_allowed_permission_modes_for_model,
};
pub use protocol::{
    CodexAccountReadResult, CodexClientInfo, CodexInitializeResult, CodexModelListResult,
    CodexThreadEnvelopeResult, CodexThreadResumeParams, CodexThreadStartParams,
    CodexTurnStartParams, METHOD_ACCOUNT_RATE_LIMITS_READ, METHOD_ACCOUNT_READ,
    METHOD_CONFIG_REQUIREMENTS_READ, METHOD_INITIALIZE, METHOD_INITIALIZED, METHOD_MODEL_LIST,
    METHOD_PERMISSION_PROFILE_LIST, METHOD_THREAD_DELETE, METHOD_THREAD_RESUME,
    METHOD_THREAD_START, METHOD_TURN_INTERRUPT, METHOD_TURN_START, NOTIF_AGENT_MESSAGE_DELTA,
    NOTIF_AUTO_APPROVAL_REVIEW_COMPLETED, NOTIF_AUTO_APPROVAL_REVIEW_STARTED,
    NOTIF_COMMAND_OUTPUT_DELTA, NOTIF_ERROR, NOTIF_ITEM_COMPLETED, NOTIF_ITEM_STARTED,
    NOTIF_MCP_TOOL_CALL_PROGRESS, NOTIF_RATE_LIMITS_UPDATED, NOTIF_REASONING_SUMMARY_PART_ADDED,
    NOTIF_REASONING_SUMMARY_TEXT_DELTA, NOTIF_SERVER_REQUEST_RESOLVED, NOTIF_THREAD_COMPACTED,
    NOTIF_THREAD_STARTED, NOTIF_THREAD_STATUS_CHANGED, NOTIF_TOKEN_USAGE_UPDATED,
    NOTIF_TURN_COMPLETED, NOTIF_TURN_DIFF_UPDATED, NOTIF_TURN_PLAN_UPDATED, NOTIF_TURN_STARTED,
    SERVER_REQ_COMMAND_APPROVAL, SERVER_REQ_FILE_CHANGE_APPROVAL, SERVER_REQ_MCP_ELICITATION,
    SERVER_REQ_PERMISSIONS_APPROVAL, SERVER_REQ_USER_INPUT, ThreadPersistence,
    build_account_rate_limits_read_request, build_account_read_request,
    build_approval_decision_response, build_config_requirements_read_request,
    build_initialize_request, build_initialized_notification, build_model_list_request,
    build_permission_profile_list_request, build_permissions_approval_response,
    build_thread_delete_request, build_thread_resume_request, build_thread_start_request,
    build_turn_interrupt_request, build_turn_start_request, build_user_input_response,
    parse_config_requirements, parse_permission_profile_list, parse_quota_snapshot,
    parse_thread_envelope_result, parse_turn_start_result,
};
pub use session::CodexSession;
pub use translator::{
    CodexThreadStatus, CodexTranslator, PendingClientRequest, approval_id_for_server_request,
};
