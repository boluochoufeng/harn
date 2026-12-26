//! Owns the active turn clock independently of the virtual conversation list.

use super::primitives::format_elapsed_sec;
use crate::timeline::{ActiveTurnLiveState, Activity};
use crate::ui::{HarnFonts, HarnPalette, render_spinning_icon};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, h_flex, message_scroller::MessageScrollerState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, div, px,
};
use std::{cell::Cell, rc::Rc, time::Duration};

/// Reserves identical space at the tail and in the dock.
pub(super) const HEIGHT: f32 = 26.;
/// Busy text becomes a quiet progress message after this idle interval.
const QUIET_SECONDS: u64 = 10;
/// Rejects implausible starting intervals caused by mixing provider and host clocks.
const MAX_INITIAL_SECONDS: u64 = 24 * 60 * 60;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusPlacement {
    #[default]
    Hidden,
    Inline,
    Docked,
}
impl StatusPlacement {
    pub(super) fn resolve(active: bool, scrolled: bool, row: Option<usize>) -> Self {
        if !active {
            Self::Hidden
        } else if scrolled || row.is_none() {
            Self::Docked
        } else {
            Self::Inline
        }
    }
}

fn initial_seconds(start: Option<i64>, updated: Option<i64>) -> u64 {
    start
        .zip(updated)
        .and_then(|(start, end)| u64::try_from(end.checked_sub(start)?).ok())
        .map(|millis| millis / 1000)
        .filter(|&seconds| seconds <= MAX_INITIAL_SECONDS)
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivityKind {
    Starting,
    Waiting,
    Thinking,
    Writing,
    Updating,
    Compacting,
    NeedsDecision,
    RunningTools(usize),
}

impl ActivityKind {
    fn from_activity(activity: &Activity<'_>) -> Self {
        match activity {
            Activity::Starting => Self::Starting,
            Activity::Waiting => Self::Waiting,
            Activity::Thinking => Self::Thinking,
            Activity::Writing => Self::Writing,
            Activity::Updating => Self::Updating,
            Activity::Compacting => Self::Compacting,
            Activity::NeedsDecision(_) => Self::NeedsDecision,
            Activity::RunningTools(n) => Self::RunningTools(*n),
        }
    }

    fn base_label(self) -> String {
        match self {
            Self::Starting => "Starting…".to_owned(),
            Self::Waiting => "Waiting for agent".to_owned(),
            Self::Thinking => "Thinking".to_owned(),
            Self::Writing => "Writing response".to_owned(),
            Self::Updating => "Updating you".to_owned(),
            Self::Compacting => "Compacting context".to_owned(),
            Self::NeedsDecision => "Approval needed".to_owned(),
            Self::RunningTools(1) => "Running tool".to_owned(),
            Self::RunningTools(n) => format!("{n} calls open"),
        }
    }

    fn quiet_falls_back_to_waiting(self) -> bool {
        matches!(self, Self::Writing | Self::Updating | Self::Thinking)
    }

    fn is_tool_quiet_candidate(self) -> bool {
        matches!(self, Self::RunningTools(_))
    }
}

#[derive(PartialEq)]
struct Progress {
    id: harn_protocol::TurnId,
    kind: ActivityKind,
    decision: Option<harn_protocol::ApprovalId>,
    plan_progress: Option<(usize, usize)>,
    updated: Option<i64>,
    stream_revision: u64,
    elapsed: u64,
    quiet: u64,
}
impl Progress {
    fn tick(&mut self, seconds: u64) {
        self.elapsed += seconds;
        self.quiet += seconds;
    }

    fn effective_kind(&self) -> ActivityKind {
        if self.quiet >= QUIET_SECONDS && self.kind.quiet_falls_back_to_waiting() {
            ActivityKind::Waiting
        } else {
            self.kind
        }
    }

    fn effective_label(&self) -> String {
        self.effective_kind().base_label()
    }

    fn quiet_note(&self) -> Option<String> {
        if self.decision.is_some() || self.quiet < QUIET_SECONDS {
            return None;
        }
        let formatted = format_elapsed_sec(self.quiet);
        if self.kind.is_tool_quiet_candidate() {
            Some(format!("No output for {formatted}"))
        } else {
            Some(format!("Last update {formatted} ago"))
        }
    }

    fn display(&self) -> String {
        let label = self.effective_label();
        let mut parts = vec![label];
        if let Some(note) = self.quiet_note() {
            parts.push(note);
        }
        if self.decision.is_none() {
            parts.push(format_elapsed_sec(self.elapsed));
        }
        parts.join(" · ")
    }
}

pub(super) struct LiveStatusBar {
    list: Entity<MessageScrollerState>,
    progress: Option<Progress>,
    timer: Option<Task<()>>,
    placement: StatusPlacement,
    palette: Option<HarnPalette>,
    row: Option<usize>,
    reveal_decision: Rc<Cell<bool>>,
}
impl LiveStatusBar {
    pub(super) fn new(list: Entity<MessageScrollerState>) -> Self {
        Self {
            list,
            progress: None,
            timer: None,
            placement: StatusPlacement::Hidden,
            palette: None,
            row: None,
            reveal_decision: Rc::default(),
        }
    }
    /// Exposes a one-shot scroll request only to the matching decision card.
    pub(super) fn decision_target(&self, id: &harn_protocol::ApprovalId) -> Option<Rc<Cell<bool>>> {
        (self.progress.as_ref()?.decision.as_ref() == Some(id))
            .then(|| self.reveal_decision.clone())
    }

    pub(super) fn sync(
        &mut self,
        active: Option<&ActiveTurnLiveState<'_>>,
        stream_revision: u64,
        placement: StatusPlacement,
        row: Option<usize>,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) {
        let next = active.map(|a| {
            let prior = self.progress.as_ref().filter(|s| &s.id == a.turn_id);
            let kind = ActivityKind::from_activity(&a.activity);
            let plan_progress = a.turn.and_then(|t| t.plan.as_ref()).and_then(|plan| {
                (!plan.steps.is_empty()).then_some((plan.completed, plan.steps.len()))
            });
            let mut progress = Progress {
                id: a.turn_id.clone(),
                elapsed: prior.map_or_else(
                    || initial_seconds(a.started_at_ms, a.last_activity_at_ms),
                    |old| old.elapsed,
                ),
                quiet: 0,
                updated: a.last_activity_at_ms,
                stream_revision,
                plan_progress,
                decision: match a.activity {
                    Activity::NeedsDecision(id) => Some(id.clone()),
                    _ => None,
                },
                kind,
            };
            if let Some(old) = prior
                && old.kind == progress.kind
                && old.decision == progress.decision
                && old.updated == progress.updated
                && old.stream_revision == progress.stream_revision
            {
                progress.quiet = old.quiet;
            }
            progress
        });
        if next.is_none() {
            self.timer = None;
        } else if self.timer.is_none() {
            let origin = cx.background_executor().now();
            self.timer = Some(cx.spawn(async move |this, cx| {
                let mut previous = 0;
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    // Account for delayed ticks without comparing provider timestamps to the host clock.
                    let elapsed = cx
                        .background_executor()
                        .now()
                        .duration_since(origin)
                        .as_secs();
                    let ticks = elapsed.saturating_sub(previous);
                    previous = elapsed;
                    if this
                        .update(cx, |bar, cx| {
                            if let Some(progress) = &mut bar.progress {
                                progress.tick(ticks);
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        if next != self.progress
            || placement != self.placement
            || self.row != row
            || self.palette.is_none_or(|old| old.fg != p.fg)
        {
            if self.progress.as_ref().and_then(|p| p.decision.as_ref())
                != next.as_ref().and_then(|p| p.decision.as_ref())
            {
                self.reveal_decision.set(false);
            }
            self.progress = next;
            self.placement = placement;
            self.palette = Some(p);
            self.row = row;
            cx.notify();
        }
    }
}
impl Render for LiveStatusBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono_font = HarnFonts::global(cx).mono;
        let mut bar = h_flex()
            .w_full()
            .h(px(HEIGHT))
            .flex_none()
            .justify_between()
            .gap_3()
            .text_size(px(12.));
        if let (Some(progress), Some(p)) = (&self.progress, self.palette) {
            let is_decision = progress.decision.is_some();
            let effective = progress.effective_kind();
            let activity_icon = match effective {
                ActivityKind::NeedsDecision => Icon::new(LucideIcon::ShieldAlert)
                    .size(px(13.))
                    .text_color(p.decision_fg)
                    .into_any_element(),
                ActivityKind::RunningTools(_) => Icon::new(LucideIcon::Terminal)
                    .size(px(13.))
                    .text_color(p.running)
                    .into_any_element(),
                ActivityKind::Thinking => Icon::new(LucideIcon::Brain)
                    .size(px(13.))
                    .text_color(p.running)
                    .into_any_element(),
                ActivityKind::Writing | ActivityKind::Updating => Icon::new(LucideIcon::PenLine)
                    .size(px(13.))
                    .text_color(p.running)
                    .into_any_element(),
                ActivityKind::Starting | ActivityKind::Waiting | ActivityKind::Compacting => {
                    render_spinning_icon(LucideIcon::LoaderCircle, px(13.), p.running)
                }
            };
            let label = progress.effective_label();
            let quiet_note = progress.quiet_note();
            let display = progress.display();

            let left = h_flex()
                .id("live-activity")
                .test_support()
                .aria_label(display)
                .min_w_0()
                .flex_1()
                .gap_2()
                .child(activity_icon)
                .child(
                    div()
                        .truncate()
                        .font_medium()
                        .text_color(if is_decision { p.decision_fg } else { p.fg_2 })
                        .child(label),
                )
                .when_some(quiet_note, |row, note| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(p.fg_muted)
                            .child(format!("· {note}")),
                    )
                });

            let mut right = h_flex().flex_shrink_0().gap(px(10.));
            if self.placement == StatusPlacement::Docked
                && let Some((done, total)) = progress.plan_progress
            {
                right = right.child(
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(p.fg_muted)
                        .child(format!("Plan {done}/{total}")),
                );
            }
            if !is_decision {
                right = right.child(
                    div()
                        .font_family(mono_font)
                        .text_size(px(11.5))
                        .text_color(p.fg_muted)
                        .child(format_elapsed_sec(progress.elapsed)),
                );
            }
            if self.placement == StatusPlacement::Docked {
                let list = self.list.clone();
                let decision = self.row.filter(|_| is_decision);
                let reveal = self.reveal_decision.clone();
                let jump = if decision.is_some() {
                    "Review approval"
                } else {
                    "Jump to latest"
                };
                right = right.child(
                    h_flex()
                        .id("live-jump")
                        .test_support()
                        .aria_label(jump)
                        .h(px(22.))
                        .px_2()
                        .gap_1()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_medium()
                        .text_color(if is_decision { p.decision_fg } else { p.fg })
                        .hover(move |s| s.bg(p.hover))
                        .on_click(move |_, _, cx: &mut App| {
                            list.update(cx, |list, cx| {
                                if let Some(row) = decision {
                                    reveal.set(true);
                                    list.scroll_to_item(row, cx);
                                } else {
                                    list.scroll_to_end(cx)
                                }
                            })
                        })
                        .child(jump)
                        .child(
                            Icon::new(LucideIcon::ArrowDown)
                                .size(px(11.))
                                .text_color(if is_decision { p.decision_fg } else { p.fg }),
                        ),
                );
                bar = bar.bg(p.canvas).border_t_1().border_color(p.border).px_4();
            } else {
                bar = bar.px_1();
            }

            bar = bar.text_color(p.fg_muted).child(left).child(right);
        }
        bar
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_interval_and_placement() {
        let mut progress = Progress {
            id: "t".parse().unwrap(),
            kind: ActivityKind::Writing,
            decision: None,
            plan_progress: None,
            elapsed: initial_seconds(Some(0), Some(54_000)),
            updated: Some(54_000),
            quiet: 0,
            stream_revision: 0,
        };
        assert_eq!(initial_seconds(Some(100), Some(10)), 0);
        assert_eq!(initial_seconds(Some(1), Some(i64::MAX)), 0);
        progress.tick(9);
        assert_eq!(progress.display(), "Writing response · 1m 3s");
        progress.tick(1);
        assert_eq!(
            progress.display(),
            "Waiting for agent · Last update 10s ago · 1m 4s"
        );
        assert_eq!(
            StatusPlacement::resolve(false, false, Some(0)),
            StatusPlacement::Hidden
        );
        assert_eq!(
            StatusPlacement::resolve(true, false, Some(0)),
            StatusPlacement::Inline
        );
        assert_eq!(
            StatusPlacement::resolve(true, true, Some(0)),
            StatusPlacement::Docked
        );
        assert_eq!(
            StatusPlacement::resolve(true, false, None),
            StatusPlacement::Docked
        );
    }
}
