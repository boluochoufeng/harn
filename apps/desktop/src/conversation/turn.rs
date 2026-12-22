//! Conversation turn presentation: user prompt bubble, WorkRail, Markdown, ReportedEdits, and footer.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{StyledExt as _, TextView, TextViewState};
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use super::stage::ConversationAction;
use super::state::ConversationState;
use crate::fixtures::{
    SampleStepKind, SampleStepStatus, SampleTurn, SampleTurnEdit, SampleTurnStatus, SampleWorkStep,
};
use crate::review::DiffFileKind;
use crate::ui::HarnPalette;

/// Renders a single conversation turn (user prompt, collapsible work rail, Markdown response,
/// reported edits, and footer controls).
pub(super) fn render_turn<V: 'static>(
    conversation: &ConversationState,
    turn: SampleTurn,
    text_view: Entity<TextViewState>,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    let turn_id = turn.id;
    let has_work = turn.work_summary.is_some();
    let is_completed = turn.status == SampleTurnStatus::Completed;

    v_flex()
        .id(SharedString::from(format!("turn-{turn_id}")))
        .w_full()
        .gap(px(14.))
        .child(
            h_flex().w_full().justify_end().child(
                div()
                    .max_w(px(608.))
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(14.))
                    .bg(palette.elevated)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(palette.fg)
                    .child(turn.prompt),
            ),
        )
        .when_some(turn.work_summary, |el, summary| {
            el.child(render_work_rail(
                conversation,
                &turn_id,
                summary,
                turn.work_steps,
                palette,
                mono_font.clone(),
                on_action,
                cx,
            ))
        })
        .child(
            div()
                .w_full()
                .text_size(px(14.))
                .line_height(px(23.))
                .text_color(palette.fg)
                .child(TextView::new(&text_view).selectable(true)),
        )
        .when(!turn.edited_files.is_empty(), |el| {
            el.child(render_reported_edits(
                conversation,
                &turn_id,
                turn.edited_files,
                palette,
                mono_font.clone(),
                on_action,
                cx,
            ))
        })
        .when(is_completed, |el| {
            el.child(render_turn_footer(
                conversation,
                &turn_id,
                has_work,
                turn.usage_label,
                turn.response_markdown,
                palette,
                mono_font,
                on_action,
                cx,
            ))
        })
        .into_any_element()
}

#[expect(
    clippy::too_many_arguments,
    reason = "localized UI builder passing state, style tokens, and fn pointer dispatcher"
)]
fn render_work_rail<V: 'static>(
    conversation: &ConversationState,
    turn_id: &str,
    summary: String,
    steps: Vec<SampleWorkStep>,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let work_expanded = conversation.is_work_expanded(turn_id);
    let toggle_id = turn_id.to_owned();

    v_flex()
        .gap(px(6.))
        .child(
            h_flex().w_full().child(
                h_flex()
                    .id(SharedString::from(format!("work-toggle-{turn_id}")))
                    .px(px(6.))
                    .py(px(2.))
                    .gap(px(5.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(palette.fg_2)
                    .hover(|style| style.bg(palette.hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_action(
                            this,
                            ConversationAction::ToggleTurnWork(toggle_id.clone()),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        Icon::new(if work_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(palette.fg_muted),
                    )
                    .child(summary),
            ),
        )
        .when(work_expanded, |rail| {
            rail.child(
                v_flex()
                    .ml(px(9.))
                    .pl_3()
                    .gap(px(5.))
                    .border_l_1()
                    .border_color(palette.border_strong)
                    .children(steps.into_iter().map(|step| {
                        let step_id = step.id;
                        let has_output = step.output.is_some();
                        let output_expanded =
                            has_output && conversation.is_work_step_expanded(turn_id, &step_id);
                        let (step_icon, step_icon_color) = match step.kind {
                            SampleStepKind::Read => (LucideIcon::FileText, palette.fg_2),
                            SampleStepKind::Edit => (LucideIcon::FilePenLine, palette.syn_fn),
                            SampleStepKind::Shell => (LucideIcon::Terminal, palette.fg_2),
                        };
                        let (status_icon, status_color) = match step.status {
                            SampleStepStatus::Running => {
                                (LucideIcon::LoaderCircle, palette.running_fg)
                            }
                            SampleStepStatus::Completed => (LucideIcon::CircleCheck, palette.ready),
                        };
                        let toggle_turn_id = turn_id.to_owned();
                        let toggle_step_id = step_id.clone();

                        v_flex()
                            .gap(px(4.))
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!(
                                        "work-step-{turn_id}-{step_id}"
                                    )))
                                    .gap(px(8.))
                                    .px(px(4.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .text_size(px(12.))
                                    .when(has_output, |row| {
                                        row.cursor_pointer()
                                            .hover(|style| style.bg(palette.hover))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                on_action(
                                                    this,
                                                    ConversationAction::ToggleWorkStep {
                                                        turn_id: toggle_turn_id.clone(),
                                                        step_id: toggle_step_id.clone(),
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            }))
                                    })
                                    .child(
                                        Icon::new(step_icon)
                                            .size(px(12.5))
                                            .text_color(step_icon_color),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(mono_font.clone())
                                            .text_color(palette.fg_2)
                                            .child(step.summary),
                                    )
                                    .when(has_output, |row| {
                                        row.child(
                                            Icon::new(if output_expanded {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .size(px(11.))
                                            .text_color(palette.fg_muted),
                                        )
                                    })
                                    .child(
                                        div()
                                            .font_family(mono_font.clone())
                                            .text_size(px(11.5))
                                            .text_color(palette.fg_muted)
                                            .child(step.detail),
                                    )
                                    .child(
                                        Icon::new(status_icon)
                                            .size(px(12.))
                                            .text_color(status_color),
                                    ),
                            )
                            .when_some(
                                step.output.filter(|_| output_expanded),
                                |container, output| {
                                    container.child(
                                        div()
                                            .ml(px(20.))
                                            .px(px(10.))
                                            .py(px(8.))
                                            .rounded(px(6.))
                                            .bg(palette.code_bg)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .font_family(mono_font.clone())
                                            .text_size(px(11.5))
                                            .line_height(px(17.))
                                            .text_color(palette.fg_2)
                                            .child(output),
                                    )
                                },
                            )
                    })),
            )
        })
}

fn render_reported_edits<V: 'static>(
    conversation: &ConversationState,
    turn_id: &str,
    edited_files: Vec<SampleTurnEdit>,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let edits_open = conversation.is_edits_open(turn_id);
    let toggle_id = turn_id.to_owned();
    let edit_total_add: usize = edited_files.iter().map(|file| file.additions).sum();
    let edit_total_del: usize = edited_files.iter().map(|file| file.deletions).sum();
    let edit_count = edited_files.len();
    let summary_label = format!(
        "Edited {} {}",
        edit_count,
        if edit_count == 1 { "file" } else { "files" }
    );

    v_flex()
        .w_full()
        .rounded(px(9.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.canvas)
        .overflow_hidden()
        .child(
            h_flex()
                .px_3()
                .py_2()
                .justify_between()
                .bg(palette.elevated)
                .when(edits_open, |h| h.border_b_1().border_color(palette.border))
                .child(
                    h_flex()
                        .id(SharedString::from(format!("edits-toggle-{turn_id}")))
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(
                                this,
                                ConversationAction::ToggleTurnEdits(toggle_id.clone()),
                                window,
                                cx,
                            );
                        }))
                        .child(
                            Icon::new(if edits_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(13.))
                            .text_color(palette.fg_muted),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_medium()
                                .text_color(palette.fg)
                                .child(summary_label),
                        )
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .font_family(mono_font.clone())
                                .text_size(px(11.5))
                                .when(edit_total_add > 0, |s| {
                                    s.child(
                                        div()
                                            .text_color(palette.diff_add_fg)
                                            .child(format!("+{edit_total_add}")),
                                    )
                                })
                                .when(edit_total_del > 0, |s| {
                                    s.child(
                                        div()
                                            .text_color(palette.diff_del_fg)
                                            .child(format!("−{edit_total_del}")),
                                    )
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .id(SharedString::from(format!("edits-review-{turn_id}")))
                        .h(px(24.))
                        .px_2()
                        .gap(px(4.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(this, ConversationAction::OpenDiffPanel, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_medium()
                                .text_color(palette.fg_2)
                                .child("Review"),
                        )
                        .child(
                            Icon::new(LucideIcon::ArrowUpRight)
                                .size(px(11.5))
                                .text_color(palette.fg_muted),
                        ),
                ),
        )
        .when(edits_open, |card| {
            card.child(v_flex().children(edited_files.into_iter().enumerate().map(
                |(row_idx, file)| {
                    let badge_fg = match file.status {
                        DiffFileKind::Added => palette.diff_add_fg,
                        DiffFileKind::Modified | DiffFileKind::Renamed => palette.running_fg,
                        DiffFileKind::Deleted => palette.diff_del_fg,
                    };
                    h_flex()
                        .id(SharedString::from(format!("edit-file-{turn_id}-{row_idx}")))
                        .px_3()
                        .py(px(6.))
                        .justify_between()
                        .gap_2()
                        .when(row_idx > 0, |row| {
                            row.border_t_1().border_color(palette.border_subtle)
                        })
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(this, ConversationAction::OpenDiffPanel, window, cx);
                        }))
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap(px(8.))
                                .child(
                                    Icon::new(IconName::ChevronRight)
                                        .size(px(11.5))
                                        .text_color(palette.fg_muted),
                                )
                                .child(
                                    div()
                                        .w(px(12.))
                                        .font_family(mono_font.clone())
                                        .text_size(px(11.5))
                                        .font_semibold()
                                        .text_color(badge_fg)
                                        .child(file.status.short_badge()),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font.clone())
                                        .text_size(px(12.))
                                        .text_color(palette.fg)
                                        .child(file.filename),
                                )
                                .when(!file.dir.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .truncate()
                                            .font_family(mono_font.clone())
                                            .text_size(px(11.5))
                                            .text_color(palette.fg_muted)
                                            .child(file.dir),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .gap(px(5.))
                                        .font_family(mono_font.clone())
                                        .text_size(px(11.5))
                                        .when(file.additions > 0, |s| {
                                            s.child(
                                                div()
                                                    .text_color(palette.diff_add_fg)
                                                    .child(format!("+{}", file.additions)),
                                            )
                                        })
                                        .when(file.deletions > 0, |s| {
                                            s.child(
                                                div()
                                                    .text_color(palette.diff_del_fg)
                                                    .child(format!("−{}", file.deletions)),
                                            )
                                        }),
                                )
                                .child(
                                    Icon::new(LucideIcon::ArrowUpRight)
                                        .size(px(11.5))
                                        .text_color(palette.fg_muted),
                                ),
                        )
                },
            )))
        })
}

#[expect(
    clippy::too_many_arguments,
    reason = "localized footer builder passing state, style tokens, and fn pointer dispatcher"
)]
fn render_turn_footer<V: 'static>(
    conversation: &ConversationState,
    turn_id: &str,
    has_work: bool,
    usage_label: Option<String>,
    response_markdown: String,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let work_expanded = conversation.is_work_expanded(turn_id);
    let is_copied = conversation.is_turn_copied(turn_id);
    let work_turn_id = turn_id.to_owned();
    let copy_turn_id = turn_id.to_owned();

    h_flex()
        .h(px(24.))
        .justify_between()
        .text_size(px(11.5))
        .text_color(palette.fg_muted)
        .child(
            h_flex()
                .gap(px(6.))
                .when(has_work, |el| {
                    el.child(
                        h_flex()
                            .id(SharedString::from(format!("footer-work-{turn_id}")))
                            .px(px(6.))
                            .py(px(2.))
                            .gap(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.hover).text_color(palette.fg_2))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_action(
                                    this,
                                    ConversationAction::ToggleTurnWork(work_turn_id.clone()),
                                    window,
                                    cx,
                                );
                            }))
                            .child(
                                Icon::new(LucideIcon::Wrench)
                                    .size(px(11.))
                                    .text_color(palette.fg_muted),
                            )
                            .child(if work_expanded {
                                "Hide work"
                            } else {
                                "View work"
                            }),
                    )
                })
                .when_some(usage_label, |el, usage| {
                    el.when(has_work, |e| e.child("·"))
                        .child(div().font_family(mono_font).child(usage))
                }),
        )
        .child(
            h_flex()
                .gap(px(4.))
                .child(
                    h_flex()
                        .id(SharedString::from(format!("footer-copy-{turn_id}")))
                        .h(px(24.))
                        .px(px(6.))
                        .gap(px(4.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_color(if is_copied {
                            palette.ready_fg
                        } else {
                            palette.fg_muted
                        })
                        .hover(|style| style.bg(palette.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(
                                this,
                                ConversationAction::CopyTurnMarkdown {
                                    turn_id: copy_turn_id.clone(),
                                    markdown: response_markdown.clone(),
                                },
                                window,
                                cx,
                            );
                        }))
                        .child(if is_copied {
                            Icon::new(IconName::Check)
                                .size(px(11.))
                                .text_color(palette.ready_fg)
                        } else {
                            Icon::new(IconName::Copy)
                                .size(px(11.))
                                .text_color(palette.fg_muted)
                        })
                        .child(if is_copied { "Copied" } else { "Copy" }),
                )
                .child(
                    h_flex()
                        .id(SharedString::from(format!("footer-handoff-{turn_id}")))
                        .h(px(24.))
                        .px(px(6.))
                        .gap(px(4.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover).text_color(palette.fg_2))
                        .child("Hand Off")
                        .child(
                            Icon::new(LucideIcon::ArrowUpRight)
                                .size(px(11.))
                                .text_color(palette.fg_muted),
                        ),
                ),
        )
}
