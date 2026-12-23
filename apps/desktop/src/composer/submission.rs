//! Correlates a frozen prompt with its single-use write and durable receipt.

use super::draft::FrozenDraft;
use harn_protocol::{
    ClientRequestId, EventSeq, ThreadId, ThreadReconcileRequestParams as Query,
    ThreadReconcileRequestResult as Receipt, ThreadRequestTarget as Target, TurnId,
};

/// Tracks pending writes separately from canonical timeline events.
#[derive(Debug, Default)]
pub(crate) enum Submission {
    /// Has no outstanding write.
    #[default]
    Draft,
    /// Waits for a direct response or a matching event.
    Pending(Query, FrozenDraft),
    /// Waits for an authoritative receipt, including cold startup.
    AwaitingReconciliation(Query, FrozenDraft, Option<TurnId>),
    /// Restores the first prompt without implicitly sending after a recovered create.
    Created(ThreadId, FrozenDraft),
    /// Returns a fenced draft to its owner.
    Restore(FrozenDraft),
    /// Locates the matching canonical user message.
    Confirmed(TurnId, EventSeq),
    /// Records the insertion revision without replacing newer queue snapshots.
    Enqueued(u64),
}

impl Submission {
    /// Allocates a new identity per operation, including the send following creation.
    pub(crate) fn begin(target: Target, draft: FrozenDraft) -> Self {
        let client_request_id = ClientRequestId::try_new(uuid::Uuid::new_v4().to_string())
            .expect("UUIDs are nonempty printable identifiers");
        Self::Pending(
            Query {
                client_request_id,
                target,
            },
            draft,
        )
    }

    /// Identifies the in-flight write for the transport.
    pub(crate) fn request(&self) -> Option<&Query> {
        match self {
            Self::Pending(q, _) | Self::AwaitingReconciliation(q, ..) => Some(q),
            _ => None,
        }
    }

    /// Retains the original identity until reconciliation completes.
    pub(crate) fn disconnected(self) -> Self {
        match self {
            Self::Pending(q, draft) => Self::AwaitingReconciliation(q, draft, None),
            other => other,
        }
    }

    /// Accepts an event only when both the originating request and its target match.
    pub(crate) fn observe(self, event: &harn_protocol::ThreadEvent) -> Self {
        let Some(query) = self.request() else {
            return self;
        };
        let harn_protocol::EventPayload::UserMessage(user) = &event.payload else {
            return self;
        };
        if let Some(turn_id) = &event.turn_id
            && matches!(&query.target, Target::SendMessage{thread_id} if *thread_id==event.thread_id)
            && user.client_request_id.as_ref() == Some(&query.client_request_id)
        {
            return Self::Confirmed(turn_id.clone(), event.seq);
        }
        self
    }

    /// Ignores stale completions and receipts for unrelated operations.
    pub(crate) fn resolve(self, query: &Query, result: Receipt) -> Self {
        if self.request() != Some(query) {
            return self;
        }
        match (&query.target, result, self) {
            (
                _,
                Receipt::NotCommitted,
                Self::Pending(_, draft) | Self::AwaitingReconciliation(_, draft, _),
            ) => Self::Restore(draft),
            (
                Target::Create { .. },
                Receipt::Created { thread_id },
                Self::Pending(_, draft) | Self::AwaitingReconciliation(_, draft, _),
            ) => Self::Created(thread_id, draft),
            (
                Target::SendMessage { .. },
                Receipt::Launching { turn_id },
                Self::Pending(q, draft) | Self::AwaitingReconciliation(q, draft, _),
            ) => Self::AwaitingReconciliation(q, draft, Some(turn_id)),
            (Target::SendMessage { .. }, Receipt::Persisted { turn_id, event_seq }, _) => {
                Self::Confirmed(turn_id, event_seq)
            }
            (Target::Enqueue { .. }, Receipt::Enqueued { revision }, _) => Self::Enqueued(revision),
            (_, _, unchanged) => unchanged,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::draft::{Draft, DraftBook, DraftKey};

    #[test]
    fn creation_and_delivery_keep_separate_identities_through_reconnect() {
        let workspace_id: harn_protocol::WorkspaceId = "ws".parse().unwrap();
        let mut book = DraftBook::default();
        let key = DraftKey::New(workspace_id.clone());
        let rev = book.edit(
            key.clone(),
            Draft {
                text: "hello".into(),
                ..Default::default()
            },
        );
        let frozen = book.freeze(&key, rev, |_| true).unwrap();
        let thread_id: ThreadId = "thread".parse().unwrap();
        let create = Submission::begin(Target::Create { workspace_id }, frozen).disconnected();
        let original = create.request().unwrap().clone();
        let Submission::Created(thread_id, draft) =
            create.resolve(&original, Receipt::Created { thread_id })
        else {
            panic!("expected recoverable prompt")
        };
        let target = Target::SendMessage {
            thread_id: thread_id.clone(),
        };
        let send = Submission::begin(target.clone(), draft.clone()).disconnected();
        let q = send.request().unwrap().clone();
        assert_ne!(original.client_request_id, q.client_request_id);
        let turn_id: TurnId = "turn".parse().unwrap();
        let mut event = harn_protocol::ThreadEvent {
            thread_id: thread_id.clone(),
            turn_id: Some(turn_id.clone()),
            seq: EventSeq(12),
            payload: harn_protocol::EventPayload::UserMessage(harn_protocol::UserMessageEvent {
                client_request_id: Some(original.client_request_id.clone()),
                text: "hello".into(),
                context: None,
            }),
            created_at_ms: 0,
        };
        let send = send.observe(&event);
        assert_eq!(send.request(), Some(&q));
        if let harn_protocol::EventPayload::UserMessage(msg) = &mut event.payload {
            msg.client_request_id = Some(q.client_request_id.clone());
        }
        let event_first = Submission::Pending(q.clone(), draft.clone()).observe(&event);
        assert!(matches!(
            event_first,
            Submission::Confirmed(_, EventSeq(12))
        ));
        let launching = send.resolve(&original, Receipt::NotCommitted).resolve(
            &q,
            Receipt::Launching {
                turn_id: turn_id.clone(),
            },
        );
        assert!(
            matches!(&launching,Submission::AwaitingReconciliation(_,_,Some(id)) if id==&turn_id)
        );
        let confirmed = launching.resolve(
            &q,
            Receipt::Persisted {
                turn_id: turn_id.clone(),
                event_seq: EventSeq(12),
            },
        );
        assert!(
            matches!(confirmed.resolve(&q,Receipt::NotCommitted),Submission::Confirmed(id,EventSeq(12)) if id==turn_id)
        );
        let retry = Submission::begin(target, draft);
        let q = retry.request().unwrap().clone();
        let Submission::Restore(draft) = retry.resolve(&q, Receipt::NotCommitted) else {
            panic!("fenced input must be recoverable")
        };
        let enqueue = Submission::begin(Target::Enqueue { thread_id, turn_id }, draft);
        let q = enqueue.request().unwrap().clone();
        assert!(matches!(
            enqueue.resolve(&q, Receipt::Enqueued { revision: 2 }),
            Submission::Enqueued(2)
        ));
    }
}
