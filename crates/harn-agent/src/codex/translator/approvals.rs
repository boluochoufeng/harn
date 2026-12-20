//! Codex server-request correlation, approval/question encoding, and turn-scoped approval IDs.

use std::collections::BTreeMap;

use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOption, ApprovalOptionKind,
    RPC_CODE_METHOD_NOT_FOUND, TurnId,
};
use serde_json::{Value, json};

use crate::codex::frame::{CodexOutboundFrame, CodexRpcError, CodexServerRequest, CodexWireId};
use crate::codex::permission::codex_approval_options;
use crate::codex::protocol::{
    SERVER_REQ_COMMAND_APPROVAL, SERVER_REQ_FILE_CHANGE_APPROVAL, SERVER_REQ_MCP_ELICITATION,
    SERVER_REQ_PERMISSIONS_APPROVAL, SERVER_REQ_USER_INPUT, build_approval_decision_response,
    build_permissions_approval_response, build_user_input_response,
};
use crate::error::DriverError;
use crate::event::DriverEvent;

use super::CodexTranslator;
use super::auto_review::DirectAutoReviewScope;
use super::item_decoders::non_empty_trimmed_opt;
use super::wire::{
    RawCommandApprovalParams, RawFileChangeApprovalParams, RawMcpElicitationParams,
    RawPermissionsApprovalParams, RawQuestionItem, RawUserInputParams,
};

/// Codex allows session persistence only when this scope appears in the request metadata.
const PERSIST_SESSION: &str = "session";
/// Codex saves an approval across sessions only for this explicit scope.
const PERSIST_ALWAYS: &str = "always";

#[derive(Debug, Clone)]
pub(super) enum PendingServerRequestKind {
    CommandExecution,
    FileChange,
    Permissions { requested: Value },
    McpElicitation { options: Vec<ApprovalOption> },
    UserInput,
}

#[derive(Debug, Clone)]
pub(super) struct PendingServerRequest {
    pub(super) approval_id: ApprovalId,
    pub(super) turn_id: Option<TurnId>,
    pub(super) kind: PendingServerRequestKind,
}

impl CodexTranslator {
    /// Encodes a client response frame answering a pending server approval request.
    ///
    /// Does not remove the pending server request until `serverRequest/resolved` confirms it on
    /// the wire (matching live `codex app-server` sequencing).
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown, already resolved, or
    /// refers to a structured user-input prompt, or if the decision was not offered.
    pub fn encode_approval_response(
        &self,
        approval_id: &ApprovalId,
        decision: &ApprovalDecision,
    ) -> Result<CodexOutboundFrame, DriverError> {
        let server_req_id = self
            .approval_to_server_request
            .get(approval_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "no pending Codex approval request matches this approval_id".to_owned(),
            })?;
        let pending = self
            .pending_server_requests
            .get(server_req_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "pending server request state missing for approval_id".to_owned(),
            })?;

        match &pending.kind {
            PendingServerRequestKind::CommandExecution | PendingServerRequestKind::FileChange => {
                build_approval_decision_response(
                    server_req_id.clone(),
                    approval_id.as_str(),
                    decision,
                )
            }
            PendingServerRequestKind::Permissions { requested } => {
                build_permissions_approval_response(
                    server_req_id.clone(),
                    approval_id.as_str(),
                    requested,
                    decision,
                )
            }
            PendingServerRequestKind::McpElicitation { options } => {
                let selected = options.iter().find(|option| match decision {
                    ApprovalDecision::AllowOnce => option.kind == ApprovalOptionKind::AllowOnce,
                    ApprovalDecision::AllowSession => {
                        option.kind == ApprovalOptionKind::AllowSession
                    }
                    ApprovalDecision::Deny { .. } => option.kind == ApprovalOptionKind::DenyOnce,
                    ApprovalDecision::SelectOption { option_id } => option.option_id == *option_id,
                    _ => false,
                });
                let result = match selected.map(|option| option.kind) {
                    Some(ApprovalOptionKind::AllowOnce) => {
                        json!({"action": "accept", "content": {}})
                    }
                    Some(ApprovalOptionKind::AllowSession) => {
                        json!({"action": "accept", "content": {}, "_meta": {"persist": PERSIST_SESSION}})
                    }
                    Some(ApprovalOptionKind::AllowAlways) => {
                        json!({"action": "accept", "content": {}, "_meta": {"persist": PERSIST_ALWAYS}})
                    }
                    Some(ApprovalOptionKind::DenyOnce) => {
                        json!({"action": "decline", "content": null})
                    }
                    Some(ApprovalOptionKind::CancelTurn) => {
                        json!({"action": "cancel", "content": null})
                    }
                    _ => {
                        return Err(DriverError::InvalidApproval {
                            approval_id: approval_id.as_str().to_owned(),
                            reason: "decision was not offered for this MCP tool call".to_owned(),
                        });
                    }
                };
                Ok(CodexOutboundFrame::ServerRequestResponse {
                    id: server_req_id.clone(),
                    result,
                })
            }
            PendingServerRequestKind::UserInput => Err(DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "request is a structured user-input prompt, not an approval decision"
                    .to_owned(),
            }),
        }
    }

    /// Encodes a client response frame answering a pending `item/tool/requestUserInput` prompt.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown, already resolved, or
    /// refers to a command/file/permissions approval rather than a structured user-input prompt.
    pub fn encode_user_input_response(
        &self,
        approval_id: &ApprovalId,
        answers: &BTreeMap<String, Vec<String>>,
    ) -> Result<CodexOutboundFrame, DriverError> {
        let server_req_id = self
            .approval_to_server_request
            .get(approval_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "no pending Codex user-input request matches this approval_id".to_owned(),
            })?;
        let pending = self
            .pending_server_requests
            .get(server_req_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "pending server request state missing for approval_id".to_owned(),
            })?;

        if !matches!(pending.kind, PendingServerRequestKind::UserInput) {
            return Err(DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "request is an approval prompt, not a structured user-input request"
                    .to_owned(),
            });
        }

        Ok(build_user_input_response(server_req_id.clone(), answers))
    }

    pub(super) fn handle_server_request(
        &mut self,
        req: CodexServerRequest,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let params = req.params.unwrap_or(Value::Null);

        match req.method.as_str() {
            SERVER_REQ_COMMAND_APPROVAL => self.handle_command_approval_request(req.id, params),
            SERVER_REQ_FILE_CHANGE_APPROVAL => {
                self.handle_file_change_approval_request(req.id, params)
            }
            SERVER_REQ_PERMISSIONS_APPROVAL => {
                self.handle_permissions_approval_request(req.id, params)
            }
            SERVER_REQ_USER_INPUT => self.handle_user_input_request(req.id, params),
            SERVER_REQ_MCP_ELICITATION
                if params["mode"] == "form"
                    && params["_meta"]["codex_approval_kind"] == "mcp_tool_call"
                    && (params["turnId"].is_string() || self.turn.active_id.is_some()) =>
            {
                self.handle_mcp_elicitation(req.id, params)
            }
            other => {
                tracing::debug!(
                    method = other,
                    id = %req.id,
                    "queueing JSON-RPC -32601 reply for unsupported Codex server request"
                );
                self.outbound_responses
                    .push_back(CodexOutboundFrame::ServerRequestError {
                        id: req.id,
                        error: CodexRpcError {
                            code: RPC_CODE_METHOD_NOT_FOUND,
                            message: format!("unsupported Codex server request method: {other}"),
                            data: None,
                        },
                    });
                Ok(Vec::new())
            }
        }
    }

    fn handle_mcp_elicitation(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawMcpElicitationParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode mcpServer/elicitation/request params", err)
        })?;
        let turn_id = match parsed.turn_id {
            Some(provider_id) => self.resolve_or_fallback_turn_id(&provider_id)?,
            None => self
                .turn
                .active_id
                .clone()
                .expect("standalone elicitations are unsupported outside an active turn"),
        };
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        // Codex advertises either one scope or an array, but accepts only one in the reply.
        let offered = |scope: &str| match &parsed.meta.persist {
            Value::Array(scopes) => scopes.iter().any(|value| value == scope),
            value => value == scope,
        };
        let option = |id: &str, label: &str, kind| ApprovalOption {
            option_id: id.to_owned(),
            label: label.to_owned(),
            kind,
        };
        let mut options = vec![option(
            "accept",
            "Allow once",
            ApprovalOptionKind::AllowOnce,
        )];
        if offered(PERSIST_SESSION) {
            options.push(option(
                "accept_session",
                "Allow for session",
                ApprovalOptionKind::AllowSession,
            ));
        }
        if offered(PERSIST_ALWAYS) {
            options.push(option(
                "accept_always",
                "Always allow",
                ApprovalOptionKind::AllowAlways,
            ));
        }
        options.push(option("decline", "Decline", ApprovalOptionKind::DenyOnce));
        options.push(option("cancel", "Cancel", ApprovalOptionKind::CancelTurn));
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::McpElicitation {
                options: options.clone(),
            },
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review: None,
            turn_id,
            tool_call_id: None,
            action: ApprovalAction::ToolCall {
                // The request has its own identity and no associated Codex item.
                tool_call_id: approval_id.as_str().to_owned(),
                title: format!(
                    "{} / {} — {}",
                    parsed.server_name, parsed.meta.tool_name, parsed.message
                ),
                raw_input: parsed.meta.tool_params,
            },
            approval_id,
            options,
        }])
    }

    fn handle_command_approval_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawCommandApprovalParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json(
                "failed to decode item/commandExecution/requestApproval params",
                err,
            )
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        let command = parsed.display_command();
        let callback_approval_id = non_empty_trimmed_opt(parsed.approval_id.as_deref());
        let is_write_stdin = parsed.kind.as_deref() == Some("writeStdin");
        let (auto_review, tool_call_id) = if is_write_stdin {
            let review = callback_approval_id
                .and_then(|cb_id| {
                    self.turn.completed_stdin_auto_reviews.remove(&(
                        parsed.turn_id.clone(),
                        parsed.item_id.clone(),
                        cb_id.to_owned(),
                    ))
                })
                .and_then(|recorded| recorded.to_escalated_review());
            // Keep child stdin prompts detached from the parent command item so they neither
            // mark a running command as Proposed nor overwrite its own auto-review badge.
            (review, None)
        } else if callback_approval_id.is_some() {
            // Child execve / callback prompts do not represent the parent command's own review.
            (None, None)
        } else {
            (
                self.escalate_auto_review(DirectAutoReviewScope::Command, &parsed.item_id),
                Some(parsed.item_id),
            )
        };
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::CommandExecution,
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review,
            turn_id,
            approval_id,
            tool_call_id,
            action: ApprovalAction::CommandExecution {
                command,
                cwd: parsed.cwd,
                reason: parsed.reason,
            },
            options: codex_approval_options(),
        }])
    }

    fn handle_file_change_approval_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawFileChangeApprovalParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/fileChange/requestApproval params",
                    err,
                )
            })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        let changes = self
            .turn
            .in_flight_file_changes
            .get(&parsed.item_id)
            .cloned()
            .unwrap_or_default();
        let auto_review =
            self.escalate_auto_review(DirectAutoReviewScope::ApplyPatch, &parsed.item_id);
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::FileChange,
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review,
            turn_id,
            approval_id,
            tool_call_id: Some(parsed.item_id),
            action: ApprovalAction::FileChange {
                changes,
                grant_root: parsed.grant_root,
                reason: parsed.reason,
            },
            options: codex_approval_options(),
        }])
    }

    fn handle_permissions_approval_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawPermissionsApprovalParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/permissions/requestApproval params",
                    err,
                )
            })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        let auto_review = parsed.item_id.as_deref().and_then(|item_id| {
            self.escalate_auto_review(DirectAutoReviewScope::RequestPermissions, item_id)
        });
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::Permissions {
                requested: parsed.permissions.clone(),
            },
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review,
            turn_id,
            approval_id,
            tool_call_id: parsed.item_id,
            action: ApprovalAction::Permissions {
                cwd: parsed.cwd,
                requested: parsed.permissions,
                reason: parsed.reason,
            },
            options: codex_approval_options(),
        }])
    }

    fn handle_user_input_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawUserInputParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/tool/requestUserInput params", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        if parsed.is_blocking {
            self.register_pending_server_request(
                id,
                approval_id.clone(),
                Some(turn_id.clone()),
                PendingServerRequestKind::UserInput,
            );
        } else {
            // Codex still awaits the RPC response when the user can reply in a later turn.
            self.outbound_responses
                .push_back(build_user_input_response(id, &BTreeMap::new()));
        }
        Ok(vec![DriverEvent::QuestionAsked {
            turn_id,
            approval_id,
            tool_call_id: parsed.item_id,
            message: None,
            is_blocking: parsed.is_blocking,
            questions: parsed
                .questions
                .into_iter()
                .map(RawQuestionItem::into_question_item)
                .collect(),
        }])
    }

    fn register_pending_server_request(
        &mut self,
        id: CodexWireId,
        approval_id: ApprovalId,
        turn_id: Option<TurnId>,
        kind: PendingServerRequestKind,
    ) {
        self.approval_to_server_request
            .insert(approval_id.clone(), id.clone());
        self.pending_server_requests.insert(
            id,
            PendingServerRequest {
                approval_id,
                turn_id,
                kind,
            },
        );
    }
}

/// Deterministically derives an injective, turn-scoped [`ApprovalId`] from a canonical [`TurnId`]
/// and Codex server request ID.
///
/// Scoping by a length-prefixed [`TurnId`] plus typed wire tag (`i:` vs `s:`) prevents both
/// process-restart counter reuse (`0, 1, ...`) and collisions between integer and string wire IDs
/// across arbitrary turn identifiers. String wire IDs containing whitespace, control characters,
/// or `%` are percent-encoded.
#[must_use]
#[expect(
    clippy::missing_panics_doc,
    reason = "prefix starts with ASCII, turn_id has no control chars, and wire suffix is non-empty ASCII/percent-encoded, so ApprovalId::try_new is infallible"
)]
pub fn approval_id_for_server_request(turn_id: &TurnId, id: &CodexWireId) -> ApprovalId {
    let turn = turn_id.as_str();
    let prefix = format!("codex_{}:{turn}:", turn.len());
    let raw = match id {
        CodexWireId::Int(n) => format!("{prefix}i:{n}"),
        CodexWireId::String(s) => {
            let mut buf = String::with_capacity(prefix.len() + "s:".len() + s.len());
            buf.push_str(&prefix);
            buf.push_str("s:");
            for ch in s.chars() {
                if ch.is_control() || ch.is_whitespace() || ch == '%' {
                    for byte in ch.to_string().as_bytes() {
                        use std::fmt::Write as _;
                        let _ = write!(buf, "%{byte:02X}");
                    }
                } else {
                    buf.push(ch);
                }
            }
            buf
        }
    };
    ApprovalId::try_new(raw).expect(
        "turn-scoped codex approval ID is non-empty, has non-whitespace boundaries, and contains no control characters",
    )
}
