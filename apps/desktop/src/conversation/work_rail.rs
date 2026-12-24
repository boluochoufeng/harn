//! Projects chronological work segments, independently expandable steps and read-only tools.

use super::{
    find::DrawerKind,
    live::{LiveReader, tool_status},
    navigation::{DisclosureKey as Key, ReadingAction},
    primitives::{
        ToolStepState, describe_command_action, format_clock_hm, format_duration_compact,
        format_tool_arguments, prompt_bubble_max_width, render_chevron, render_prompt_bubble,
        summarize_tool_step, tool_icon_spec, tool_status_icon,
    },
};
use crate::{
    review::{DiffJumpTarget, DiffLineTarget, normalize_workspace_relative_path},
    timeline::{BlockKey, LiveContent, LiveItem, ProjectedTurn, StreamItemKey, TurnKey},
    ui::{HarnFonts, HarnPalette},
};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{
    CommandAction, DiffScope, DiffSide, EventPayload as E, FileChangeEntry, PlanStepStatus,
    PromptAttachment, ToolCallInput, ToolCallKind, ToolCallStatus, ToolResultEvent,
    UserMessageEvent,
};

/// Maximum attachment pills shown on a sent prompt before folding behind `+N more`.
const MAX_VISIBLE_ATTACHMENTS: usize = 2;

/// Bounds the code excerpt to keep the prompt preview compact in the reading column.
const MAX_EXCERPT_LINES: usize = 8;

struct ToolDrawerSpec<'a> {
    turn: &'a TurnKey,
    block_key: &'a BlockKey,
    tool_id: &'a str,
    file_changes: &'a [FileChangeEntry],
    actions: &'a [CommandAction],
    cwd: Option<&'a str>,
    full_command: Option<String>,
    formatted_args: Option<String>,
    output: &'a str,
    mono_font: SharedString,
    palette: HarnPalette,
}

pub(super) struct Block<'a> {
    pub(super) key: BlockKey,
    pub(super) live: Option<&'a LiveItem>,
    pub(super) event: Option<&'a E>,
}

impl Block<'_> {
    pub(super) fn work(&self) -> bool {
        matches!(
            self.key,
            BlockKey::Item(StreamItemKey::Reasoning(_) | StreamItemKey::ToolOutput(_))
                | BlockKey::Activity(_)
        ) || matches!(
            self.event,
            Some(
                E::ApprovalRequested(_)
                    | E::ApprovalResolved(_)
                    | E::QuestionAsked(_)
                    | E::QuestionAnswered(_)
            )
        )
    }

    /// Ignores bookkeeping and superseded plans when choosing the live reasoning preview.
    fn is_activity(&self, turn: Option<&ProjectedTurn>) -> bool {
        if matches!(self.event, Some(E::PlanUpdated(_))) {
            return turn
                .and_then(|t| t.plan.as_ref())
                .is_some_and(|plan| self.key == BlockKey::Event(plan.seq));
        }
        self.work() || matches!(self.key, BlockKey::Item(StreamItemKey::Assistant(_)))
    }

    pub(super) fn decision(&self) -> Option<&harn_protocol::ApprovalId> {
        match self.event {
            Some(E::ApprovalRequested(a)) => Some(&a.approval_id),
            Some(E::QuestionAsked(a)) if a.is_blocking => Some(&a.approval_id),
            _ => None,
        }
    }
}

/// Places the actionable block next to its tool without reordering durable history.
pub(super) fn place_approval(blocks: &mut Vec<Block<'_>>, seq: harn_protocol::EventSeq) {
    let Some(index) = blocks.iter().position(|b| b.key == BlockKey::Event(seq)) else {
        return;
    };
    let Some(E::ApprovalRequested(request)) = blocks[index].event else {
        return;
    };
    let id = request.tool_call_id.as_ref().or(match &request.action {
        harn_protocol::ApprovalAction::ToolCall { tool_call_id, .. } => Some(tool_call_id),
        _ => None,
    });
    let Some(id) = id else { return };
    if let Some(tool) = blocks
        .iter()
        .position(|b| matches!(&b.key, BlockKey::Item(StreamItemKey::ToolOutput(t)) if t == id))
    {
        let block = blocks.remove(index);
        blocks.insert(if index < tool { tool } else { tool + 1 }, block);
    }
}

/// Chooses the live window without disturbing the provider's order.
pub(super) struct Rail {
    pub(super) count: usize,
    pub(super) earlier: usize,
    primary: Option<usize>,
    visible: Vec<usize>,
    pub(super) open: bool,
    pub(super) show_earlier: bool,
    active: bool,
}
impl Rail {
    pub(super) fn new(
        reader: &LiveReader,
        key: &TurnKey,
        t: Option<&ProjectedTurn>,
        blocks: &[Block<'_>],
        active: bool,
    ) -> Self {
        let count = blocks.iter().filter(|b| b.work()).count();
        let mut visible = vec![];
        let mut tools = 0;
        let mut primary = None;
        for (i, b) in blocks.iter().enumerate() {
            if let BlockKey::Item(StreamItemKey::ToolOutput(id)) = &b.key
                && tools < 3
                && (b.live.is_some()
                    || t.and_then(|t| t.tools.get(id))
                        .is_some_and(|tool| tool.running()))
            {
                primary.get_or_insert(i);
                visible.push(i);
                tools += 1;
            }
        }
        let tool_count = blocks
            .iter()
            .filter(|b| matches!(b.key, BlockKey::Item(StreamItemKey::ToolOutput(_))))
            .count();
        let earlier = if active {
            tool_count - visible.len()
        } else {
            0
        };
        // A hit in a running tool has no folded steps among its ancestors.
        let visible_hit = reader.find.as_ref().is_some_and(|f| {
            visible.iter().any(|&i| {
                f.temporary_open
                    .contains(&(key.clone(), Key::Tool(blocks[i].key.clone())))
            })
        });
        let show_earlier = if visible_hit {
            reader.persistent(&(key.clone(), Key::Earlier), false)
        } else {
            reader.open(key, &Key::Earlier, false)
        };
        Self {
            count,
            earlier,
            primary,
            visible,
            active,
            open: reader.open(key, &Key::Work, active),
            show_earlier,
        }
    }
    /// Identifies the last displayed activity even when invisible updates follow it.
    pub(super) fn latest_activity(
        &self,
        blocks: &[Block<'_>],
        t: Option<&ProjectedTurn>,
    ) -> Option<usize> {
        blocks
            .iter()
            .enumerate()
            .rfind(|(i, b)| self.shown(*i, b, t) && b.is_activity(t))
            .map(|(i, _)| i)
    }

    pub(super) fn shown(&self, i: usize, b: &Block<'_>, t: Option<&ProjectedTurn>) -> bool {
        b.decision()
            .is_some_and(|id| t.is_some_and(|t| t.pending.contains_key(id)))
            || !b.work()
            || self.open
                && (!self.active
                    || self.show_earlier
                    || !matches!(b.key, BlockKey::Item(StreamItemKey::ToolOutput(_)))
                    || self.visible.contains(&i))
    }
    pub(super) fn primary(&self, i: usize) -> bool {
        self.primary == Some(i)
    }
}

/// Describes native review outcomes consistently on requests and completed tools.
pub(crate) fn tool_review_note(
    review: &harn_protocol::ToolAutoReview,
    p: HarnPalette,
) -> AnyElement {
    use harn_protocol::ToolAutoReview::*;
    let (label, color, mode, detail, rationale) = match review {
        Approved { mode } => ("Auto-approved", p.ready, mode, None, None),
        Denied {
            mode,
            reason,
            rationale,
        } => (
            "Auto-denied",
            p.error_fg,
            mode,
            reason.as_ref(),
            rationale.as_ref(),
        ),
        Escalated {
            mode,
            trigger,
            rationale,
        } => (
            "Sent for review",
            p.decision_fg,
            mode,
            trigger.as_ref(),
            rationale.as_ref(),
        ),
        _ => return div().into_any_element(),
    };
    let description = std::iter::once(mode)
        .chain(detail)
        .chain(rationale)
        .filter(|s| !s.trim().is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" · ");
    h_flex()
        .items_start()
        .gap_2()
        .text_size(px(11.5))
        .child(div().flex_shrink_0().text_color(color).child(label))
        .child(div().min_w_0().text_color(p.fg_muted).child(description))
        .into_any_element()
}

/// Extracted display metadata for a [`PromptAttachment`].
pub(crate) struct AttachmentMeta<'a> {
    /// Keeps chip expansion stable across edits.
    pub(crate) id: &'a str,
    /// Supplies the compact chip caption.
    pub(crate) label: &'a str,
    /// Borrows the unmodified preview content.
    pub(crate) payload: &'a str,
    /// Links file-backed attachments to their path.
    pub(crate) file_path: Option<&'a str>,
    /// Identifies the attachment kind in prompts and drafts.
    pub(crate) icon: LucideIcon,
    /// Distinguishes path mentions from embedded file content.
    pub(crate) is_file_path_only: bool,
}

/// Shares attachment presentation between drafts and submitted prompts.
pub(crate) fn attachment_meta(a: &PromptAttachment) -> AttachmentMeta<'_> {
    match a {
        PromptAttachment::File {
            id,
            label,
            payload,
            file_path,
        } => AttachmentMeta {
            id,
            label,
            payload,
            file_path: Some(file_path.as_str()),
            icon: LucideIcon::FileCode,
            is_file_path_only: true,
        },
        PromptAttachment::DiffNote {
            id,
            label,
            payload,
            file_path,
            ..
        } => AttachmentMeta {
            id,
            label,
            payload,
            file_path: Some(file_path.as_str()),
            icon: LucideIcon::FileText,
            is_file_path_only: false,
        },
        PromptAttachment::Dom {
            id,
            label,
            payload,
            file_path,
        } => AttachmentMeta {
            id,
            label,
            payload,
            file_path: file_path.as_deref(),
            icon: LucideIcon::CodeXml,
            is_file_path_only: false,
        },
        PromptAttachment::Quote {
            id, label, payload, ..
        } => AttachmentMeta {
            id,
            label,
            payload,
            file_path: None,
            icon: LucideIcon::MessageSquareQuote,
            is_file_path_only: false,
        },
        PromptAttachment::Paste { id, label, payload } => AttachmentMeta {
            id,
            label,
            payload,
            file_path: None,
            icon: LucideIcon::FileText,
            is_file_path_only: false,
        },
        _ => AttachmentMeta {
            id: "",
            label: "Attachment",
            payload: "",
            file_path: None,
            icon: LucideIcon::FileText,
            is_file_path_only: false,
        },
    }
}

pub(super) fn prompt_text(m: &UserMessageEvent) -> &str {
    m.context.as_ref().map_or(&m.text, |c| &c.body_text)
}

/// Matches the prompt's line clamp at the current font and available bubble width.
fn long_prompt(text: &str, column: f32, cx: &App) -> bool {
    use gpui_kit::{IndentAdjustment, LineFragment, font};
    let bubble_max = f32::from(prompt_bubble_max_width(column));
    let width = px((bubble_max - 28.).clamp(1., 580.));
    let mut wrapper = cx
        .text_system()
        .line_wrapper(font(HarnFonts::global(cx).ui), px(14.));
    let mut lines = 0;
    for text in text.split('\n') {
        lines += 1;
        if lines > 8 {
            return true;
        }
        lines += wrapper
            .wrap_line(
                &[LineFragment::Text { text }],
                width,
                IndentAdjustment::NoIndent,
            )
            .take(9 - lines)
            .count();
        if lines > 8 {
            return true;
        }
    }
    false
}

pub(super) fn tool_input<'a>(t: &'a ProjectedTurn, id: &str) -> Option<&'a ToolCallInput> {
    let tool = t.tools.get(id)?;
    if let Some(E::ToolCall(c)) = tool.call.as_ref().map(|e| &e.payload) {
        return Some(&c.input);
    }
    if let Some(E::ToolResult(r)) = tool.result.as_ref().map(|e| &e.payload) {
        return r.input.as_deref();
    }
    None
}

fn tool_kind(t: Option<&ProjectedTurn>, id: &str) -> ToolCallKind {
    let Some(tool) = t.and_then(|t| t.tools.get(id)) else {
        return ToolCallKind::Generic;
    };
    if let Some(E::ToolCall(c)) = tool.call.as_ref().map(|e| &e.payload) {
        return c.kind;
    }
    if let Some(E::ToolResult(r)) = tool.result.as_ref().map(|e| &e.payload) {
        return r.kind;
    }
    ToolCallKind::Generic
}

fn tail(text: &str) -> &str {
    let end = text.trim_end_matches('\n');
    end.rmatch_indices('\n')
        .nth(3)
        .map_or(end, |(i, _)| &end[i + 1..])
}

impl LiveReader {
    pub(super) fn prompt(
        &self,
        t: &ProjectedTurn,
        seq: harn_protocol::EventSeq,
        created_at_ms: i64,
        m: &UserMessageEvent,
        cx: &App,
        p: HarnPalette,
    ) -> AnyElement {
        let mono_font = HarnFonts::global(cx).mono;
        let text = prompt_text(m);
        let copy_payload = if text.is_empty() {
            m.text.clone()
        } else {
            text.to_owned()
        };
        let open = self.open(&t.key, &Key::Prompt, false);
        let group_id = SharedString::from(format!("prompt-group-{seq}"));
        let (copy_btn, copied) =
            self.copy_icon_button(format!("copy-prompt-{seq}"), "Copy prompt", copy_payload, p);
        let clock = format_clock_hm(created_at_ms);
        let meta_left = h_flex()
            .gap(px(4.))
            .items_center()
            .when_some(clock, |row, time| {
                row.child(
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(11.))
                        .text_color(p.fg_muted)
                        .child(time),
                )
            })
            .child(copy_btn)
            .into_any_element();

        let mut bubble_children: Vec<AnyElement> = Vec::new();

        if let Some(c) = &m.context
            && !c.attachments.is_empty()
        {
            bubble_children.push(self.render_attachments(t, &c.attachments, p, mono_font));
        }

        let long = long_prompt(text, self.layout().column, cx);
        if !text.is_empty() {
            let mut prose = div()
                .w_full()
                .text_size(px(14.))
                .line_height(px(21.))
                .text_color(p.fg)
                .child(text.to_owned());
            if long && !open {
                prose = prose.line_clamp(8).max_h(px(168.)).overflow_hidden();
            }
            bubble_children.push(prose.into_any_element());
        }

        if long {
            let line_count = text.lines().count().max(9);
            let label = if open {
                "Collapse prompt".to_owned()
            } else {
                format!("Show all {line_count} lines")
            };
            let dispatch = self.dispatch.clone();
            let action = ReadingAction::Toggle(t.key.clone(), Key::Prompt, !open);
            bubble_children.push(
                h_flex()
                    .id("live-prompt-toggle")
                    .test_support()
                    .aria_label(label.clone())
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(p.fg_muted)
                    .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(12.))
                        .text_color(p.fg_muted),
                    )
                    .child(label)
                    .into_any_element(),
            );
        }

        let max_width = prompt_bubble_max_width(self.layout().column);
        render_prompt_bubble(
            group_id,
            Some(meta_left),
            copied,
            bubble_children,
            max_width,
            p,
        )
    }

    fn render_attachments(
        &self,
        t: &ProjectedTurn,
        attachments: &[PromptAttachment],
        p: HarnPalette,
        mono_font: SharedString,
    ) -> AnyElement {
        let show_all = self.open(&t.key, &Key::MoreAttachments, false);
        let visible_count = if show_all {
            attachments.len()
        } else {
            attachments.len().min(MAX_VISIBLE_ATTACHMENTS)
        };
        let hidden_count = attachments.len().saturating_sub(visible_count);

        let mut pills = h_flex().flex_wrap().gap(px(6.)).items_center();
        let search_preview = self.find.as_ref().and_then(|find| {
            find.temporary_open
                .iter()
                .find_map(|(turn, key)| match key {
                    Key::Attachment(id) if turn == &t.key => Some(id.as_str()),
                    _ => None,
                })
        });
        let mut expanded_item: Option<&PromptAttachment> = None;

        for (idx, item) in attachments.iter().enumerate() {
            let meta = attachment_meta(item);
            let key = Key::Attachment(meta.id.to_owned());
            let is_expanded = expanded_item.is_none()
                && !meta.id.is_empty()
                && search_preview
                    .map_or_else(|| self.open(&t.key, &key, false), |id| id == meta.id);
            if is_expanded {
                expanded_item = Some(item);
            }
            if idx >= visible_count && !is_expanded {
                continue;
            }
            let dispatch = self.dispatch.clone();
            let action = ReadingAction::Toggle(t.key.clone(), key, !is_expanded);
            pills = pills.child(
                h_flex()
                    .id(SharedString::from(format!("prompt-attachment-{idx}")))
                    .tab_index(0)
                    .test_support()
                    .aria_label(meta.label.to_owned())
                    .h(px(24.))
                    .px(px(6.))
                    .gap(px(5.))
                    .rounded(px(6.))
                    .bg(if is_expanded { p.active } else { p.elevated_2 })
                    .border_1()
                    .border_color(if is_expanded {
                        p.border_strong
                    } else {
                        p.border
                    })
                    .font_family(mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(p.fg_2)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover).text_color(p.fg))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child(Icon::new(meta.icon).size(px(11.5)).text_color(p.fg_muted))
                    .child(
                        div()
                            .max_w(px(220.))
                            .truncate()
                            .child(meta.label.to_owned()),
                    )
                    .child(render_chevron(is_expanded, 11., p.fg_muted)),
            );
        }

        if hidden_count > 0 {
            let dispatch = self.dispatch.clone();
            let action = ReadingAction::Toggle(t.key.clone(), Key::MoreAttachments, true);
            let label = format!("+{hidden_count} more");
            pills = pills.child(
                h_flex()
                    .id("prompt-attachments-more")
                    .test_support()
                    .aria_label(label.clone())
                    .h(px(24.))
                    .px_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.border)
                    .font_family(mono_font.clone())
                    .text_size(px(11.))
                    .text_color(p.fg_muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child(label),
            );
        } else if show_all && attachments.len() > MAX_VISIBLE_ATTACHMENTS {
            let dispatch = self.dispatch.clone();
            let action = ReadingAction::Toggle(t.key.clone(), Key::MoreAttachments, false);
            pills = pills.child(
                h_flex()
                    .id("prompt-attachments-less")
                    .test_support()
                    .aria_label("Show less attachments")
                    .h(px(24.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .text_color(p.fg_muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child("Show less"),
            );
        }

        let mut container = v_flex().w_full().gap(px(6.)).child(pills);
        if let Some(item) = expanded_item {
            let meta = attachment_meta(item);
            let close_dispatch = self.dispatch.clone();
            let close_action =
                ReadingAction::Toggle(t.key.clone(), Key::Attachment(meta.id.to_owned()), false);
            let header_title = meta.file_path.unwrap_or(meta.label);
            let open_diff_target: Option<DiffJumpTarget> =
                self.workspace_id.clone().and_then(|ws_id| match item {
                    PromptAttachment::DiffNote {
                        file_path,
                        payload,
                        diff_note,
                        ..
                    } => {
                        let root = self.workspace_root.as_deref()?;
                        let norm = normalize_workspace_relative_path(root, file_path)?;
                        Some(DiffJumpTarget::Line(
                            DiffLineTarget::from_diff_note_attachment(
                                ws_id,
                                norm,
                                payload.clone(),
                                diff_note,
                            ),
                        ))
                    }
                    PromptAttachment::File { file_path, .. } => {
                        let root = self.workspace_root.as_deref()?;
                        let norm = normalize_workspace_relative_path(root, file_path)?;
                        Some(DiffJumpTarget::File {
                            workspace_id: ws_id,
                            scope: DiffScope::WorkingTree,
                            file_path: norm,
                            alternate_file_path: None,
                            source_label: Some("File attachment".to_owned()),
                        })
                    }
                    _ => None,
                });
            let code_excerpt: Option<String> = match item {
                PromptAttachment::DiffNote { diff_note, .. } => {
                    diff_note.anchor.as_ref().and_then(|anchor| {
                        if anchor.target_lines.is_empty() {
                            return None;
                        }
                        let prefix = if diff_note.side == DiffSide::Old {
                            "- "
                        } else {
                            ""
                        };
                        Some(
                            anchor
                                .target_lines
                                .iter()
                                .take(MAX_EXCERPT_LINES)
                                .map(|line| format!("{prefix}{line}"))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                    })
                }
                _ => None,
            };
            let open_diff_btn = open_diff_target.map(|target| {
                self.reading_button(
                    "prompt-attachment-open-diff",
                    ReadingAction::OpenDiffTarget(target),
                )
                .test_support()
                .aria_label("Open Diff")
                .h(px(20.))
                .px(px(6.))
                .gap(px(3.))
                .rounded(px(4.))
                .border_1()
                .border_color(p.border_strong)
                .bg(p.canvas)
                .text_size(px(11.))
                .font_medium()
                .text_color(p.fg_2)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover).text_color(p.fg))
                .child("Open Diff")
                .child(
                    Icon::new(LucideIcon::ArrowUpRight)
                        .size(px(10.5))
                        .text_color(p.fg_muted),
                )
            });
            let mut preview = v_flex()
                .id("prompt-attachment-preview")
                .test_support()
                .aria_label(header_title.to_owned())
                .w_full()
                .gap(px(6.))
                .p(px(10.))
                .rounded(px(7.))
                .bg(p.code_bg)
                .border_1()
                .border_color(p.border)
                .text_size(px(12.))
                .text_color(p.fg_2)
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(6.))
                                .font_family(mono_font.clone())
                                .text_size(px(11.5))
                                .child(
                                    div()
                                        .truncate()
                                        .font_medium()
                                        .text_color(p.fg)
                                        .child(header_title.to_owned()),
                                )
                                .when(meta.is_file_path_only, |r| {
                                    r.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(p.fg_muted)
                                            .child("Path only"),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(6.))
                                .children(open_diff_btn)
                                .child(
                                    h_flex()
                                        .id("prompt-attachment-close")
                                        .test_support()
                                        .aria_label("Close attachment preview")
                                        .size(px(20.))
                                        .flex_shrink_0()
                                        .justify_center()
                                        .rounded(px(4.))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(p.hover))
                                        .on_click(move |_, w, cx| {
                                            cx.stop_propagation();
                                            close_dispatch(close_action.clone(), w, cx);
                                        })
                                        .child(
                                            Icon::new(LucideIcon::X)
                                                .size(px(11.))
                                                .text_color(p.fg_muted),
                                        ),
                                ),
                        ),
                );
            if let Some(excerpt) = code_excerpt {
                preview = preview.child(
                    div()
                        .id("prompt-attachment-excerpt")
                        .test_support()
                        .aria_label(excerpt.clone())
                        .w_full()
                        .px_2()
                        .py(px(5.))
                        .rounded(px(5.))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border_subtle)
                        .font_family(mono_font.clone())
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(p.fg_2)
                        .child(excerpt),
                );
            }
            if !meta.payload.is_empty() {
                preview = preview.child(
                    div()
                        .w_full()
                        .max_h(px(180.))
                        .overflow_hidden()
                        .font_family(mono_font)
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(p.fg_2)
                        .child(meta.payload.to_owned()),
                );
            }
            container = container.child(preview);
        }
        container.into_any_element()
    }

    pub(super) fn reasoning(
        &self,
        key: &TurnKey,
        block: &Block<'_>,
        latest: bool,
        p: HarnPalette,
        cx: &App,
    ) -> AnyElement {
        let (text, duration) = match (block.event, block.live.map(|l| &l.content)) {
            (Some(E::Reasoning(r)), _) => (r.summary_parts.join("\n"), r.duration_ms),
            (_, Some(LiveContent::Reasoning(parts))) => {
                (parts.values().cloned().collect::<Vec<_>>().join("\n"), None)
            }
            _ => return div().into_any_element(),
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return div().into_any_element();
        }
        let mono_font = HarnFonts::global(cx).mono;
        let disclosure = Key::Reasoning(block.key.clone());
        let open = self.open(key, &disclosure, false);
        let preview = latest && block.live.is_some() && !self.manually_closed(key, &disclosure);

        let mut lines = trimmed.lines();
        let first_line = lines.next().unwrap_or("Reasoning").trim();
        let heading = first_line
            .strip_prefix("**")
            .and_then(|s| s.strip_suffix("**"))
            .unwrap_or(first_line)
            .to_owned();
        let body_preview: String = lines.collect::<Vec<_>>().join("\n");
        let dur_badge = duration.filter(|&ms| ms > 0).map(format_duration_compact);
        let aria = match &dur_badge {
            Some(dur) => format!("{heading} · {dur}"),
            None => heading.clone(),
        };
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::Toggle(key.clone(), disclosure, !open);

        let mut row = v_flex().w_full().gap(px(4.)).child(
            h_flex()
                .id("reasoning-toggle")
                .test_support()
                .aria_label(aria)
                .w_full()
                .gap(px(6.))
                .px(px(6.))
                .py(px(2.))
                .ml(px(-6.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.5))
                .line_height(px(20.))
                .text_color(p.fg_2)
                .hover(move |s| s.bg(p.hover))
                .on_click(move |_, w, cx| {
                    cx.stop_propagation();
                    dispatch(action.clone(), w, cx);
                })
                .child(
                    Icon::new(LucideIcon::Brain)
                        .size(px(13.))
                        .text_color(p.fg_2),
                )
                .child(div().min_w_0().truncate().font_semibold().child(heading))
                .when_some(dur_badge, |r, dur| {
                    r.child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font)
                            .text_size(px(11.))
                            .text_color(p.fg_muted)
                            .child(dur),
                    )
                })
                .child(render_chevron(open, 12., p.fg_muted)),
        );

        if open {
            row = row.child(
                div()
                    .ml_4()
                    .px_3()
                    .py_2()
                    .rounded(px(7.))
                    .bg(p.code_bg)
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .text_color(p.fg_2)
                    .child(text),
            );
        } else if preview {
            let preview_text = if body_preview.trim().is_empty() {
                text
            } else {
                body_preview
            };
            row = row.child(
                div()
                    .ml_4()
                    .line_clamp(2)
                    .overflow_hidden()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(p.fg_muted)
                    .child(preview_text),
            );
        }
        row.into_any_element()
    }

    pub(super) fn tool(
        &mut self,
        key: &TurnKey,
        t: Option<&ProjectedTurn>,
        block: &Block<'_>,
        primary: bool,
        p: HarnPalette,
        cx: &mut App,
    ) -> AnyElement {
        let BlockKey::Item(StreamItemKey::ToolOutput(id)) = &block.key else {
            return div().into_any_element();
        };
        let mono_font = HarnFonts::global(cx).mono;
        let tool = t.and_then(|t| t.tools.get(id));
        let input = t.and_then(|t| tool_input(t, id));
        let kind = tool_kind(t, id);
        let result_event = match block.event {
            Some(E::ToolResult(r)) => Some(r),
            _ => tool.and_then(|t| match t.result.as_ref().map(|e| &e.payload) {
                Some(E::ToolResult(r)) => Some(r),
                _ => None,
            }),
        };
        let file_changes = result_event.map_or(&[][..], |r| r.file_changes.as_slice());
        let summary = summarize_tool_step(kind, input, file_changes);

        let is_running = primary
            || block.live.is_some()
            || self
                .status
                .as_ref()
                .and_then(|s| s.active_turn_id())
                .is_some_and(|turn_id| key == &TurnKey::Turn(turn_id.clone()));

        let (step_state, status_label) = match result_event {
            Some(result) => {
                let state = match result.status {
                    ToolCallStatus::Completed => ToolStepState::Completed,
                    ToolCallStatus::Failed => ToolStepState::Failed,
                    ToolCallStatus::Declined => ToolStepState::Declined,
                    ToolCallStatus::Cancelled => ToolStepState::Cancelled,
                    _ => ToolStepState::Completed,
                };
                (state, tool_status(result.status))
            }
            None if tool.is_some_and(|t| t.interrupted) => {
                (ToolStepState::Incomplete, "Interrupted")
            }
            None if is_running => (ToolStepState::Running, "Running"),
            None => (ToolStepState::Incomplete, "Unfinished"),
        };

        let status_badge: Option<(String, bool)> = match result_event {
            Some(ToolResultEvent {
                status: ToolCallStatus::Failed,
                exit_code: Some(code),
                ..
            }) => Some((format!("exit {code}"), true)),
            Some(ToolResultEvent {
                duration_ms: Some(ms),
                ..
            }) if *ms > 0 => Some((format_duration_compact(*ms), false)),
            Some(r) if r.status == ToolCallStatus::Completed => None,
            Some(_) => Some((
                status_label.to_ascii_lowercase(),
                matches!(step_state, ToolStepState::Failed | ToolStepState::Declined),
            )),
            None if step_state == ToolStepState::Running => None,
            None => Some((status_label.to_ascii_lowercase(), false)),
        };

        let output = match block.live.map(|i| &i.content) {
            Some(LiveContent::Tool(out)) => out.text(),
            _ => tool.and_then(|t| t.output.as_deref()).unwrap_or(""),
        };
        let formatted_args = match input {
            Some(ToolCallInput::Generic { arguments, .. }) => {
                format_tool_arguments(kind, arguments.as_ref())
            }
            _ => None,
        };
        let (cwd, actions) = match input {
            Some(ToolCallInput::Command { cwd, actions, .. }) => {
                (cwd.as_deref(), actions.as_slice())
            }
            _ => (None, &[][..]),
        };
        let has_details = !file_changes.is_empty()
            || actions.len() > 1
            || cwd.is_some_and(|s| !s.is_empty())
            || summary.full_command.is_some()
            || formatted_args.is_some()
            || !output.is_empty();

        let (step_icon, step_icon_color) = tool_icon_spec(summary.icon, p);
        let (status_icon, status_icon_color) = tool_status_icon(step_state, p);

        let disclosure = Key::Tool(block.key.clone());
        let open = has_details && self.open(key, &disclosure, false);
        let dispatch = self.dispatch.clone();
        let toggle_action = ReadingAction::Toggle(key.clone(), disclosure, !open);
        let row_aria = format!("{} {} · {status_label}", summary.action, summary.target);

        let header = h_flex()
            .id(SharedString::from(format!("tool-{id}")))
            .test_support()
            .aria_label(row_aria)
            .w_full()
            .ml(px(-6.))
            .px(px(6.))
            .py(px(2.))
            .gap_2()
            .justify_between()
            .rounded(px(6.))
            .text_size(px(12.5))
            .line_height(px(20.))
            .when(has_details, |btn| {
                btn.cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(toggle_action.clone(), w, cx);
                    })
            })
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(6.))
                    .child(
                        Icon::new(step_icon)
                            .size(px(12.5))
                            .text_color(step_icon_color),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_medium()
                            .text_color(p.fg)
                            .child(summary.action),
                    )
                    .when(!summary.target.is_empty(), |r| {
                        r.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_family(mono_font.clone())
                                .text_size(px(12.))
                                .text_color(p.fg_2)
                                .child(summary.target.clone()),
                        )
                    })
                    .when(summary.extra_count > 0, |r| {
                        r.child(
                            div()
                                .flex_shrink_0()
                                .px_1()
                                .rounded(px(4.))
                                .bg(p.hover)
                                .font_family(mono_font.clone())
                                .text_size(px(10.5))
                                .text_color(p.fg_muted)
                                .child(format!("+{}", summary.extra_count)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .when_some(status_badge, |r, (badge, is_err)| {
                        r.child(
                            div()
                                .font_family(mono_font.clone())
                                .text_size(px(10.5))
                                .text_color(if is_err { p.error_fg } else { p.fg_muted })
                                .child(badge),
                        )
                    })
                    .child(
                        Icon::new(status_icon)
                            .size(px(12.))
                            .text_color(status_icon_color),
                    ),
            );

        let mut row = v_flex().w_full().gap(px(4.)).child(header);
        if let Some(review) = result_event.and_then(|r| r.auto_review.as_deref()) {
            row = row.child(tool_review_note(review, p));
        }
        if open {
            row = row.child(self.render_tool_drawer(
                ToolDrawerSpec {
                    turn: key,
                    block_key: &block.key,
                    tool_id: id,
                    file_changes,
                    actions,
                    cwd,
                    full_command: summary.full_command,
                    formatted_args,
                    output,
                    mono_font,
                    palette: p,
                },
                cx,
            ));
        } else if primary && !output.is_empty() {
            row = row.child(
                div()
                    .ml_4()
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(p.fg_2)
                    .line_clamp(4)
                    .overflow_hidden()
                    .child(tail(output).to_owned()),
            );
        }
        row.into_any_element()
    }

    fn render_tool_drawer(&mut self, spec: ToolDrawerSpec<'_>, cx: &mut App) -> AnyElement {
        let ToolDrawerSpec {
            turn,
            block_key,
            tool_id,
            file_changes,
            actions,
            cwd,
            full_command,
            formatted_args,
            output,
            mono_font,
            palette: p,
        } = spec;
        let mut drawer_box = v_flex()
            .ml_4()
            .rounded(px(7.))
            .bg(p.code_bg)
            .border_1()
            .border_color(p.border)
            .overflow_hidden();

        if !file_changes.is_empty() {
            let mut paths = v_flex().px_3().pt(px(6.)).gap(px(2.));
            for entry in file_changes {
                paths = paths.child(
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(p.fg_2)
                        .child(entry.path.clone()),
                );
            }
            drawer_box = drawer_box.child(paths);
        }

        if actions.len() > 1 {
            let mut breakdown = v_flex()
                .px_3()
                .py(px(6.))
                .gap(px(2.))
                .border_b_1()
                .border_color(p.border_subtle);
            for act in actions {
                let (act_icon, act_verb, act_target) = describe_command_action(act);
                let (ic, color) = tool_icon_spec(act_icon, p);
                breakdown = breakdown.child(
                    h_flex()
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .child(Icon::new(ic).size(px(12.)).text_color(color))
                        .child(div().font_medium().text_color(p.fg).child(act_verb))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_family(mono_font.clone())
                                .text_color(p.fg_2)
                                .child(act_target),
                        ),
                );
            }
            drawer_box = drawer_box.child(breakdown);
        }

        if let Some(dir) = cwd.filter(|s| !s.is_empty()) {
            drawer_box = drawer_box.child(
                div()
                    .px_3()
                    .pt(px(6.))
                    .font_family(mono_font.clone())
                    .text_size(px(11.))
                    .text_color(p.fg_muted)
                    .child(dir.to_owned()),
            );
        }

        if let Some(full_cmd) = full_command {
            let (copy_cmd_btn, _) = self.copy_icon_button(
                format!("command-{tool_id}"),
                "Copy command",
                full_cmd.clone(),
                p,
            );
            let has_below = formatted_args.is_some() || !output.is_empty();
            drawer_box = drawer_box.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py(px(6.))
                    .when(has_below, |bar| {
                        bar.border_b_1().border_color(p.border_subtle)
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .font_family(mono_font.clone())
                            .text_size(px(11.5))
                            .line_height(px(17.))
                            .text_color(p.fg)
                            .child(format!("$ {full_cmd}")),
                    )
                    .child(copy_cmd_btn),
            );
        }

        if let Some(args) = formatted_args {
            drawer_box = drawer_box.child(
                v_flex()
                    .w_full()
                    .when(!output.is_empty(), |box_el| {
                        box_el.border_b_1().border_color(p.border_subtle)
                    })
                    .child(
                        div()
                            .px_3()
                            .pt(px(6.))
                            .text_size(px(10.5))
                            .font_medium()
                            .text_color(p.fg_muted)
                            .child("ARGUMENTS"),
                    )
                    .child(
                        div()
                            .px_3()
                            .py(px(6.))
                            .font_family(mono_font)
                            .text_size(px(11.5))
                            .line_height(px(17.))
                            .text_color(p.fg_2)
                            .child(args),
                    ),
            );
        }

        if !output.is_empty() {
            drawer_box = drawer_box
                .child(self.drawer(
                    turn,
                    Key::Tool(block_key.clone()),
                    output,
                    DrawerKind::Output,
                    p,
                    cx,
                ))
                .child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py(px(4.))
                        .bg(p.code_bg)
                        .border_t_1()
                        .border_color(p.border_subtle)
                        .child(self.copy_button(
                            format!("output-{tool_id}"),
                            "Copy output",
                            output.into(),
                            p,
                        )),
                );
        }

        drawer_box.into_any_element()
    }

    pub(super) fn plan(
        &self,
        t: &ProjectedTurn,
        settled_work: bool,
        work_open: bool,
        p: HarnPalette,
    ) -> Option<AnyElement> {
        let plan = t.plan.as_ref()?;
        let plan_hit = self
            .find
            .as_ref()
            .is_some_and(|f| f.temporary_open.contains(&(t.key.clone(), Key::Plan)));
        let open = if plan_hit {
            true
        } else if settled_work {
            work_open
        } else {
            self.open(&t.key, &Key::Plan, false)
        };
        let toggle_key = if settled_work { Key::Work } else { Key::Plan };
        let heading = if plan.steps.is_empty() {
            "Plan".to_owned()
        } else {
            format!("Plan · {}/{} done", plan.completed, plan.steps.len())
        };
        let aria = match &plan.current {
            Some(cur) => format!("{heading} · {cur}"),
            None => heading.clone(),
        };
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::Toggle(t.key.clone(), toggle_key, !open);

        let mut row = v_flex()
            .w_full()
            .text_size(px(12.5))
            .text_color(p.fg_2)
            .child(
                h_flex()
                    .id("live-plan")
                    .test_support()
                    .aria_label(aria)
                    .max_w_full()
                    .px(px(6.))
                    .py(px(2.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child(render_chevron(open, 12., p.fg_muted))
                    .child(div().flex_shrink_0().font_medium().child(heading))
                    .when_some(plan.current.clone(), |r, cur| {
                        r.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(p.fg_muted)
                                .child(format!("· {cur}")),
                        )
                    }),
            );
        if open {
            let mut steps_box = v_flex()
                .id("live-plan-steps")
                .test_support()
                .ml_3()
                .mt_1()
                .pl_3()
                .gap(px(4.))
                .border_l_1()
                .border_color(p.border);
            if let Some(expl) = &plan.explanation {
                steps_box = steps_box.child(div().text_color(p.fg_2).child(expl.clone()));
            }
            for step in &plan.steps {
                let (icon, color, is_current) = match step.status {
                    PlanStepStatus::Completed => (
                        Icon::new(IconName::Check)
                            .size(px(13.))
                            .text_color(p.fg_2)
                            .into_any_element(),
                        p.fg_muted,
                        false,
                    ),
                    PlanStepStatus::InProgress => (
                        Icon::new(LucideIcon::CircleDot)
                            .size(px(13.))
                            .text_color(p.running)
                            .into_any_element(),
                        p.fg,
                        true,
                    ),
                    _ => (
                        Icon::new(LucideIcon::Circle)
                            .size(px(13.))
                            .text_color(p.fg_muted)
                            .into_any_element(),
                        p.fg_muted,
                        false,
                    ),
                };
                steps_box = steps_box.child(
                    h_flex()
                        .items_start()
                        .gap_2()
                        .child(div().mt(px(2.)).flex_shrink_0().child(icon))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_color(color)
                                .when(is_current, |d| d.font_medium())
                                .child(step.step.clone()),
                        ),
                );
            }
            row = row.child(steps_box);
        }
        Some(row.into_any_element())
    }
}
