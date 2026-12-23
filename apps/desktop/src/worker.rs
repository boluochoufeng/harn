//! Derives worker progress, delivery choices and parent-wide cancellation scope.

use harn_protocol::{
    Thread, ThreadId, ThreadQueue, ThreadStatus, TurnId, WorkerBatchId, WorkerBatchSummary,
    WorkerDeliveryState as Delivery, WorkerRunId, WorkerRunStatus as Status, WorkerWakeMode,
    WorkspaceId,
};

/// Pins navigation to the assignment rather than the latest use of a worker.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TurnDestination {
    /// Selects the actual workspace of the surviving child.
    pub(crate) workspace_id: WorkspaceId,
    /// Identifies the conversation to read.
    pub(crate) thread_id: ThreadId,
    /// Identifies the single acceptable assignment turn.
    pub(crate) turn_id: TurnId,
}

/// Counts all siblings in a batch while at least one assignment still needs attention.
#[derive(Default, Debug)]
pub(crate) struct Progress {
    /// Counts assignments still executing.
    pub(crate) running_count: usize,
    /// Includes already delivered siblings in the progress numerator.
    pub(crate) settled_in_active_count: usize,
    /// Excludes entire batches once all assignments leave the waiting set.
    pub(crate) total_in_active_count: usize,
    /// Counts settled results awaiting a first claim.
    pub(crate) pending_count: usize,
    /// Preserves distinct uncertain parent attempts in first-seen order.
    pub(crate) uncertain_turns: Vec<TurnId>,
    /// Indicates whether automatic delivery blocks the normal queue.
    pub(crate) has_waiting_auto_workers: bool,
}

impl Progress {
    /// Exposes early or manual delivery only when the scheduler will not immediately wake.
    pub(crate) fn can_wake_batch(&self, parent: &Thread, mode: WorkerWakeMode) -> bool {
        parent.status.is_launchable()
            && self.pending_count > 0
            && (mode == WorkerWakeMode::Manual
                || parent.hold_auto_wake
                || self.running_count > 0
                || matches!(parent.status, ThreadStatus::Error { .. }))
    }

    /// Validates a retry against the exact set of still-uncertain attempts.
    pub(crate) fn can_retry(&self, parent: &Thread, turn: &TurnId) -> bool {
        parent.status.is_launchable() && self.uncertain_turns.contains(turn)
    }

    /// Chooses one message for the bottom status slot.
    pub(crate) fn label(&self, parent: &Thread) -> Option<String> {
        if !self.has_waiting_auto_workers
            || !parent.status.is_launchable()
            || (parent.status == ThreadStatus::Ready && self.uncertain_turns.is_empty())
        {
            return None;
        }
        Some(if self.running_count > 0 {
            format!(
                "Waiting for workers ({}/{}){}",
                self.settled_in_active_count,
                self.total_in_active_count,
                if parent.hold_auto_wake {
                    " · auto-wake held"
                } else {
                    ""
                }
            )
        } else if !self.uncertain_turns.is_empty() {
            "Worker wake needs retry".into()
        } else {
            format!(
                "Workers ready ({}){}",
                self.pending_count,
                if parent.hold_auto_wake {
                    " · held"
                } else {
                    ""
                }
            )
        })
    }
}

/// Summarizes a dispatch or a set of batches including manual assignments.
pub(crate) fn summarize_workers<'a>(
    batches: impl IntoIterator<Item = &'a WorkerBatchSummary>,
) -> Progress {
    let mut p = Progress::default();
    for batch in batches {
        let mut active = false;
        for run in &batch.runs {
            match &run.status {
                Status::Running => p.running_count += 1,
                Status::Settled {
                    delivery: Delivery::Pending,
                    ..
                } => p.pending_count += 1,
                Status::Settled {
                    delivery: Delivery::UncertainDelivery { parent_turn_id },
                    ..
                } => {
                    if !p.uncertain_turns.contains(parent_turn_id) {
                        p.uncertain_turns.push(parent_turn_id.clone());
                    }
                }
                _ => continue,
            }
            active = true;
        }
        if active {
            p.total_in_active_count += batch.runs.len();
            p.has_waiting_auto_workers |= batch.wake_mode == WorkerWakeMode::Auto;
        }
    }
    p.settled_in_active_count = p.total_in_active_count - p.running_count;
    p
}

/// Excludes manual dispatches from the status strip and queue scheduler.
pub(crate) fn summarize_auto_workers(batches: &[WorkerBatchSummary]) -> Progress {
    summarize_workers(
        batches
            .iter()
            .filter(|b| b.wake_mode == WorkerWakeMode::Auto),
    )
}

/// Captures the identities behind a confirmation so replacements revoke consent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StopAllScope {
    turn: Option<TurnId>,
    auto: Vec<WorkerRunId>,
    manual: Vec<WorkerRunId>,
    batches: Vec<WorkerBatchId>,
    pause_revision: Option<u64>,
    hold: bool,
}

impl StopAllScope {
    /// Mirrors the daemon's parent lock scope, including manual runs and queued messages.
    pub(crate) fn new(
        parent: &Thread,
        batches: &[WorkerBatchSummary],
        queue: Option<&ThreadQueue>,
    ) -> Self {
        let mut scope = Self {
            turn: parent.status.active_turn_id().cloned(),
            auto: vec![],
            manual: vec![],
            batches: vec![],
            pause_revision: queue
                .filter(|q| !q.paused && !q.items.is_empty())
                .map(|q| q.revision),
            hold: false,
        };
        for b in batches {
            let auto = b.wake_mode == WorkerWakeMode::Auto;
            let mut affected = false;
            for run in &b.runs {
                match run.status {
                    Status::Running => {
                        if auto {
                            scope.auto.push(run.run_id.clone());
                        } else {
                            scope.manual.push(run.run_id.clone());
                        }
                        affected = true;
                    }
                    Status::Settled {
                        delivery:
                            Delivery::Claimed { .. }
                            | Delivery::Pending
                            | Delivery::UncertainDelivery { .. },
                        ..
                    } if auto => affected = true,
                    _ => {}
                }
            }
            if affected {
                scope.batches.push(b.batch_id.clone());
                scope.hold |= auto;
            }
        }
        scope
    }

    /// Requires explicit consent when stopping beyond a single automatic group.
    pub(crate) fn confirm(&self) -> bool {
        self.turn.is_some() || !self.manual.is_empty() || self.batches.len() > 1
    }

    /// Names each side effect of the parent-wide command.
    pub(crate) fn description(&self) -> String {
        let mut text = format!(
            "Running workers · {} Auto · {} Manual\nAffected batches · {}",
            self.auto.len(),
            self.manual.len(),
            self.batches.len()
        );
        if let Some(turn) = &self.turn {
            text.push_str(&format!("\nCancel the active parent turn ({turn})."));
        }
        if self.hold {
            text.push_str("\nHold automatic wake-up.");
        }
        if self.pause_revision.is_some() {
            text.push_str("\nPause the parent queue.");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parent() -> Thread {
        serde_json::from_value(json!({
            "id":"parent","workspace_id":"main","title":"Build","provider_instance_id":"account",
            "role":{"kind":"user"},"hold_auto_wake":false,"status":{"state":"idle"},
            "total_input_tokens":0,"total_output_tokens":0,"created_at_ms":1,"updated_at_ms":1
        }))
        .unwrap()
    }

    fn batch(id: &str, mode: WorkerWakeMode, statuses: &[&str]) -> WorkerBatchSummary {
        let runs=statuses.iter().enumerate().map(|(i,status)|{
            let delivery=match *status {
                "pending"=>json!({"state":"pending"}),
                "delivered"=>json!({"state":"submitted","parent_turn_id":"old"}),
                "claimed"=>json!({"state":"claimed","parent_turn_id":"claim"}),
                _=>json!({"state":"uncertain_delivery","parent_turn_id":status}),
            };
            let status=if *status=="running"{json!({"state":"running"})}else{
                json!({"state":"settled","settled_at_ms":2,"delivery":delivery,
                    "outcome":{"kind":"cancelled","reason":"worker_cancel"}})
            };
            json!({"run_id":format!("{id}{i}"),"child_turn_id":"t","created_at_ms":1,"status":status,
                "provider":{"driver_kind":"codex","label":"Provider"},"brief":"task",
                "workspace":{"mode":"inherit"},"write_access":"read_only"})
        }).collect::<Vec<_>>();
        serde_json::from_value(
            json!({"batch_id":id,"parent_thread_id":"parent","workspace_id":"main",
            "origin":{"kind":"explicit"},"wake_mode":mode,"created_at_ms":1,"runs":runs}),
        )
        .unwrap()
    }

    #[test]
    fn progress_includes_siblings_only_in_waiting_batches_and_deduplicates_attempts() {
        let batches = [
            batch("old", WorkerWakeMode::Auto, &["delivered", "claimed"]),
            batch(
                "auto",
                WorkerWakeMode::Auto,
                &["running", "pending", "claimed", "delivered", "a", "b", "a"],
            ),
            batch(
                "manual",
                WorkerWakeMode::Manual,
                &["running", "pending", "c"],
            ),
        ];
        let p = summarize_workers(&batches);
        assert_eq!(
            (
                p.running_count,
                p.total_in_active_count,
                p.settled_in_active_count,
                p.pending_count
            ),
            (2, 10, 8, 2)
        );
        assert_eq!(p.uncertain_turns.len(), 3);
        let auto = summarize_auto_workers(&batches);
        assert_eq!(
            auto.label(&parent()).as_deref(),
            Some("Waiting for workers (6/7)")
        );
        assert_eq!(
            auto.uncertain_turns
                .iter()
                .map(TurnId::as_str)
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(!summarize_auto_workers(&batches[2..]).has_waiting_auto_workers);
        assert!(!summarize_auto_workers(&batches[..1]).has_waiting_auto_workers);
    }

    #[test]
    fn launchability_hold_and_delivery_eligibility_are_independent() {
        let mut t = parent();
        let b = batch("auto", WorkerWakeMode::Auto, &["pending"]);
        let p = summarize_workers([&b]);
        assert!(!p.can_wake_batch(&t, WorkerWakeMode::Auto));
        assert!(p.can_wake_batch(&t, WorkerWakeMode::Manual));
        t.hold_auto_wake = true;
        assert!(p.can_wake_batch(&t, WorkerWakeMode::Auto));
        assert_eq!(p.label(&t).as_deref(), Some("Workers ready (1) · held"));
        t.hold_auto_wake = false;
        t.status = ThreadStatus::Error {
            code: "error".into(),
            message: "failed".into(),
        };
        assert!(p.can_wake_batch(&t, WorkerWakeMode::Auto));
        t.status = ThreadStatus::Ready;
        assert!(p.label(&t).is_none());
        let attempt = "attempt".parse().unwrap();
        let retry = summarize_workers([&batch("a", WorkerWakeMode::Auto, &["attempt"])]);
        assert_eq!(retry.label(&t).as_deref(), Some("Worker wake needs retry"));
        assert!(retry.can_retry(&t, &attempt));
        assert!(!retry.can_retry(&t, &"other".parse().unwrap()));
        t.status = ThreadStatus::Running {
            turn_id: "active".parse().unwrap(),
        };
        assert!(!p.can_wake_batch(&t, WorkerWakeMode::Manual));
        assert!(retry.label(&t).is_none());
        assert!(!retry.can_retry(&t, &attempt));
    }

    #[test]
    fn stop_scope_distinguishes_affected_runs_from_historical_batches() {
        let mut t = parent();
        let mut batches = vec![
            batch("a", WorkerWakeMode::Auto, &["running"]),
            batch("old", WorkerWakeMode::Manual, &["delivered"]),
        ];
        let first = StopAllScope::new(&t, &batches, None);
        assert!(!first.confirm());
        batches.push(batch("b", WorkerWakeMode::Auto, &["running"]));
        assert!(StopAllScope::new(&t, &batches, None).confirm());
        batches.pop();
        batches[0].wake_mode = WorkerWakeMode::Manual;
        let manual = StopAllScope::new(&t, &batches, None);
        assert!(manual.confirm() && !manual.hold);
        t.status = ThreadStatus::Running {
            turn_id: "busy".parse().unwrap(),
        };
        let mut queue: ThreadQueue =
            serde_json::from_value(json!({"revision":3,"items":[{"text":"next"}],"paused":false}))
                .unwrap();
        let scope = StopAllScope::new(&t, &batches, Some(&queue));
        assert!(scope.confirm() && scope.description().contains("busy"));
        assert_eq!(scope.pause_revision, Some(3));
        queue.paused = true;
        assert!(
            StopAllScope::new(&t, &batches, Some(&queue))
                .pause_revision
                .is_none()
        );
    }
}
