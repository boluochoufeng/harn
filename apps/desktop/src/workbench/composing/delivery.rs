//! Correlates local prompts with durable receipts independently of foreground navigation.

use super::*;
use crate::composer::draft::FrozenDraft;
use crate::daemon::Operation;
use harn_protocol::{
    CancelTarget, ThreadCancelTurnParams, ThreadCreateParams,
    ThreadReconcileRequestParams as Query, ThreadReconcileRequestResult as Receipt,
    ThreadRequestTarget as Target, ThreadSendMessageParams,
};

/// Maximum Unicode scalar values used when deriving a thread title from the opening prompt.
const DERIVED_TITLE_MAX_CHARS: usize = 26;

fn derived_thread_title(draft: &Draft) -> String {
    let trimmed = draft.text.trim();
    if !trimmed.is_empty() {
        let single_line = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        if single_line.chars().count() <= DERIVED_TITLE_MAX_CHARS {
            return single_line;
        }
        let prefix: String = single_line.chars().take(DERIVED_TITLE_MAX_CHARS).collect();
        return format!("{prefix}…");
    }
    draft
        .attachments
        .first()
        .map(|a| crate::conversation::attachment_meta(a).label.to_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "New session".into())
}

#[derive(Default, PartialEq)]
enum Verification {
    #[default]
    Idle,
    InFlight,
    Failed,
    Persisted(harn_protocol::EventSeq),
    Waiting(Option<TurnId>),
}

/// Tracks a single unresolved write across navigation and socket changes.
pub(super) struct Delivery {
    observed_revision: Option<u64>,
    state: Submission,
    session: SessionGen,
    verification: Verification,
    effort: Option<String>,
}

impl Delivery {
    fn observed(&mut self, timeline: &ThreadTimeline) -> bool {
        let revision = timeline.revisions().0;
        if self.observed_revision.replace(revision) == Some(revision) {
            return false;
        }
        let Some(q) = self.state.request() else {
            return false;
        };
        let Some(event) = timeline.recent().find(|e| {
            matches!(&e.payload, EventPayload::UserMessage(m)
                if m.client_request_id.as_ref() == Some(&q.client_request_id))
        }) else {
            return false;
        };
        self.state = std::mem::take(&mut self.state).observe(event);
        matches!(self.state, Submission::Confirmed(..))
    }

    /// Keeps queued drafts out of the canonical conversation tail.
    pub(super) fn enqueuing(&self) -> bool {
        self.state
            .request()
            .is_some_and(|q| matches!(q.target, Target::Enqueue { .. }))
    }

    /// Borrows the exact draft frozen at submission.
    pub(super) fn draft(&self) -> Option<&Draft> {
        match &self.state {
            Submission::Pending(_, d) | Submission::AwaitingReconciliation(_, d, _) => {
                Some(&d.draft)
            }
            _ => None,
        }
    }

    /// Exposes a manual retry only after verification failed.
    pub(super) fn failed(&self) -> bool {
        self.verification == Verification::Failed
    }
    /// Reopens verification without repeating the write.
    pub(super) fn retry(&mut self) {
        self.verification = Verification::Idle;
    }
}

impl WorkbenchView {
    /// Derives the same permitted action for keyboard and pointer submission.
    pub(super) fn submit_mode(&self) -> SubmitMode {
        let e = self.editor();
        let s = self.daemon.status();
        let Some(key) = e.active.as_ref() else {
            return SubmitMode::Disabled;
        };
        if !s.synced || Some(key) != self.destination().as_ref() {
            return SubmitMode::Disabled;
        }
        let writable = !e.pending.contains_key(key) && e.paste.is_none();
        if let DraftKey::Thread(id) = key {
            let Some(c) = s.catalog.as_ref() else {
                return SubmitMode::Disabled;
            };
            let Some(thread) = c.thread(id) else {
                return SubmitMode::Disabled;
            };
            if let Some(turn) = thread.status.active_turn_id() {
                if e.stopping.contains(&(id.clone(), turn.clone())) {
                    return SubmitMode::Disabled;
                }
                if writable
                    && matches!(thread.status, harn_protocol::ThreadStatus::Running { .. })
                    && !self.queue_busy(id)
                {
                    let q = c.queue(id);
                    return SubmitMode::Queue {
                        thread: id.clone(),
                        turn: turn.clone(),
                        revision: q.map_or(0, |q| q.revision),
                        paused: q.is_some_and(|q| q.paused),
                    };
                }
                return SubmitMode::Stop(id.clone(), turn.clone());
            }
            if !thread.status.is_launchable() {
                return SubmitMode::Disabled;
            }
        }
        if writable
            && e.config.enabled
            && e.config
                .account
                .as_ref()
                .is_some_and(|id| s.catalog.as_ref().is_some_and(|c| c.provider(id).is_some()))
        {
            SubmitMode::Send
        } else {
            SubmitMode::Disabled
        }
    }

    /// Freezes one eligible draft and dispatches its first write.
    pub(super) fn submit_live(
        &mut self,
        trigger: SubmitTrigger,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.destination() else {
            return;
        };
        let mode = self.submit_mode();
        let e = self.editor();
        if !matches!(mode, SubmitMode::Queue { .. } | SubmitMode::Send)
            || e.paste.is_some()
            || e.selector.is_some()
            || e.mention.is_some()
            || crate::ui::composing(w, cx)
        {
            return;
        }
        let Some((revision, draft)) = e.book.get(&key) else {
            return;
        };
        if draft
            .text
            .split_whitespace()
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("/handoff"))
        {
            self.editor_mut()
                .notices
                .insert(key, "Hand Off is not available yet".into());
            cx.notify();
            return;
        }
        if e.view.input.read(cx).value() != draft.text {
            return;
        }
        let revision = *revision;
        let effort = if matches!(mode, SubmitMode::Queue { .. }) {
            e.config.effective.clone()
        } else {
            e.config.direct.clone()
        };
        let account = e.config.account.clone();
        let permission = e.config.permission.clone();
        let model = e.config.model.clone();
        let keep = e
            .config
            .turn_scoped_effort
            .then(|| draft.effort.clone())
            .flatten();
        let e = self.editor_mut();
        let Some(frozen) = e
            .book
            .freeze(&key, revision, |prompt| e.view.allows(trigger, prompt, cx))
        else {
            return;
        };
        debug_assert_eq!(frozen.revision, revision);
        e.load(w, cx);
        e.view.guard.record_submission(trigger, &frozen.prompt.text);
        e.follow_created = None;
        e.notices.remove(&key);
        match &key {
            DraftKey::New(ws) => {
                let title = derived_thread_title(&frozen.draft);
                let state = Submission::begin(
                    Target::Create {
                        workspace_id: ws.clone(),
                    },
                    frozen,
                );
                let q = state
                    .request()
                    .expect("new submission has a request")
                    .clone();
                let params = ThreadCreateParams {
                    workspace_id: ws.clone(),
                    client_request_id: Some(q.client_request_id.clone()),
                    provider_instance_id: account.expect("enabled creation has a provider"),
                    model_id: model,
                    permission_mode: permission,
                    title: Some(title),
                };
                let session = self.daemon.status().session;
                self.editor_mut().pending.insert(
                    key.clone(),
                    Delivery {
                        state,
                        session,
                        observed_revision: None,
                        verification: Verification::Idle,
                        effort,
                    },
                );
                let rx = self
                    .daemon
                    .request(Operation::Write, move |h| async move {
                        h.thread_create(&params).await
                    })
                    .map(|(_, rx)| rx);
                cx.spawn(async move |this, cx| {
                    let result = match rx {
                        Some(rx) => rx.await.ok(),
                        None => None,
                    };
                    let _ = this.update(cx, |v, cx| {
                        if !v.owns(&key, &q, session) {
                            return;
                        }
                        match result {
                            Some(Ok(created))
                                if v.daemon.status().synced
                                    && v.editor().pending.get(&key).is_some_and(|d| {
                                        matches!(d.state, Submission::Pending(..))
                                    }) =>
                            {
                                let id = created.thread.id.clone();
                                v.daemon.include_created(created.thread);
                                v.settle(key, q, Receipt::Created { thread_id: id }, true, cx);
                            }
                            other => v.uncertain(
                                &key,
                                other.and_then(Result::err).map(|e| e.to_string()),
                            ),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DraftKey::Thread(id) => {
                if let Some(level) = keep {
                    self.editor_mut()
                        .book
                        .update(key.clone(), |d| d.effort = Some(level));
                }
                if let SubmitMode::Queue { turn, revision, .. } = mode {
                    self.enqueue(id.clone(), turn, revision, frozen, effort, cx);
                } else {
                    self.send(id.clone(), frozen, effort, cx);
                }
            }
        }
        self.focus_composer(w, cx);
        cx.notify();
    }

    fn enqueue(
        &mut self,
        id: ThreadId,
        turn: TurnId,
        revision: u64,
        draft: FrozenDraft,
        effort: Option<String>,
        cx: &mut Context<Self>,
    ) {
        use harn_protocol::{QueueAction, QueuedMessage, ThreadQueueParams};
        let state = Submission::begin(
            Target::Enqueue {
                thread_id: id.clone(),
                turn_id: turn.clone(),
            },
            draft,
        );
        let Submission::Pending(q, d) = &state else {
            unreachable!("a fresh enqueue owns its draft")
        };
        let q = q.clone();
        let params = ThreadQueueParams {
            thread_id: id.clone(),
            revision,
            action: QueueAction::Enqueue {
                turn_id: turn,
                client_request_id: Some(q.client_request_id.clone()),
                message: QueuedMessage {
                    text: d.prompt.text.clone(),
                    context: d.prompt.context.clone(),
                    reasoning_effort: effort,
                },
            },
        };
        let key = DraftKey::Thread(id.clone());
        let session = self.daemon.status().session;
        self.editor_mut().pending.insert(
            key.clone(),
            Delivery {
                state,
                session,
                observed_revision: None,
                verification: Verification::Idle,
                effort: None,
            },
        );
        let Some((_, rx)) = self.daemon.request(Operation::Write, move |h| async move {
            h.thread_queue(&params).await
        }) else {
            self.uncertain(&key, None);
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                if !v.owns(&key, &q, session) {
                    return;
                }
                match result {
                    Ok(Ok(queue)) => {
                        let revision = queue.revision;
                        v.daemon.merge_queue(id, queue);
                        v.settle(key, q, Receipt::Enqueued { revision }, true, cx);
                    }
                    Ok(Err(e))
                        if e.rpc_error().is_some_and(|e| {
                            e.code == harn_protocol::RPC_CODE_INVALID_STATE_TRANSITION
                        }) =>
                    {
                        v.settle(key.clone(), q, Receipt::NotCommitted, true, cx);
                        v.editor_mut().notices.insert(
                            key,
                            "Queue changed. Review your draft before retrying.".into(),
                        );
                        v.refresh_queue(id, cx);
                    }
                    _ => v.uncertain(&key, None),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn send(
        &mut self,
        thread_id: ThreadId,
        draft: FrozenDraft,
        effort: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let key = DraftKey::Thread(thread_id.clone());
        let state = Submission::begin(
            Target::SendMessage {
                thread_id: thread_id.clone(),
            },
            draft,
        );
        let Submission::Pending(q, frozen) = &state else {
            unreachable!("new submission has a frozen prompt")
        };
        let q = q.clone();
        let params = ThreadSendMessageParams {
            thread_id,
            client_request_id: Some(q.client_request_id.clone()),
            text: frozen.prompt.text.clone(),
            context: frozen.prompt.context.clone(),
            reasoning_effort: effort,
        };
        let session = self.daemon.status().session;
        self.editor_mut().pending.insert(
            key.clone(),
            Delivery {
                state,
                session,
                observed_revision: None,
                verification: Verification::Idle,
                effort: None,
            },
        );
        let rx = self
            .daemon
            .request(Operation::Write, move |h| async move {
                h.thread_send_message(&params).await
            })
            .map(|(_, rx)| rx);
        cx.spawn(async move |this, cx| {
            let result = match rx {
                Some(rx) => rx.await.ok(),
                None => None,
            };
            let _ = this.update(cx, |v, cx| {
                if !v.owns(&key, &q, session) {
                    return;
                }
                match result {
                    Some(Ok(sent)) => v.settle(
                        key,
                        q,
                        Receipt::Persisted {
                            turn_id: sent.turn_id,
                            event_seq: sent.event_seq,
                        },
                        true,
                        cx,
                    ),
                    other => v.uncertain(&key, other.and_then(Result::err).map(|e| e.to_string())),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn owns(&self, key: &DraftKey, q: &Query, session: SessionGen) -> bool {
        self.daemon.status().session == session
            && self
                .editor()
                .pending
                .get(key)
                .is_some_and(|d| d.session == session && d.state.request() == Some(q))
    }

    fn uncertain(&mut self, key: &DraftKey, error: Option<String>) {
        let e = self.editor_mut();
        if let Some(write) = e.pending.get_mut(key) {
            write.state = std::mem::take(&mut write.state).disconnected();
            if let Some(error) = error {
                e.notices.insert(key.clone(), error);
            }
        }
    }

    fn restore_prompt(&mut self, key: DraftKey, draft: FrozenDraft) {
        let e = self.editor_mut();
        if let Some(old) = e.book.restore(key.clone(), draft) {
            e.recovered.insert(key, old);
        } else if e.active.as_ref() == Some(&key) {
            e.active = None;
        }
    }

    fn settle(
        &mut self,
        key: DraftKey,
        query: Query,
        result: Receipt,
        direct: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(mut delivery) = self.editor_mut().pending.remove(&key) else {
            return;
        };
        // A reply can precede both the push and its history page. Keep the same
        // visual slot until the timeline observes the event or verifies its range.
        if let Receipt::Persisted { event_seq, .. } = &result
            && matches!(key, DraftKey::Thread(_))
        {
            delivery.verification = Verification::Persisted(*event_seq);
            self.editor_mut().pending.insert(key, delivery);
            return;
        }
        delivery.verification = Verification::Idle;
        delivery.state = delivery.state.resolve(&query, result);
        match delivery.state {
            Submission::Restore(draft) => self.restore_prompt(key, draft),
            Submission::Created(id, draft) => {
                let selected = self.destination().as_ref() == Some(&key);
                self.editor_mut().notices.remove(&key);
                if selected {
                    self.daemon.select_thread(&id, cx);
                    if self.daemon.status().navigation.active_thread() != Some(&id) {
                        // A receipt can win the race against the catalog push on another socket.
                        let editor = self.editor_mut();
                        editor.follow_created = Some(id.clone());
                        editor
                            .notices
                            .insert(key, "Thread created · Waiting for catalog".into());
                    }
                }
                let dest = DraftKey::Thread(id.clone());
                if direct
                    && !self.editor().pending.contains_key(&dest)
                    && self
                        .daemon
                        .status()
                        .catalog
                        .as_ref()
                        .and_then(|c| c.thread(&id))
                        .is_some_and(|t| t.status.is_launchable())
                {
                    if self
                        .daemon
                        .status()
                        .catalog
                        .as_ref()
                        .and_then(|c| {
                            c.thread(&id)
                                .and_then(|t| c.provider(&t.provider_instance_id))
                        })
                        .is_some_and(|p| {
                            harn_protocol::driver_descriptor(p.driver_kind).effort_scope
                                == harn_protocol::ReasoningEffortScope::Turn
                        })
                        && self.editor().book.get(&dest).is_none()
                        && draft.draft.effort.is_some()
                    {
                        self.editor_mut()
                            .book
                            .update(dest, |d| d.effort = draft.draft.effort.clone());
                    }
                    self.send(id, draft, delivery.effort, cx);
                } else {
                    self.restore_prompt(dest.clone(), draft);
                    self.editor_mut()
                        .notices
                        .insert(dest, "Thread created · Review and send your draft".into());
                }
            }
            Submission::Enqueued(revision) => {
                self.editor_mut().notices.remove(&key);
                if !direct
                    && let DraftKey::Thread(id) = key
                    && self
                        .daemon
                        .status()
                        .catalog
                        .as_ref()
                        .and_then(|c| c.queue(&id))
                        .is_none_or(|q| q.revision < revision)
                {
                    self.refresh_queue(id, cx);
                }
                tracing::debug!(revision, "prompt enqueued");
            }
            Submission::Confirmed(turn_id, event_seq) => {
                tracing::debug!(?turn_id, ?event_seq, "prompt persisted");
                self.editor_mut().notices.remove(&key);
            }
            _ => {
                self.editor_mut().pending.insert(key, delivery);
            }
        }
    }

    /// Matches pushes before scheduling verification behind the history barrier.
    pub(super) fn sync_delivery(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.editor().follow_created.clone()
            && let Some(key) = self.destination()
            && self.editor().active.as_ref() == Some(&key)
            && self.daemon.status().synced
            && self
                .daemon
                .status()
                .catalog
                .as_ref()
                .is_some_and(|c| c.thread(&id).is_some())
        {
            self.editor_mut().notices.remove(&key);
            self.daemon.select_thread(&id, cx);
        }
        let state = self.daemon.status();
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            return;
        };
        let mut checks = Vec::new();
        let mut pages = Vec::new();
        editor.pending.retain(|key, delivery| {
            if delivery.session != state.session || !state.synced {
                delivery.session = state.session;
                delivery.observed_revision = None;
                if !matches!(delivery.verification, Verification::Persisted(_)) {
                    delivery.verification = Verification::Idle;
                    delivery.state = std::mem::take(&mut delivery.state).disconnected();
                    if let Submission::AwaitingReconciliation(_, _, launching) = &mut delivery.state
                    {
                        *launching = None;
                    }
                }
            }
            if let DraftKey::Thread(id) = key {
                let timeline = state.timeline.get(id);
                if timeline.is_some_and(|t| delivery.observed(t)) {
                    editor.notices.remove(key);
                    return false;
                }
                if !state.synced
                    || state.is_recovering(id)
                    || state.history_error(id).is_some()
                    || (state.navigation.active_thread() == Some(id) && state.page_mode().is_some())
                {
                    return true;
                }
                if let Verification::Persisted(seq) = delivery.verification {
                    if matches!(timeline.map(ThreadTimeline::coverage),
                        Some(crate::timeline::HistoryCoverage::Loaded { confirmed_through, .. })
                            if confirmed_through >= seq)
                    {
                        editor.notices.remove(key);
                        return false;
                    }
                    pages.push((id.clone(), seq));
                    return true;
                }
            }
            let Submission::AwaitingReconciliation(q, _, launching) = &delivery.state else {
                return true;
            };
            if !state.synced
                || matches!(
                    delivery.verification,
                    Verification::InFlight | Verification::Failed
                )
            {
                return true;
            }
            if let (DraftKey::Thread(id), Some(turn)) = (key, launching) {
                let active = state
                    .catalog
                    .as_ref()
                    .and_then(|c| c.thread(id))
                    .and_then(|t| t.status.active_turn_id());
                if active == Some(turn) {
                    delivery.verification = Verification::Waiting(active.cloned());
                    return true;
                }
                if matches!(&delivery.verification, Verification::Waiting(previous)
                    if previous.as_ref() == active)
                {
                    return true;
                }
            }
            delivery.verification = Verification::InFlight;
            checks.push((key.clone(), q.clone(), state.session));
            true
        });
        for (id, seq) in pages {
            self.daemon.align_receipt(&id, seq, cx);
        }
        for (key, q, session) in checks {
            let params = q.clone();
            let observed = match &key {
                DraftKey::Thread(id) => self
                    .daemon
                    .status()
                    .catalog
                    .as_ref()
                    .and_then(|c| c.thread(id))
                    .and_then(|t| t.status.active_turn_id())
                    .cloned(),
                _ => None,
            };
            let Some((_, rx)) = self.daemon.request(Operation::Write, move |h| async move {
                h.thread_reconcile_request(&params).await
            }) else {
                continue;
            };
            cx.spawn(async move |this, cx| {
                let result = rx.await;
                let _ = this.update(cx, |v, cx| {
                    if !v.owns(&key, &q, session) {
                        return;
                    }
                    match result {
                        Ok(Ok(receipt)) => {
                            let waiting = matches!(receipt, Receipt::Launching { .. });
                            v.settle(key.clone(), q, receipt, false, cx);
                            if waiting && let Some(write) = v.editor_mut().pending.get_mut(&key) {
                                write.verification = Verification::Waiting(observed);
                            }
                        }
                        _ => {
                            if let Some(d) = v.editor_mut().pending.get_mut(&key) {
                                d.verification = Verification::Failed;
                            }
                            v.editor_mut()
                                .notices
                                .insert(key, "Verification interrupted".into());
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Revalidates the captured pair before sending a single targeted Stop.
    pub(in crate::workbench) fn cancel_exact(
        &mut self,
        id: ThreadId,
        turn: TurnId,
        cx: &mut Context<Self>,
    ) {
        let state = self.daemon.status();
        if !state.synced
            || state.navigation.active_thread() != Some(&id)
            || state
                .catalog
                .as_ref()
                .and_then(|c| c.thread(&id))
                .and_then(|t| t.status.active_turn_id())
                != Some(&turn)
        {
            return;
        }
        let pair = (id.clone(), turn.clone());
        if !self.editor_mut().stopping.insert(pair.clone()) {
            return;
        }
        self.editor_mut().escape = None;
        let params = ThreadCancelTurnParams {
            thread_id: id.clone(),
            target: CancelTarget::Turn { turn_id: turn },
        };
        let Some((_, rx)) = self.daemon.request(Operation::Write, move |h| async move {
            h.thread_cancel_turn(&params).await
        }) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                if !matches!(result, Ok(Ok(_))) && v.editor_mut().stopping.remove(&pair) {
                    v.editor_mut().notices.insert(
                        DraftKey::Thread(id),
                        match result {
                            Ok(Err(e)) => e.to_string(),
                            _ => "Stop interrupted".into(),
                        },
                    );
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
