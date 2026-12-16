//! Guardian auto-approval review tracking, escalation, and per-item completion attribution.

use harn_protocol::ToolAutoReview;
use serde_json::Value;

use crate::error::DriverError;
use crate::event::DriverEvent;

use super::CodexTranslator;
use super::item_decoders::non_empty_trimmed_opt;
use super::wire::RawAutoApprovalReviewParams;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum DirectAutoReviewScope {
    Command,
    ApplyPatch,
    McpToolCall,
    RequestPermissions,
}

#[derive(Debug, Clone)]
pub(super) struct RecordedAutoReview {
    mode: String,
    status: String,
    risk_level: Option<String>,
    rationale: Option<String>,
    escalated_to_user: bool,
}

impl RecordedAutoReview {
    fn risk_token(&self) -> Option<String> {
        self.risk_level
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|level| format!("risk_{level}"))
    }

    fn escalation_trigger(&self) -> Option<String> {
        match self.status.as_str() {
            "timedOut" => Some("timed_out".to_owned()),
            "aborted" => Some("aborted".to_owned()),
            "denied" => self.risk_token().or_else(|| Some("denied".to_owned())),
            other => self.risk_token().or_else(|| Some(other.to_owned())),
        }
    }

    pub(super) fn to_escalated_review(&self) -> Option<ToolAutoReview> {
        if self.status == "approved" {
            return None;
        }
        Some(ToolAutoReview::Escalated {
            mode: self.mode.clone(),
            trigger: self.escalation_trigger(),
            rationale: self.rationale.clone(),
        })
    }

    fn into_completed_review(self) -> Option<ToolAutoReview> {
        if self.status == "approved" {
            return Some(ToolAutoReview::Approved { mode: self.mode });
        }
        if self.escalated_to_user {
            let trigger = self.escalation_trigger();
            return Some(ToolAutoReview::Escalated {
                mode: self.mode,
                trigger,
                rationale: self.rationale,
            });
        }
        if self.status == "denied" {
            let reason = self.risk_token();
            return Some(ToolAutoReview::Denied {
                mode: self.mode,
                reason,
                rationale: self.rationale,
            });
        }
        // `timedOut` / `aborted` without a user approval request are neither approved, denied, nor escalated.
        None
    }
}

impl CodexTranslator {
    pub(super) fn handle_auto_approval_review_started(
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let _parsed: RawAutoApprovalReviewParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/autoApprovalReview/started params",
                    err,
                )
            })?;
        Ok(Vec::new())
    }

    pub(super) fn handle_auto_approval_review_completed(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawAutoApprovalReviewParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/autoApprovalReview/completed params",
                    err,
                )
            })?;
        if parsed.review.status == "inProgress" {
            return Ok(Vec::new());
        }
        let Some(target_item_id) = parsed.target_item_id.filter(|id| !id.trim().is_empty()) else {
            return Ok(Vec::new());
        };
        let Some(action) = parsed.action else {
            return Ok(Vec::new());
        };
        let mode = self.auto_review_mode();
        let recorded = RecordedAutoReview {
            mode,
            status: parsed.review.status,
            risk_level: parsed.review.risk_level,
            rationale: non_empty_trimmed_opt(parsed.review.rationale.as_deref()).map(str::to_owned),
            escalated_to_user: false,
        };

        let direct_scope = match action.action_type.as_str() {
            "command" => Some(DirectAutoReviewScope::Command),
            "applyPatch" => Some(DirectAutoReviewScope::ApplyPatch),
            "mcpToolCall" => Some(DirectAutoReviewScope::McpToolCall),
            "requestPermissions" => Some(DirectAutoReviewScope::RequestPermissions),
            _ => None,
        };
        if let Some(scope) = direct_scope {
            let key = (scope, target_item_id);
            // Keep an existing human escalation intact if a parent item runs another review.
            if let Some(existing) = self.turn.completed_auto_reviews.get(&key)
                && existing.escalated_to_user
                && recorded.status == "approved"
            {
                return Ok(Vec::new());
            }
            self.turn.completed_auto_reviews.insert(key, recorded);
        } else if action.action_type == "writeStdin" {
            // Child stdin reviews share the parent command's `targetItemId`; scope them by
            // `(turnId, targetItemId, approvalId)` so they never overwrite parent results.
            if let (Some(turn_id), Some(cb_id)) = (
                non_empty_trimmed_opt(parsed.turn_id.as_deref()),
                non_empty_trimmed_opt(action.approval_id.as_deref()),
            ) {
                self.turn.completed_stdin_auto_reviews.insert(
                    (turn_id.to_owned(), target_item_id, cb_id.to_owned()),
                    recorded,
                );
            }
        }
        // Skip `execve` sub-reviews and `networkAccess` (no 1:1 parent item attribution).
        Ok(Vec::new())
    }

    fn auto_review_mode(&self) -> String {
        if let Some(mode) = self.reported_permission_mode() {
            return mode.mode_id().to_owned();
        }
        self.approvals_reviewer
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("auto_review")
            .to_owned()
    }

    pub(super) fn escalate_auto_review(
        &mut self,
        scope: DirectAutoReviewScope,
        item_id: &str,
    ) -> Option<ToolAutoReview> {
        let review = self
            .turn
            .completed_auto_reviews
            .get_mut(&(scope, item_id.to_owned()))?;
        let escalated = review.to_escalated_review()?;
        review.escalated_to_user = true;
        Some(escalated)
    }

    pub(super) fn take_auto_review(
        &mut self,
        scope: DirectAutoReviewScope,
        item_id: &str,
    ) -> Option<ToolAutoReview> {
        self.turn
            .completed_auto_reviews
            .remove(&(scope, item_id.to_owned()))
            .and_then(RecordedAutoReview::into_completed_review)
    }
}
