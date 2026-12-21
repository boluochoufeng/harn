//! Conversation turn presentation: user prompt bubble, WorkRail, Markdown, ReportedEdits, and footer.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{StyledExt as _, TextView, TextViewState};
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::WorkbenchView;
use crate::diff_model::DiffFileKind;
use crate::sample::{
    SampleStepKind, SampleStepStatus, SampleTurn, SampleTurnEdit, SampleTurnStatus, SampleWorkStep,
};
use crate::theme::HarnPalette;

impl WorkbenchView {
    pub(super) fn render_turn(
        &self,
        turn: SampleTurn,
        text_view: Entity<TextViewState>,
        palette: HarnPalette,
        cx: &mut Context<Self>,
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
                el.child(self.render_work_rail(&turn_id, summary, turn.work_steps, palette, cx))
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
                el.child(self.render_reported_edits(&turn_id, turn.edited_files, palette, cx))
            })
            .when(is_completed, |el| {
                el.child(self.render_turn_footer(
                    &turn_id,
                    has_work,
                    turn.usage_label,
                    turn.response_markdown,
                    palette,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn render_work_rail(
        &self,
        turn_id: &str,
        summary: String,
        steps: Vec<SampleWorkStep>,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let work_expanded = self.expanded_work_turns.contains(turn_id);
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_turn_work(&toggle_id, cx);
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
                            let step_key = (turn_id.to_owned(), step_id.clone());
                            let has_output = step.output.is_some();
                            let output_expanded =
                                has_output && self.expanded_work_steps.contains(&step_key);
                            let (step_icon, step_icon_color) = match step.kind {
                                SampleStepKind::Read => (LucideIcon::FileText, palette.fg_2),
                                SampleStepKind::Edit => (LucideIcon::FilePenLine, palette.syn_fn),
                                SampleStepKind::Shell => (LucideIcon::Terminal, palette.fg_2),
                            };
                            let (status_icon, status_color) = match step.status {
                                SampleStepStatus::Running => {
                                    (LucideIcon::LoaderCircle, palette.running_fg)
                                }
                                SampleStepStatus::Completed => {
                                    (LucideIcon::CircleCheck, palette.ready)
                                }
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
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.toggle_work_step(
                                                        &toggle_turn_id,
                                                        &toggle_step_id,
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
                                                .font_family(self.fonts.mono.clone())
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
                                                .font_family(self.fonts.mono.clone())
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
                                                .font_family(self.fonts.mono.clone())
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

    fn render_reported_edits(
        &self,
        turn_id: &str,
        edited_files: Vec<SampleTurnEdit>,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let edits_open = !self.collapsed_edits_turns.contains(turn_id);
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_turn_edits(&toggle_id, cx);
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
                                    .font_family(self.fonts.mono.clone())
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
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_diff_panel(window, cx);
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
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_diff_panel(window, cx);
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
                                            .font_family(self.fonts.mono.clone())
                                            .text_size(px(11.5))
                                            .font_semibold()
                                            .text_color(badge_fg)
                                            .child(file.status.short_badge()),
                                    )
                                    .child(
                                        div()
                                            .font_family(self.fonts.mono.clone())
                                            .text_size(px(12.))
                                            .text_color(palette.fg)
                                            .child(file.filename),
                                    )
                                    .when(!file.dir.is_empty(), |r| {
                                        r.child(
                                            div()
                                                .truncate()
                                                .font_family(self.fonts.mono.clone())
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
                                            .font_family(self.fonts.mono.clone())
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

    fn render_turn_footer(
        &self,
        turn_id: &str,
        has_work: bool,
        usage_label: Option<String>,
        response_markdown: String,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let work_expanded = self.expanded_work_turns.contains(turn_id);
        let is_copied = self.copied_turn_id.as_deref() == Some(turn_id);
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
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_turn_work(&work_turn_id, cx);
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
                            .child(div().font_family(self.fonts.mono.clone()).child(usage))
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    response_markdown.clone(),
                                ));
                                this.copied_turn_id = Some(copy_turn_id.clone());
                                cx.notify();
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
}
