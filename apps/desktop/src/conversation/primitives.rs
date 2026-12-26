//! Shared conversation visual primitives, tool/diff formatters, and semantic badge builders
//! reused across live and fixture turn renderers.

use chrono::{DateTime, Local};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels,
    SharedString, Styled as _, div, px,
};
use harn_protocol::{CommandAction, FileChangeEntry, FileChangeKind, ToolCallInput, ToolCallKind};
use std::collections::HashSet;

use crate::ui::{HarnPalette, render_spinning_icon};

/// Maximum bubble width matching Web `max-w-[80%]` inside the `760px` reading column.
const PROMPT_BUBBLE_MAX_WIDTH_PX: f32 = 608.0;
/// Minimum bubble width so narrow stages remain readable.
const PROMPT_BUBBLE_MIN_WIDTH_PX: f32 = 240.0;

/// Formats token counts compactly matching `apps/web/src/lib/format.ts` (`1.2k`, `261k`, `1.4M`).
#[must_use]
pub(super) fn format_tokens_compact(count: u64) -> String {
    if count >= 999_500 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 99_950 {
        format!("{}k", (count as f64 / 1000.0).round() as u64)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1000.0)
    } else {
        count.to_string()
    }
}

/// Formats turn or step durations compactly matching Web (`420ms`, `1.5s`, `34s`, `2m 15s`).
#[must_use]
pub(super) fn format_duration_compact(ms: u64) -> String {
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    if ms < 10_000 {
        let tenths = ((ms as f64) / 100.0).round() as u64;
        if tenths.is_multiple_of(10) {
            return format!("{}s", tenths / 10);
        }
        return format!("{}.{}s", tenths / 10, tenths % 10);
    }
    let seconds = ((ms as f64) / 1000.0).round() as u64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let mins = seconds / 60;
    let rem = seconds % 60;
    if rem == 0 {
        format!("{mins}m")
    } else {
        format!("{mins}m {rem}s")
    }
}

/// Formats live elapsed seconds matching `apps/web/src/components/stage/LiveStatusBar.tsx`
/// (`28s`, `1m 4s`).
#[must_use]
pub(super) fn format_elapsed_sec(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

/// Formats a positive Unix epoch millisecond timestamp as local 24-hour `HH:MM`.
#[must_use]
pub(super) fn format_clock_hm(epoch_ms: i64) -> Option<String> {
    if epoch_ms <= 0 {
        return None;
    }
    let utc = DateTime::from_timestamp_millis(epoch_ms)?;
    Some(utc.with_timezone(&Local).format("%H:%M").to_string())
}

/// Visual icon category derived strictly from protocol metadata for `WorkRail` steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolIconKind {
    Read,
    List,
    Search,
    Edit,
    Fetch,
    Think,
    SubAgent,
    ImageGeneration,
    Shell,
    Tool,
}

/// Terminal or live visual state for a `WorkRail` tool row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolStepState {
    Running,
    Completed,
    Failed,
    Declined,
    Cancelled,
    Incomplete,
}

/// Structured summary rendered on a single `WorkRail` tool row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolStepSummary {
    pub(super) icon: ToolIconKind,
    pub(super) action: &'static str,
    pub(super) target: String,
    pub(super) extra_count: usize,
    pub(super) full_command: Option<String>,
}

/// Maps a [`ToolIconKind`] to its Lucide icon and muted semantic syntax color.
#[must_use]
pub(super) fn tool_icon_spec(kind: ToolIconKind, palette: HarnPalette) -> (LucideIcon, Hsla) {
    match kind {
        ToolIconKind::Edit => (LucideIcon::FilePenLine, palette.syn_fn),
        ToolIconKind::Search => (LucideIcon::Search, palette.syn_type),
        ToolIconKind::Read => (LucideIcon::FileText, palette.fg_2),
        ToolIconKind::List => (LucideIcon::FolderOpen, palette.fg_2),
        ToolIconKind::Fetch => (LucideIcon::Globe, palette.syn_str),
        ToolIconKind::Think => (LucideIcon::Brain, palette.syn_kw),
        ToolIconKind::SubAgent => (LucideIcon::Bot, palette.syn_type),
        ToolIconKind::ImageGeneration => (LucideIcon::Image, palette.syn_str),
        ToolIconKind::Shell => (LucideIcon::Terminal, palette.fg_2),
        ToolIconKind::Tool => (LucideIcon::Wrench, palette.fg_2),
    }
}

/// Renders the Lucide status icon for a [`ToolStepState`], spinning while running.
#[must_use]
pub(super) fn render_tool_status_icon(
    state: ToolStepState,
    icon_size: Pixels,
    palette: HarnPalette,
) -> AnyElement {
    match state {
        ToolStepState::Running => {
            render_spinning_icon(LucideIcon::LoaderCircle, icon_size, palette.running)
        }
        ToolStepState::Completed => Icon::new(LucideIcon::CircleCheck)
            .size(icon_size)
            .text_color(palette.ready)
            .into_any_element(),
        ToolStepState::Failed | ToolStepState::Declined => Icon::new(LucideIcon::CircleX)
            .size(icon_size)
            .text_color(palette.error)
            .into_any_element(),
        ToolStepState::Cancelled | ToolStepState::Incomplete => Icon::new(LucideIcon::CircleSlash)
            .size(icon_size)
            .text_color(palette.fg_muted)
            .into_any_element(),
    }
}

/// Strips outer shell launcher wrappers (`/bin/zsh -lc '...'`, `/bin/bash -c "..."`) only when
/// syntactically lossless.
#[must_use]
pub(super) fn strip_shell_wrapper(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((launcher, rest)) = trimmed.split_once(char::is_whitespace) else {
        return trimmed.to_owned();
    };
    let shell_name = launcher.rsplit('/').next().unwrap_or(launcher);
    if !matches!(shell_name, "zsh" | "bash" | "sh" | "fish") {
        return trimmed.to_owned();
    }
    let rest = rest.trim_start();
    let Some(after_flag) = rest
        .strip_prefix("-lc")
        .or_else(|| rest.strip_prefix("-c"))
        .filter(|tail| tail.starts_with(char::is_whitespace))
    else {
        return trimmed.to_owned();
    };
    let inner = after_flag.trim();
    if inner.len() < 2 {
        return trimmed.to_owned();
    }
    if let Some(body) = inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return if body.contains('\'') {
            trimmed.to_owned()
        } else {
            body.trim().to_owned()
        };
    }
    if let Some(body) = inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return if body.contains('"') || body.contains('\\') {
            trimmed.to_owned()
        } else {
            body.trim().to_owned()
        };
    }
    trimmed.to_owned()
}

/// Shortens a file path to basename (or `parent/basename` for generic entry filenames).
#[must_use]
pub(super) fn short_path(raw: &str) -> String {
    let cleaned = raw.trim_end_matches(['/', '\\']);
    if cleaned.is_empty() || cleaned == "." {
        return ".".to_owned();
    }
    let parts: Vec<&str> = cleaned
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect();
    if parts.len() <= 1 {
        return cleaned.to_owned();
    }
    let base = parts[parts.len() - 1];
    let parent = parts[parts.len() - 2];
    let is_generic_entry = matches!(base, "Cargo.toml" | "package.json" | "README.md")
        || base.split_once('.').is_some_and(|(stem, ext)| {
            matches!(
                stem.to_ascii_lowercase().as_str(),
                "lib" | "mod" | "main" | "index"
            ) && !ext.is_empty()
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        });
    if is_generic_entry {
        format!("{parent}/{base}")
    } else {
        base.to_owned()
    }
}

/// Describes one structured provider [`CommandAction`] matching Web `describeCommandAction`.
#[must_use]
pub(super) fn describe_command_action(
    action: &CommandAction,
) -> (ToolIconKind, &'static str, String) {
    match action {
        CommandAction::Read { name, path, .. } => {
            let target = name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| short_path(path));
            (ToolIconKind::Read, "Read", target)
        }
        CommandAction::ListFiles { path, .. } => {
            let target = path
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(short_path)
                .unwrap_or_else(|| ".".to_owned());
            (ToolIconKind::List, "List", target)
        }
        CommandAction::Search { query, path, .. } => {
            let mut parts = Vec::new();
            if let Some(q) = query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(q.to_owned());
            }
            if let Some(p) = path.as_deref().filter(|s| !s.is_empty()) {
                parts.push(short_path(p));
            }
            let target = if parts.is_empty() {
                "workspace".to_owned()
            } else {
                parts.join(" · ")
            };
            (ToolIconKind::Search, "Search", target)
        }
        CommandAction::Run { command } => {
            let compact = command.split_whitespace().collect::<Vec<_>>().join(" ");
            (ToolIconKind::Shell, "Shell", compact)
        }
        _ => (ToolIconKind::Tool, "Tool", "action".to_owned()),
    }
}

fn looks_like_path(text: &str) -> bool {
    text.starts_with('/')
        || text.starts_with("~/")
        || text.starts_with("./")
        || text.starts_with("../")
        || (!text.chars().any(char::is_whitespace) && text.contains(['/', '\\']))
}

fn strip_prefix_ci<'a>(text: &'a str, prefixes: &[&str]) -> &'a str {
    let lower = text.to_ascii_lowercase();
    for prefix in prefixes {
        if lower.starts_with(prefix) {
            return text[prefix.len()..].trim();
        }
    }
    text.trim()
}

/// Summarizes a tool step from protocol metadata, matching `apps/web/src/lib/toolSummary.ts`.
#[must_use]
pub(super) fn summarize_tool_step(
    kind: ToolCallKind,
    input: Option<&ToolCallInput>,
    file_changes: &[FileChangeEntry],
) -> ToolStepSummary {
    let title = match input {
        Some(ToolCallInput::Generic { title, .. }) => title.as_str(),
        Some(ToolCallInput::Command { command, .. }) => command.as_str(),
        _ => "",
    };

    match kind {
        ToolCallKind::FileChange => {
            let entries: &[FileChangeEntry] = if !file_changes.is_empty() {
                file_changes
            } else if let Some(ToolCallInput::FileChange { changes }) = input {
                changes
            } else {
                &[]
            };
            let paths: Vec<String> = entries
                .iter()
                .map(|c| short_path(&c.path))
                .filter(|s| !s.is_empty())
                .collect();
            let shown = paths.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
            let fallback = strip_prefix_ci(title, &["edited "]);
            ToolStepSummary {
                icon: ToolIconKind::Edit,
                action: "Edit",
                target: if !shown.is_empty() {
                    shown
                } else if !fallback.is_empty() {
                    fallback.to_owned()
                } else {
                    "files".to_owned()
                },
                extra_count: paths.len().saturating_sub(2),
                full_command: None,
            }
        }
        ToolCallKind::Read => {
            let cleaned = strip_prefix_ci(title, &["read ", "file "]);
            let cleaned = if cleaned.is_empty() { title } else { cleaned };
            ToolStepSummary {
                icon: ToolIconKind::Read,
                action: "Read",
                target: if looks_like_path(cleaned) {
                    short_path(cleaned)
                } else {
                    cleaned.to_owned()
                },
                extra_count: 0,
                full_command: None,
            }
        }
        ToolCallKind::Search => {
            let cleaned = strip_prefix_ci(title, &["search "]);
            ToolStepSummary {
                icon: ToolIconKind::Search,
                action: "Search",
                target: if cleaned.is_empty() {
                    title.to_owned()
                } else {
                    cleaned.to_owned()
                },
                extra_count: 0,
                full_command: None,
            }
        }
        ToolCallKind::Fetch => {
            let cleaned = strip_prefix_ci(title, &["fetch "]);
            ToolStepSummary {
                icon: ToolIconKind::Fetch,
                action: "Fetch",
                target: if cleaned.is_empty() {
                    title.to_owned()
                } else {
                    cleaned.to_owned()
                },
                extra_count: 0,
                full_command: None,
            }
        }
        ToolCallKind::Think => ToolStepSummary {
            icon: ToolIconKind::Think,
            action: "Think",
            target: title.to_owned(),
            extra_count: 0,
            full_command: None,
        },
        ToolCallKind::SubAgent => ToolStepSummary {
            icon: ToolIconKind::SubAgent,
            action: "Sub-agent",
            target: if title.trim().is_empty() {
                "delegate".to_owned()
            } else {
                title.trim().to_owned()
            },
            extra_count: 0,
            full_command: None,
        },
        ToolCallKind::ImageGeneration => {
            let cleaned = title.trim();
            let target = if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("image generation") {
                String::new()
            } else if looks_like_path(cleaned) {
                short_path(cleaned)
            } else {
                cleaned.to_owned()
            };
            ToolStepSummary {
                icon: ToolIconKind::ImageGeneration,
                action: "Generate image",
                target,
                extra_count: 0,
                full_command: None,
            }
        }
        ToolCallKind::CommandExecution => {
            let (raw_cmd, description, actions) = match input {
                Some(ToolCallInput::Command {
                    command,
                    description,
                    actions,
                    ..
                }) => (command.as_str(), description.as_deref(), actions.as_slice()),
                _ => (title.trim_start_matches('$').trim(), None, &[][..]),
            };
            let unwrapped = strip_shell_wrapper(raw_cmd);
            if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
                return ToolStepSummary {
                    icon: ToolIconKind::Shell,
                    action: "Shell",
                    target: desc.to_owned(),
                    extra_count: 0,
                    full_command: Some(unwrapped),
                };
            }
            if !actions.is_empty() {
                let described: Vec<_> = actions.iter().map(describe_command_action).collect();
                let (first_icon, first_action, _) = &described[0];
                let mut same_targets = Vec::new();
                let mut seen = HashSet::new();
                let mut same_count = 0usize;
                for (_, act, target) in &described {
                    if act == first_action {
                        same_count += 1;
                        if seen.insert(target.clone()) {
                            same_targets.push(target.clone());
                        }
                    }
                }
                let shown = same_targets
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let omitted_same = same_targets.len().saturating_sub(2);
                let other_actions = described.len().saturating_sub(same_count);
                let single_action_cmd = if actions.len() == 1 {
                    match &actions[0] {
                        CommandAction::Read { command, .. }
                        | CommandAction::ListFiles { command, .. }
                        | CommandAction::Search { command, .. } => command
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        CommandAction::Run { command } => {
                            let c = command.trim();
                            (!c.is_empty()).then(|| c.to_owned())
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                return ToolStepSummary {
                    icon: *first_icon,
                    action: first_action,
                    target: shown,
                    extra_count: omitted_same + other_actions,
                    full_command: Some(single_action_cmd.unwrap_or(unwrapped)),
                };
            }
            let compact = unwrapped.split_whitespace().collect::<Vec<_>>().join(" ");
            ToolStepSummary {
                icon: ToolIconKind::Shell,
                action: "Shell",
                target: if compact.is_empty() {
                    "command".to_owned()
                } else {
                    compact
                },
                extra_count: 0,
                full_command: (!unwrapped.is_empty()).then_some(unwrapped),
            }
        }
        _ => ToolStepSummary {
            icon: ToolIconKind::Tool,
            action: "Tool",
            target: if title.is_empty() {
                "Tool output".to_owned()
            } else {
                title.to_owned()
            },
            extra_count: 0,
            full_command: None,
        },
    }
}

/// Formats JSON tool arguments while omitting empty maps and redundant `read` `{ path }` payloads.
#[must_use]
pub(super) fn format_tool_arguments(
    kind: ToolCallKind,
    arguments: Option<&serde_json::Value>,
) -> Option<String> {
    let args = arguments?;
    match args {
        serde_json::Value::Null => None,
        serde_json::Value::Array(items) if items.is_empty() => None,
        serde_json::Value::Object(map) if map.is_empty() => None,
        serde_json::Value::Object(map)
            if kind == ToolCallKind::Read && map.len() == 1 && map.contains_key("path") =>
        {
            None
        }
        serde_json::Value::String(s) => (!s.is_empty()).then(|| s.clone()),
        other => serde_json::to_string_pretty(other).ok(),
    }
}

/// Visual status badge for a file row inside `ReportedEdits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditBadgeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Other,
}

impl EditBadgeKind {
    /// Derives the badge kind from a protocol [`FileChangeKind`].
    #[must_use]
    pub(super) fn from_protocol(kind: &FileChangeKind) -> Self {
        match kind {
            FileChangeKind::Create => Self::Added,
            FileChangeKind::Delete => Self::Deleted,
            FileChangeKind::Update { move_path: Some(_) } => Self::Renamed,
            FileChangeKind::Update { move_path: None } => Self::Modified,
            _ => Self::Other,
        }
    }

    /// Single-character badge code (`A`, `M`, `D`, `R`, `·`).
    #[must_use]
    pub(super) const fn short_code(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Other => "·",
        }
    }

    /// Background and foreground colors matching `apps/web/src/components/stage/ReportedEdits.tsx`.
    #[must_use]
    pub(super) fn colors(self, palette: HarnPalette) -> (Hsla, Hsla) {
        match self {
            Self::Added => (palette.diff_add_bg, palette.diff_add_fg),
            Self::Deleted => (palette.diff_del_bg, palette.diff_del_fg),
            Self::Renamed => (palette.running_bg, palette.running_fg),
            Self::Modified => (palette.hover, palette.fg_2),
            Self::Other => (palette.hover, palette.fg_muted),
        }
    }
}

/// Split primary filename and secondary directory label for a reported edit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EditPathDisplay {
    pub(super) primary: String,
    pub(super) secondary: String,
    pub(super) full_label: String,
}

/// Splits a workspace-relative path into `(filename, directory)`.
#[must_use]
pub(super) fn split_relative_path(path: &str) -> (&str, &str) {
    let cleaned = path.trim_end_matches('/');
    match cleaned.rfind('/') {
        Some(idx) => (&cleaned[idx + 1..], &cleaned[..idx]),
        None => (if cleaned.is_empty() { path } else { cleaned }, ""),
    }
}

/// Formats single or renamed edit row paths identically to Web `formatEditRowPath`.
#[must_use]
pub(super) fn format_edit_row_path(old_path: &str, new_path: &str) -> EditPathDisplay {
    let (new_file, new_dir) = split_relative_path(new_path);
    if old_path == new_path {
        return EditPathDisplay {
            primary: new_file.to_owned(),
            secondary: new_dir.to_owned(),
            full_label: new_path.to_owned(),
        };
    }
    let (old_file, old_dir) = split_relative_path(old_path);
    let full_label = format!("{old_path} → {new_path}");
    if old_dir == new_dir {
        EditPathDisplay {
            primary: format!("{old_file} → {new_file}"),
            secondary: new_dir.to_owned(),
            full_label,
        }
    } else if old_file == new_file {
        let from_dir = if old_dir.is_empty() { "." } else { old_dir };
        let to_dir = if new_dir.is_empty() { "." } else { new_dir };
        EditPathDisplay {
            primary: new_file.to_owned(),
            secondary: format!("{from_dir} → {to_dir}"),
            full_label,
        }
    } else {
        let secondary = if new_dir.is_empty() {
            format!("← {old_path}")
        } else {
            format!("{new_dir} ← {old_path}")
        };
        EditPathDisplay {
            primary: new_file.to_owned(),
            secondary,
            full_label,
        }
    }
}

/// Counts added and deleted lines in a captured diff while ignoring `+++ ` / `--- ` headers before
/// the first hunk.
#[must_use]
pub(super) fn count_diff_stats(diff: &str) -> (usize, usize) {
    let mut additions = 0usize;
    let mut deletions = 0usize;
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !in_hunk && (line.starts_with("+++ ") || line.starts_with("--- ")) {
            continue;
        }
        if line.starts_with('+') {
            additions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    (additions, deletions)
}

/// Computes the right-aligned prompt bubble max width for the current reading column.
#[must_use]
pub(super) fn prompt_bubble_max_width(column_px: f32) -> Pixels {
    px((column_px * 0.8).clamp(PROMPT_BUBBLE_MIN_WIDTH_PX, PROMPT_BUBBLE_MAX_WIDTH_PX))
}

/// Renders a right-aligned user prompt bubble with an optional left-side hover metadata cluster.
#[must_use]
pub(super) fn render_prompt_bubble(
    group_id: SharedString,
    meta_left: Option<AnyElement>,
    meta_always_visible: bool,
    bubble_children: Vec<AnyElement>,
    max_width: Pixels,
    palette: HarnPalette,
) -> AnyElement {
    h_flex()
        .group(group_id.clone())
        .w_full()
        .items_end()
        .justify_end()
        .gap_2()
        .when_some(meta_left, |row, meta| {
            row.child(
                div()
                    .flex_shrink_0()
                    .pb(px(4.))
                    .when(!meta_always_visible, |el| {
                        el.opacity(0.).group_hover(group_id, |s| s.opacity(1.))
                    })
                    .child(meta),
            )
        })
        .child(
            v_flex()
                .max_w(max_width)
                .min_w_0()
                .gap_2()
                .px(px(14.))
                .py(px(10.))
                .rounded(px(14.))
                .bg(palette.elevated)
                .border_1()
                .border_color(palette.border)
                .text_size(px(14.))
                .line_height(px(21.))
                .text_color(palette.fg)
                .children(bubble_children),
        )
        .into_any_element()
}

/// Renders the `1.5px` bordered vertical WorkRail container shared by live and fixture turns.
#[must_use]
pub(super) fn render_work_rail_shell(steps: Vec<AnyElement>, palette: HarnPalette) -> AnyElement {
    v_flex()
        .w_full()
        .ml(px(2.))
        .pl_3()
        .gap(px(2.))
        .border_l(px(1.5))
        .border_color(palette.border_strong)
        .children(steps)
        .into_any_element()
}

/// Renders a chevron icon reflecting expanded vs collapsed disclosure state.
#[must_use]
pub(super) fn render_chevron(open: bool, size_px: f32, color: Hsla) -> AnyElement {
    Icon::new(if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    })
    .size(px(size_px))
    .text_color(color)
    .into_any_element()
}

/// Renders the `18x18` rounded `A`/`M`/`D`/`R` edit badge.
#[must_use]
pub(super) fn render_edit_badge(
    kind: EditBadgeKind,
    palette: HarnPalette,
    mono_font: SharedString,
) -> AnyElement {
    let (bg, fg) = kind.colors(palette);
    h_flex()
        .size(px(18.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(4.))
        .bg(bg)
        .font_family(mono_font)
        .text_size(px(10.5))
        .font_semibold()
        .text_color(fg)
        .child(kind.short_code())
        .into_any_element()
}

/// Renders compact mono `+add −del` counts when at least one counter is non-zero.
#[must_use]
pub(super) fn render_diff_stat_pair(
    additions: usize,
    deletions: usize,
    palette: HarnPalette,
    mono_font: SharedString,
) -> Option<AnyElement> {
    if additions == 0 && deletions == 0 {
        return None;
    }
    Some(
        h_flex()
            .flex_shrink_0()
            .gap(px(6.))
            .font_family(mono_font)
            .text_size(px(11.5))
            .when(additions > 0, |row| {
                row.child(
                    div()
                        .text_color(palette.diff_add_fg)
                        .child(format!("+{additions}")),
                )
            })
            .when(deletions > 0, |row| {
                row.child(
                    div()
                        .text_color(palette.diff_del_fg)
                        .child(format!("−{deletions}")),
                )
            })
            .into_any_element(),
    )
}

/// Renders the `ReportedEdits` accordion card shell with elevated header bar and optional right
/// action slot (populated for Diff review in fixture and future review panes).
#[must_use]
pub(super) fn reported_edits_card_shell(
    open: bool,
    header_left: AnyElement,
    header_right: Option<AnyElement>,
    body: Option<AnyElement>,
    palette: HarnPalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .rounded(px(9.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.canvas)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .justify_between()
                .bg(palette.elevated)
                .when(open, |h| h.border_b_1().border_color(palette.border))
                .child(header_left)
                .children(header_right),
        )
        .children(body)
        .into_any_element()
}

/// Renders the shared `24px` turn footer with left controls/metrics and right hover actions.
#[must_use]
pub(super) fn render_turn_footer_shell(
    left: AnyElement,
    right: Option<AnyElement>,
    turn_group: SharedString,
    always_show_right: bool,
    palette: HarnPalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .h(px(24.))
        .justify_between()
        .gap_2()
        .text_size(px(11.5))
        .text_color(palette.fg_muted)
        .child(left)
        .when_some(right, |row, actions| {
            row.child(
                div()
                    .flex_shrink_0()
                    .when(!always_show_right, |el| {
                        el.opacity(0.).group_hover(turn_group, |s| s.opacity(1.))
                    })
                    .child(actions),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_formatters_match_web_thresholds() {
        assert_eq!(format_tokens_compact(0), "0");
        assert_eq!(format_tokens_compact(999), "999");
        assert_eq!(format_tokens_compact(1_240), "1.2k");
        assert_eq!(format_tokens_compact(100_400), "100k");
        assert_eq!(format_tokens_compact(1_250_000), "1.2M");

        assert_eq!(format_duration_compact(420), "420ms");
        assert_eq!(format_duration_compact(1_500), "1.5s");
        assert_eq!(format_duration_compact(2_000), "2s");
        assert_eq!(format_duration_compact(34_400), "34s");
        assert_eq!(format_duration_compact(120_000), "2m");
        assert_eq!(format_duration_compact(125_000), "2m 5s");

        assert_eq!(format_elapsed_sec(0), "0s");
        assert_eq!(format_elapsed_sec(59), "59s");
        assert_eq!(format_elapsed_sec(64), "1m 4s");
    }

    #[test]
    fn shell_wrapper_stripping_is_lossless() {
        assert_eq!(
            strip_shell_wrapper("/bin/zsh -lc 'cargo test -p harn-desktop'"),
            "cargo test -p harn-desktop"
        );
        assert_eq!(strip_shell_wrapper("bash -c \"ls -la\""), "ls -la");
        assert_eq!(
            strip_shell_wrapper("/bin/bash -c \"echo \\\"quoted\\\"\""),
            "/bin/bash -c \"echo \\\"quoted\\\"\""
        );
        assert_eq!(strip_shell_wrapper("rg foo src/"), "rg foo src/");
    }

    #[test]
    fn tool_step_summary_matches_protocol_categories() {
        let cmd = ToolCallInput::Command {
            command: "/bin/zsh -lc 'rg needle src/'".into(),
            cwd: None,
            description: None,
            actions: vec![CommandAction::Search {
                query: Some("needle".into()),
                path: Some("src/lib.rs".into()),
                command: Some("rg needle src/lib.rs".into()),
            }],
        };
        let summary = summarize_tool_step(ToolCallKind::CommandExecution, Some(&cmd), &[]);
        assert_eq!(summary.icon, ToolIconKind::Search);
        assert_eq!(summary.action, "Search");
        assert_eq!(summary.target, "needle · src/lib.rs");
        assert_eq!(
            summary.full_command.as_deref(),
            Some("rg needle src/lib.rs")
        );

        let edit = summarize_tool_step(
            ToolCallKind::FileChange,
            None,
            &[
                FileChangeEntry {
                    path: "apps/desktop/src/ui/theme.rs".into(),
                    change: FileChangeKind::Update { move_path: None },
                    diff: None,
                },
                FileChangeEntry {
                    path: "apps/desktop/src/ui/assets.rs".into(),
                    change: FileChangeKind::Update { move_path: None },
                    diff: None,
                },
                FileChangeEntry {
                    path: "apps/desktop/src/ui/markdown.rs".into(),
                    change: FileChangeKind::Update { move_path: None },
                    diff: None,
                },
            ],
        );
        assert_eq!(edit.icon, ToolIconKind::Edit);
        assert_eq!(edit.action, "Edit");
        assert_eq!(edit.target, "theme.rs, assets.rs");
        assert_eq!(edit.extra_count, 1);
    }

    #[test]
    fn edit_path_and_diff_stats_match_web_rules() {
        let same_dir = format_edit_row_path("src/old.rs", "src/new.rs");
        assert_eq!(same_dir.primary, "old.rs → new.rs");
        assert_eq!(same_dir.secondary, "src");

        let moved = format_edit_row_path("src/a/mod.rs", "src/b/mod.rs");
        assert_eq!(moved.primary, "mod.rs");
        assert_eq!(moved.secondary, "src/a → src/b");

        let diff = "--- a/foo.rs\n+++ b/foo.rs\n@@ -1,2 +1,3 @@\n-old\n+new1\n+new2\n ctx\n";
        assert_eq!(count_diff_stats(diff), (2, 1));
    }
}
