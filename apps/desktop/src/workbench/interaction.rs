//! Mounts one verified decision surface and scopes all callbacks to its request.

mod approval;
mod question;

use super::{StageView, WorkbenchContent, WorkbenchView, composing::button};
use crate::{
    daemon::{DaemonStatusModel, Operation},
    decision::{self, Key},
    timeline::TurnKey,
    ui::HarnPalette,
};
use approval::Approval;
use gpui_kit::component::{
    WindowExt as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, TestSupportExt as _, Window, div, px,
};
use harn_protocol::{
    EventPayload, ThreadAnswerQuestionParams, ThreadEvent, ThreadResolveApprovalParams,
    ThreadStatus,
};
use question::Dock;
use std::{collections::HashMap, sync::Arc};

/// Holds only the active input entities and bounded non-sensitive navigation state.
#[derive(Default)]
pub(super) struct Decisions {
    session: crate::daemon::SessionGen,
    current: Option<Mounted>,
    drafts: decision::QuestionDraftBook,
    writes: HashMap<Key, crate::catalog::DaemonOpId>,
}

struct Mounted {
    key: Key,
    event: Arc<ThreadEvent>,
    surface: Surface,
    failed: bool,
}

enum Surface {
    Approval(Approval),
    Question(Dock),
}

enum Response {
    Approval(ThreadResolveApprovalParams),
    Question(ThreadAnswerQuestionParams),
}

fn selected(s: &DaemonStatusModel) -> Option<(Key, Arc<ThreadEvent>)> {
    if !s.synced {
        return None;
    }
    let id = s.navigation.active_thread()?;
    decision::pending(
        id,
        &s.catalog.as_ref()?.thread(id)?.status,
        s.timeline.get(id)?,
    )
}

fn unresolved(s: &DaemonStatusModel, key: &Key) -> bool {
    if !s.synced {
        return true;
    }
    let Some(thread) = s.catalog.as_ref().and_then(|c| c.thread(&key.thread)) else {
        return false;
    };
    let ThreadStatus::NeedsDecision {
        turn_id,
        approval_id,
    } = &thread.status
    else {
        return false;
    };
    turn_id == &key.turn
        && approval_id == &key.approval
        && s.timeline.get(&thread.id).is_none_or(|timeline| {
            decision::pending(&thread.id, &thread.status, timeline).is_some()
        })
}

impl WorkbenchView {
    fn mounted(&self) -> Option<&Mounted> {
        let WorkbenchContent::Live { decisions, .. } = &self.content else {
            return None;
        };
        decisions.current.as_ref()
    }
    fn mounted_mut(&mut self) -> Option<&mut Mounted> {
        let WorkbenchContent::Live { decisions, .. } = &mut self.content else {
            return None;
        };
        decisions.current.as_mut()
    }
    fn submitting(&self, key: &Key) -> bool {
        matches!(&self.content, WorkbenchContent::Live { decisions, .. } if decisions.writes.contains_key(key))
    }

    /// Replaces the composer only for a matched blocking question.
    pub(super) fn has_questions(&self) -> bool {
        self.mounted()
            .is_some_and(|m| matches!(m.surface, Surface::Question(_)))
    }

    /// Releases secret entities on every owner change, including temporary disconnects.
    pub(super) fn sync_decisions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let review_owns_keys = self.review_owns_keys();
        let WorkbenchContent::Live {
            decisions,
            reader,
            neutral_stage_focus,
            editor,
            ..
        } = &mut self.content
        else {
            return;
        };
        let s = self.daemon.status();
        let selected = if self.stage_view == StageView::Conversation {
            selected(s)
        } else {
            None
        };
        let reconnect = decisions.session != s.session;
        decisions.session = s.session;
        decisions
            .writes
            .retain(|k, _| !reconnect && s.synced && unresolved(s, k));
        decisions.drafts.retain(|k| unresolved(s, k));
        if !reconnect
            && decisions.current.as_ref().map(|m| (&m.key, m.event.seq))
                == selected.as_ref().map(|(k, e)| (k, e.seq))
        {
            if let Some(m) = &mut decisions.current
                && m.failed
                && let (Surface::Question(d), EventPayload::QuestionAsked(q)) =
                    (&mut m.surface, &m.event.payload)
            {
                d.mount(q, w, cx);
            }
            return;
        }
        if let Some(old) = decisions.current.take() {
            reader.invalidate(&TurnKey::Turn(old.key.turn.clone()), cx);
            if let (Surface::Question(mut dock), EventPayload::QuestionAsked(q)) =
                (old.surface, &old.event.payload)
            {
                if dock.focused(w, cx) {
                    w.focus(neutral_stage_focus, cx);
                }
                dock.release_secrets(&q.questions, w, cx);
                if unresolved(s, &old.key) {
                    decisions
                        .drafts
                        .save(old.key, &q.questions, dock.leave(q, cx));
                }
            }
        }
        let Some((key, event)) = selected else { return };
        let surface = match &event.payload {
            EventPayload::ApprovalRequested(_) => Surface::Approval(Approval::default()),
            EventPayload::QuestionAsked(q) => {
                editor.hide_controls();
                if !review_owns_keys
                    && !w.has_active_dialog(cx)
                    && self.modal.is_none()
                    && reader.find_input().is_none()
                    && !editor.editing_active_queue()
                {
                    w.focus(neutral_stage_focus, cx);
                }
                let session = decisions.drafts.take(&key, &q.questions);
                Surface::Question(Dock::new(session, q, w, cx))
            }
            _ => return,
        };
        reader.invalidate(&TurnKey::Turn(key.turn.clone()), cx);
        decisions.current = Some(Mounted {
            key,
            event,
            surface,
            failed: false,
        });
    }

    fn respond(&mut self, key: Key, response: Response, w: &mut Window, cx: &mut Context<Self>) {
        if self.submitting(&key)
            || !selected(self.daemon.status()).is_some_and(|(current, event)| {
                current == key
                    && self.mounted().is_some_and(|m| m.event.seq == event.seq)
                    && matches!(
                        (&response, &event.payload),
                        (Response::Approval(_), EventPayload::ApprovalRequested(_))
                            | (Response::Question(_), EventPayload::QuestionAsked(_))
                    )
            })
        {
            return;
        }
        let Some((op, rx)) = self
            .daemon
            .request(Operation::Write, move |client| async move {
                match response {
                    Response::Approval(params) => {
                        client.thread_resolve_approval(&params).await.map(|r| r.ok)
                    }
                    Response::Question(params) => {
                        client.thread_answer_question(&params).await.map(|r| r.ok)
                    }
                }
            })
        else {
            return;
        };
        if let WorkbenchContent::Live {
            decisions, reader, ..
        } = &mut self.content
        {
            decisions.writes.insert(key.clone(), op);
            if let Some(m) = decisions.current.as_mut() {
                m.failed = false;
                if let (Surface::Question(dock), EventPayload::QuestionAsked(q)) =
                    (&mut m.surface, &m.event.payload)
                {
                    dock.release_secrets(&q.questions, w, cx);
                }
            }
            reader.invalidate(&TurnKey::Turn(key.turn.clone()), cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ok = matches!(rx.await, Ok(Ok(true)));
            let _ = this.update(cx, |v, cx| {
                let WorkbenchContent::Live {
                    decisions, reader, ..
                } = &mut v.content
                else {
                    return;
                };
                // A successful write stays fenced until the projection settles the request.
                if decisions.writes.get(&key) != Some(&op) || ok {
                    return;
                }
                decisions.writes.remove(&key);
                if let Some(m) = decisions.current.as_mut().filter(|m| m.key == key) {
                    m.failed = true;
                    reader.invalidate(&TurnKey::Turn(key.turn.clone()), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
