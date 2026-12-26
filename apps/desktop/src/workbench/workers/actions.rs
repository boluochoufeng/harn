//! Revalidates parent-wide commands and keeps retries tied to the reviewed attempt.

use super::*;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use harn_protocol::{WorkerCancelParams, WorkerStopAllParams, WorkerWakeNowParams};

/// Warns before retrying an attempt the provider may have received.
const WARNING: &str = "Delivery unconfirmed. Retrying may send these results again.";

/// Identifies the exact requested control and any reviewed cancellation scope.
#[derive(Clone)]
pub(super) enum Command {
    /// Cancels one assignment without stopping the parent.
    Cancel(WorkerRunId),
    /// Scopes a wake to a batch or all automatic batches and optionally one retry.
    Wake(Option<WorkerBatchId>, Option<TurnId>),
    /// Pins the reviewed parent and assignment identities.
    Stop(StopAllScope),
}

impl Command {
    fn valid(&self, c: &CatalogState, parent: &Thread) -> bool {
        let batches = c.worker_batches(&parent.id);
        match self {
            Self::Cancel(id) => batches
                .iter()
                .flat_map(|b| &b.runs)
                .any(|r| r.run_id == *id && matches!(r.status, Status::Running)),
            Self::Stop(scope) => {
                *scope == StopAllScope::new(parent, batches, c.queue(&parent.id))
                    && batches
                        .iter()
                        .flat_map(|b| &b.runs)
                        .any(|r| matches!(r.status, Status::Running))
            }
            Self::Wake(batch, attempt) => {
                let target = batch.as_ref().and_then(|id| c.worker_batch(&parent.id, id));
                if batch.is_some() && target.is_none() {
                    return false;
                }
                let summary = match target {
                    Some(b) => worker::summarize_workers([b]),
                    None => worker::summarize_auto_workers(batches),
                };
                if let Some(turn) = attempt {
                    return summary.can_retry(parent, turn);
                }
                match target {
                    Some(b) => summary.can_wake_batch(parent, b.wake_mode),
                    None => parent.status.is_launchable() && summary.pending_count > 0,
                }
            }
        }
    }
    fn confirmation(&self) -> Option<(&'static str, String, &'static str)> {
        match self {
            Self::Stop(scope) if scope.confirm() => Some((
                "Stop all workers for this parent?",
                scope.description(),
                "Stop all",
            )),
            Self::Wake(batch, Some(turn)) => {
                let target = batch.as_ref().map_or_else(
                    || "All automatic batches".to_owned(),
                    |id| format!("Batch {id}"),
                );
                Some((
                    "Retry worker wake?",
                    format!(
                        "{WARNING}\n{target} · Attempt {turn}\nPending results in this scope may also be delivered."
                    ),
                    "Retry wake",
                ))
            }
            _ => None,
        }
    }
}

impl WorkbenchView {
    fn submit_worker(
        &mut self,
        parent: ThreadId,
        command: Command,
        scope: Scope,
        cx: &mut Context<Self>,
    ) {
        let s = self.daemon.status();
        if !s.synced
            || self.daemon.scope() != scope
            || self.workers.writes.contains_key(&parent)
            || s.navigation.active_thread() != Some(&parent)
        {
            return;
        }
        let Some(c) = s.catalog.as_deref() else {
            return;
        };
        let Some(t) = c.thread(&parent) else { return };
        if !command.valid(c, t) {
            self.workers.errors.insert(
                parent,
                "Worker state changed. Review the latest status before retrying.",
            );
            cx.notify();
            return;
        }
        let affected = c
            .worker_batches(&parent)
            .iter()
            .filter(|b| match &command {
                Command::Cancel(run) => b.runs.iter().any(|r| r.run_id == *run),
                Command::Wake(Some(id), _) => *id == b.batch_id,
                Command::Wake(None, _) => b.wake_mode == WorkerWakeMode::Auto,
                Command::Stop(_) => true,
            })
            .filter(|b| worker::summarize_workers([*b]).total_in_active_count > 0)
            .map(|b| (b.batch_id.clone(), c.batch_gen(&parent, &b.batch_id)))
            .collect::<Vec<_>>();
        let parent_thread_id = parent.clone();
        let Some((op, rx)) = self.daemon.request(Operation::Write, move |h| async move {
            match command {
                Command::Cancel(run_id) => h
                    .worker_cancel(&WorkerCancelParams {
                        parent_thread_id,
                        run_id,
                    })
                    .await
                    .map(|_| ()),
                Command::Wake(batch_id, retry_parent_turn_id) => h
                    .worker_wake_now(&WorkerWakeNowParams {
                        parent_thread_id,
                        batch_id,
                        retry_parent_turn_id,
                    })
                    .await
                    .map(|_| ()),
                Command::Stop(_) => h
                    .worker_stop_all(&WorkerStopAllParams { parent_thread_id })
                    .await
                    .map(|_| ()),
            }
        }) else {
            return;
        };
        self.workers.errors.remove(&parent);
        self.workers.writes.insert(parent.clone(), op);
        self.invalidate_workers(&parent, None, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let success = matches!(rx.await, Ok(Ok(())));
            let _ = this.update(cx, |v, cx| {
                if v.workers.writes.get(&parent) != Some(&op) {
                    return;
                }
                v.workers.writes.remove(&parent);
                v.invalidate_workers(&parent, None, cx);
                cx.notify();
                if v.daemon.scope() != scope || !v.daemon.status().synced {
                    return;
                }
                if !success {
                    let message = "Worker command failed. Check the latest assignment status.";
                    v.workers.errors.insert(parent.clone(), message);
                }
                // A group command may partially succeed. Only the daemon can settle runs.
                for (batch, expected) in affected {
                    let current = v
                        .daemon
                        .status()
                        .catalog
                        .as_ref()
                        .map(|c| c.batch_gen(&parent, &batch));
                    if current == Some(expected) {
                        v.lookup_batch((parent.clone(), batch), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn worker_command(
        &mut self,
        parent: ThreadId,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if w.has_active_dialog(cx)
            || !self.daemon.status().synced
            || self.workers.writes.contains_key(&parent)
        {
            return;
        }
        let scope = self.daemon.scope();
        let Some((title, description, confirm)) = command.confirmation() else {
            self.submit_worker(parent, command, scope, cx);
            return;
        };
        let view = cx.weak_entity();
        let p = HarnPalette::for_appearance(self.appearance);
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let command = command.clone();
            let parent = parent.clone();
            dialog
                .title(title)
                .centered()
                .width(px(480.))
                .entrance(DialogEntrance::None)
                .on_ok(|_, _, _| false)
                .child(
                    div()
                        .id("worker-scope")
                        .test_support()
                        .aria_label(description.clone())
                        .child(description.clone()),
                )
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("worker-dismiss", "Cancel", p)
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            button("worker-confirm", confirm, p)
                                .bg(p.ink_bg)
                                .text_color(p.ink_fg)
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = view.update(cx, |v, cx| {
                                        v.submit_worker(parent.clone(), command.clone(), scope, cx)
                                    });
                                }),
                        ),
                )
        });
    }

    /// Shares parent-level write exclusion across the card and status bar.
    pub(super) fn worker_button(
        &self,
        parent: &Thread,
        id: String,
        label: &'static str,
        command: Command,
        p: HarnPalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let s = self.daemon.status();
        let enabled = s.synced
            && !self.workers.writes.contains_key(&parent.id)
            && s.catalog.as_ref().is_some_and(|c| command.valid(c, parent));
        let owner = parent.id.clone();
        button(id, label, p)
            .when(!enabled, |el| el.opacity(0.45))
            .when(enabled, |el| {
                el.on_click(cx.listener(move |v, _, w, cx| {
                    v.worker_command(owner.clone(), command.clone(), w, cx)
                }))
            })
            .into_any_element()
    }

    /// Renders single-row batch or automatic worker action buttons.
    pub(super) fn worker_actions(
        &self,
        parent: &Thread,
        batch: Option<&WorkerBatchSummary>,
        summary: &worker::Progress,
        p: HarnPalette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let id = batch.map(|b| b.batch_id.clone());
        let prefix = id
            .as_ref()
            .map_or_else(|| "auto".to_owned(), |id| format!("batch-{id}"));
        let mut controls = h_flex().flex_wrap().items_center().gap_1();
        let mut any = false;
        if summary.pending_count > 0
            && batch.is_none_or(|b| summary.can_wake_batch(parent, b.wake_mode))
        {
            controls = controls.child(self.worker_button(
                parent,
                format!("{prefix}-wake"),
                if batch.is_some() {
                    "Wake batch"
                } else {
                    "Wake now"
                },
                Command::Wake(id.clone(), None),
                p,
                cx,
            ));
            any = true;
        }
        if summary.running_count > 0
            && let Some(c) = self.daemon.status().catalog.as_ref()
        {
            let scope =
                StopAllScope::new(parent, c.worker_batches(&parent.id), c.queue(&parent.id));
            controls = controls.child(self.worker_button(
                parent,
                format!("{prefix}-stop"),
                "Stop all parent workers",
                Command::Stop(scope),
                p,
                cx,
            ));
            any = true;
        }
        any.then(|| controls.into_any_element())
    }

    /// Renders a full-width warning and separate confirmed action for each uncertain delivery attempt.
    pub(super) fn worker_retry_strip(
        &self,
        parent: &Thread,
        batch: Option<&WorkerBatchSummary>,
        summary: &worker::Progress,
        p: HarnPalette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if summary.uncertain_turns.is_empty() {
            return None;
        }
        let id = batch.map(|b| b.batch_id.clone());
        let prefix = id
            .as_ref()
            .map_or_else(|| "auto".to_owned(), |id| format!("batch-{id}"));
        let mut panel = v_flex().w_full().gap_1().child(
            div()
                .text_size(px(12.))
                .text_color(p.decision_fg)
                .child(WARNING),
        );
        for turn in &summary.uncertain_turns {
            panel = panel.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(p.fg_muted)
                            .child(format!("Attempt {turn}")),
                    )
                    .child(self.worker_button(
                        parent,
                        format!("{prefix}-retry-{turn}"),
                        "Retry wake",
                        Command::Wake(id.clone(), Some(turn.clone())),
                        p,
                        cx,
                    )),
            );
        }
        Some(panel.into_any_element())
    }

    /// Places automatic worker progress below the reader only when the activity slot is free.
    pub(in crate::workbench) fn worker_footer(
        &self,
        p: HarnPalette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let s = self.daemon.status();
        let c = s.catalog.as_ref()?;
        let id = s.navigation.active_thread()?;
        let t = c.thread(id)?;
        let summary = worker::summarize_auto_workers(c.worker_batches(id));
        let label = summary.label(t).filter(|_| !self.has_questions());
        let error = if self.workers.unavailable.as_ref() == Some(id) {
            Some("Target turn is no longer available")
        } else {
            self.workers.errors.get(id).copied()
        };
        if label.is_none() && error.is_none() {
            return None;
        }
        let mut content = v_flex()
            .w_full()
            .max_w(px(760.))
            .gap_1()
            .rounded(px(12.))
            .border_1()
            .border_color(p.border)
            .px_3()
            .py_1p5()
            .text_size(px(12.))
            .text_color(p.fg_2);
        if let Some(message) = error {
            let id = id.clone();
            content = content.child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("worker-error")
                            .test_support()
                            .aria_label(message)
                            .flex_1()
                            .text_color(p.error_fg)
                            .child(message),
                    )
                    .child(
                        button("worker-dismiss-error", "Dismiss", p).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.workers.errors.remove(&id);
                                v.workers.unavailable = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        if let Some(label) = label {
            let strip = h_flex()
                .id("worker-status")
                .test_support()
                .aria_label(label.clone())
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(summary.running_count > 0, |row| {
                    row.child(render_spinning_icon(
                        LucideIcon::LoaderCircle,
                        px(13.),
                        p.running,
                    ))
                })
                .child(div().flex_1().min_w(px(170.)).font_medium().child(label))
                .children(self.worker_actions(t, None, &summary, p, cx));
            content = content
                .child(strip)
                .children(self.worker_retry_strip(t, None, &summary, p, cx));
        }
        Some(
            v_flex()
                .id("worker-footer")
                .w_full()
                .max_h(px(140.))
                .overflow_y_scroll()
                .items_center()
                .px(px(28.))
                .py_1()
                .child(content.flex_shrink_0())
                .into_any_element(),
        )
    }
}
