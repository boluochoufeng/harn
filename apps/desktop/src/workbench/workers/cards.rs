//! Renders immutable assignments, live outcomes and historical deliveries in virtual rows.

use super::{actions::Command, *};
use gpui_kit::base::StyledExt as _;
use harn_protocol::{
    WorkerBriefEvent, WorkerCancelReason, WorkerChangeReport, WorkerDeliveryState,
    WorkerDispatchedEvent, WorkerOutcomeKind, WorkerResultSummary, WorkerRunOutcome,
    WorkerRunWorkspace, WorkerWakeEvent, WorkerWriteAccess,
};

/// Shares the exact row identity across all controls in one worker event.
pub(super) struct Card<'a> {
    /// Identifies the thread whose history contains the event.
    pub(super) owner: &'a Thread,
    /// Resolves surviving links and current batch status.
    pub(super) catalog: &'a CatalogState,
    /// Supplies window-specific colors.
    pub(super) p: HarnPalette,
    /// Resolves persistent and temporary disclosure state.
    pub(super) reader: &'a LiveReader,
    /// Identifies the virtual row for measurement.
    pub(super) turn: &'a TurnKey,
    /// Records the catalog entries read by this row.
    pub(super) dependencies: &'a mut Dependencies,
}

fn badge(text: impl Into<SharedString>, p: HarnPalette) -> gpui_kit::Div {
    div()
        .px_1p5()
        .py(px(2.))
        .rounded(px(6.))
        .bg(p.elevated)
        .text_size(px(11.))
        .text_color(p.fg_2)
        .child(text.into())
}

fn branch(workspace: &WorkerRunWorkspace, p: HarnPalette) -> Option<gpui_kit::Div> {
    match workspace {
        WorkerRunWorkspace::Isolated {
            branch_or_change, ..
        } => Some(badge(branch_or_change.clone(), p)),
        _ => None,
    }
}
fn access(mode: WorkerWriteAccess, p: HarnPalette) -> gpui_kit::Div {
    badge(
        match mode {
            WorkerWriteAccess::ReadOnly => "Read-only",
            WorkerWriteAccess::ReadWrite => "Isolated write",
            _ => "Unknown access",
        },
        p,
    )
}
fn changes(report: &WorkerChangeReport, p: HarnPalette) -> Option<AnyElement> {
    let label = match report {
        WorkerChangeReport::Unavailable { .. } => "Changes unavailable".into(),
        WorkerChangeReport::Summary(s) => format!(
            "{} files (+{} / -{}){}",
            s.total_files,
            s.total_additions,
            s.total_deletions,
            if s.is_truncated { " · Truncated" } else { "" }
        ),
        _ => return None,
    };
    Some(
        div()
            .id("worker-changes")
            .test_support()
            .aria_label(label.clone())
            .text_color(p.fg_muted)
            .text_size(px(12.))
            .child(label)
            .into_any_element(),
    )
}
fn shell(p: HarnPalette) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(p.border)
        .text_color(p.fg_2)
        .text_size(px(13.))
}

enum Link {
    Approval,
    Worker,
    Parent,
    Delivery(String),
}

impl Card<'_> {
    fn toggle(
        &self,
        key: DisclosureKey,
        id: String,
        label: String,
        cx: &Context<WorkbenchView>,
    ) -> AnyElement {
        let opened = self.reader.open(self.turn, &key, false);
        let turn = self.turn.clone();
        let owner = self.owner.id.clone();
        button(
            id,
            format!("{} {label}", if opened { "⌄" } else { "›" }),
            self.p,
        )
        .on_click(cx.listener(move |v, _, _, cx| {
            if v.daemon.status().navigation.active_thread() == Some(&owner)
                && let Some(reader) = v.reader_mut()
            {
                reader.toggle(turn.clone(), key.clone(), !opened, cx);
                cx.notify();
            }
        }))
        .into_any_element()
    }

    fn link(
        &self,
        id: String,
        caption: Link,
        target: Option<(&Thread, Option<TurnId>)>,
        cx: &Context<WorkbenchView>,
    ) -> AnyElement {
        let owner = self.owner.id.clone();
        let (label, highlight) = match caption {
            Link::Approval => ("Needs approval → Open worker".to_owned(), true),
            Link::Worker => ("Open worker".to_owned(), false),
            Link::Parent => ("Back to parent".to_owned(), false),
            Link::Delivery(title) => (title, false),
        };
        let el = button(id, label, self.p).when(highlight, |el| {
            el.bg(self.p.elevated).text_color(self.p.decision_fg)
        });
        if let Some((child, turn)) = target {
            let target = child.id.clone();
            el.on_click(
                cx.listener(move |v, _, w, cx| v.open_worker(&owner, &target, turn.clone(), w, cx)),
            )
            .into_any_element()
        } else {
            el.opacity(0.45).into_any_element()
        }
    }

    /// Preserves the dispatch summary during a missing, failed or stale status lookup.
    pub(super) fn batch(
        &mut self,
        event: &WorkerDispatchedEvent,
        batch: Option<&WorkerBatchSummary>,
        v: &WorkbenchView,
        cx: &Context<WorkbenchView>,
    ) -> AnyElement {
        let p = self.p;
        let id = &event.batch_id;
        let key = (self.owner.id.clone(), id.clone());
        let progress = worker::summarize_workers(batch);
        let failed = matches!(v.workers.lookups.get(&key), Some(Lookup::Failed(_)));
        let title = if event.wake_mode == WorkerWakeMode::Manual {
            "Manual workers"
        } else {
            "Workers"
        };
        let state = if failed {
            "Status unavailable".into()
        } else if batch.is_none() {
            if v.daemon.status().synced {
                "Loading…".into()
            } else {
                "Status unavailable".into()
            }
        } else if progress.running_count > 0 {
            format!(
                "{}/{} settled",
                event.runs.len().saturating_sub(progress.running_count),
                event.runs.len()
            )
        } else if !progress.uncertain_turns.is_empty() {
            "Needs retry".into()
        } else if progress.pending_count > 0 {
            "Waiting to wake".into()
        } else {
            "Done".into()
        };
        let mut header = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(div().text_color(p.fg).font_medium().child(title))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.fg_muted)
                    .child(state.clone()),
            );
        if failed && v.daemon.status().synced {
            header = header.child(button(format!("worker-reload-{id}"), "Retry", p).on_click(
                cx.listener(move |v, _, _, cx| {
                    v.lookup_batch(key.clone(), cx);
                    v.invalidate_workers(&key.0, Some(&key.1), cx);
                    cx.notify();
                }),
            ));
        }
        if let Some(batch) = batch
            && progress.total_in_active_count > 0
            && let Some(actions) = v.worker_actions(self.owner, Some(batch), &progress, p, cx)
        {
            header = header.child(div().flex_1().min_w_0()).child(actions);
        }
        let mut card = shell(p)
            .id(SharedString::from(format!("worker-batch-{id}")))
            .test_support()
            .aria_label(format!("{title} · {state}"))
            .child(header);
        if let Some(batch) = batch
            && let Some(retry) = v.worker_retry_strip(self.owner, Some(batch), &progress, p, cx)
        {
            card = card.child(div().w_full().px_3().pb_2().child(retry));
        }
        for run in &event.runs {
            let live = batch.and_then(|b| b.runs.iter().find(|r| r.run_id == run.run_id));
            let child = live
                .map_or(Some(&run.worker_thread_id), |r| r.worker_thread_id.as_ref())
                .and_then(|id| self.dependencies.link(self.catalog, id));
            let workspace = live.map_or(&run.workspace, |r| &r.workspace);
            let running = live.is_some_and(|r| matches!(r.status, Status::Running));
            let approval = running
                && child.is_some_and(|t| matches!(t.status, ThreadStatus::NeedsDecision { .. }));
            let mut line = h_flex()
                .flex_wrap()
                .gap_1p5()
                .child(
                    div()
                        .font_medium()
                        .text_color(p.fg)
                        .child(run.provider.label.clone()),
                )
                .child(badge(
                    harn_protocol::driver_descriptor(run.provider.driver_kind).display_name,
                    p,
                ))
                .child(access(run.write_access, p))
                .children(branch(workspace, p))
                .child(div().flex_1().min_w_0())
                .when(running && !approval, |el| {
                    el.child(
                        h_flex()
                            .gap_1()
                            .text_color(p.running)
                            .text_size(px(12.))
                            .child(render_spinning_icon(
                                LucideIcon::LoaderCircle,
                                px(12.),
                                p.running,
                            ))
                            .child("Running"),
                    )
                })
                .child(self.link(
                    format!("worker-open-{}", run.run_id),
                    if approval {
                        Link::Approval
                    } else {
                        Link::Worker
                    },
                    child.map(|t| (t, Some(run.child_turn_id.clone()))),
                    cx,
                ));
            if running {
                line = line.child(v.worker_button(
                    self.owner,
                    format!("worker-cancel-{}", run.run_id),
                    "Cancel",
                    Command::Cancel(run.run_id.clone()),
                    p,
                    cx,
                ));
            }
            let mut row = v_flex()
                .id(SharedString::from(format!("worker-run-{}", run.run_id)))
                .test_support()
                .aria_label(run.brief_preview.clone())
                .w_full()
                .px_3()
                .py_2()
                .gap_1()
                .border_t_1()
                .border_color(p.border)
                .child(line)
                .child(
                    div()
                        .text_color(p.fg_muted)
                        .child(run.brief_preview.clone()),
                );
            if let Some(Status::Settled {
                outcome, delivery, ..
            }) = live.map(|r| &r.status)
            {
                let label = match delivery {
                    WorkerDeliveryState::Pending => "Pending delivery",
                    WorkerDeliveryState::Claimed { .. } => "Delivering",
                    WorkerDeliveryState::Submitted { .. } => "Delivered",
                    WorkerDeliveryState::UncertainDelivery { .. } => "Delivery unconfirmed",
                    _ => "Unknown delivery",
                };
                row = row
                    .child(self.result(&run.run_id, outcome, cx))
                    .child(div().text_color(p.fg_muted).text_size(px(11.)).child(label));
            }
            card = card.child(row);
        }
        card.into_any_element()
    }

    fn result(
        &self,
        id: &WorkerRunId,
        outcome: &WorkerRunOutcome,
        cx: &Context<WorkbenchView>,
    ) -> AnyElement {
        let p = self.p;
        let mut panel = v_flex().gap_1();
        let (text, color) = match outcome {
            WorkerRunOutcome::Failed { code, message } => {
                (format!("Failed · {message} ({code})"), p.error_fg)
            }
            WorkerRunOutcome::Cancelled { reason } => {
                let reason = match reason {
                    WorkerCancelReason::UserStopAll => "Stopped by user",
                    WorkerCancelReason::WorkerCancel => "Worker cancelled",
                    WorkerCancelReason::WorkspaceRemoved => "Workspace removed",
                    WorkerCancelReason::ParentRemoved => "Parent removed",
                    _ => "Unknown reason",
                };
                (format!("Cancelled · {reason}"), p.fg_muted)
            }
            WorkerRunOutcome::Completed {
                summary,
                changes: report,
                ..
            } => {
                let text = match summary {
                    WorkerResultSummary::Empty => "Completed (no output)".into(),
                    WorkerResultSummary::EmptyAfterDenial { .. } => {
                        "No output · approval denied".into()
                    }
                    WorkerResultSummary::Text { text, truncated } => {
                        let key = DisclosureKey::WorkerAnswer(id.clone());
                        let open = self.reader.open(self.turn, &key, false);
                        let suffix = if *truncated { " · Truncated" } else { "" };
                        let preview = if open {
                            ""
                        } else {
                            text.lines().next().unwrap_or_default()
                        };
                        panel = panel.child(self.toggle(
                            key,
                            format!("worker-answer-{id}"),
                            format!("Completed{suffix}  {preview}"),
                            cx,
                        ));
                        if open {
                            panel =
                                panel.child(format!("{text}{}", if *truncated { "…" } else { "" }));
                        }
                        format!("Completed{suffix}")
                    }
                    _ => "Completed".into(),
                };
                if !matches!(summary, WorkerResultSummary::Text { .. }) {
                    panel = panel.child(
                        div()
                            .text_color(
                                if matches!(summary, WorkerResultSummary::EmptyAfterDenial { .. }) {
                                    p.decision_fg
                                } else {
                                    p.ready
                                },
                            )
                            .child(text.clone()),
                    );
                }
                return panel
                    .id(SharedString::from(format!("worker-outcome-{id}")))
                    .test_support()
                    .aria_label(text)
                    .children(changes(report, p))
                    .into_any_element();
            }
            _ => ("Unknown result".into(), p.fg_muted),
        };
        panel
            .id(SharedString::from(format!("worker-outcome-{id}")))
            .test_support()
            .aria_label(text.clone())
            .text_color(color)
            .child(text)
            .into_any_element()
    }

    /// Resolves the parent link afresh without discarding detached task history.
    pub(super) fn brief(
        &mut self,
        brief: &WorkerBriefEvent,
        cx: &Context<WorkbenchView>,
    ) -> AnyElement {
        let p = self.p;
        let parent = self
            .dependencies
            .link(self.catalog, &brief.parent_thread_id);
        shell(p)
            .id("worker-task")
            .test_support()
            .aria_label(brief.brief.clone())
            .px_3()
            .py_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(div().font_medium().text_color(p.fg).child("Worker task"))
                    .child(access(brief.write_access, p))
                    .children(branch(&brief.workspace, p))
                    .child(div().flex_1())
                    .child(self.link(
                        "worker-parent".into(),
                        Link::Parent,
                        parent.map(|t| (t, None)),
                        cx,
                    )),
            )
            .child(brief.brief.clone())
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(brief.paths.iter().map(|path| badge(path.clone(), p))),
            )
            .into_any_element()
    }

    /// Expands a delivered result group temporarily while Find targets its summary.
    pub(super) fn wake(
        &mut self,
        wake: &WorkerWakeEvent,
        seq: EventSeq,
        cx: &Context<WorkbenchView>,
    ) -> AnyElement {
        let p = self.p;
        let key = DisclosureKey::WorkerWake(seq);
        let n = wake.runs.len();
        let open = self.reader.open(self.turn, &key, false);
        let mut panel = v_flex()
            .border_y_1()
            .border_color(p.border)
            .py_1()
            .text_size(px(12.))
            .text_color(p.fg_2)
            .child(self.toggle(
                key,
                format!("worker-wake-{}", seq.0),
                format!(
                    "{n} worker result{} delivered",
                    if n == 1 { "" } else { "s" }
                ),
                cx,
            ));
        if open {
            for run in &wake.runs {
                let child = run
                    .worker_thread_id
                    .as_ref()
                    .and_then(|id| self.dependencies.link(self.catalog, id));
                let label = match run.outcome_kind {
                    WorkerOutcomeKind::Completed => "Completed",
                    WorkerOutcomeKind::Failed => "Failed",
                    WorkerOutcomeKind::Cancelled => "Cancelled",
                    _ => "Unknown",
                };
                panel = panel.child(
                    v_flex()
                        .id(SharedString::from(format!("delivered-{}", run.run_id)))
                        .test_support()
                        .aria_label(run.summary.clone())
                        .px_2()
                        .py_2()
                        .gap_1()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .child(self.link(
                                    format!("delivered-open-{}", run.run_id),
                                    Link::Delivery(
                                        child.map_or_else(|| "Worker".into(), |t| t.title.clone()),
                                    ),
                                    child.map(|t| (t, Some(run.child_turn_id.clone()))),
                                    cx,
                                ))
                                .child(badge(label, p))
                                .children(branch(&run.workspace, p)),
                        )
                        .child(run.summary.clone())
                        .children(changes(&run.changes, p)),
                );
            }
        }
        panel.into_any_element()
    }
}
