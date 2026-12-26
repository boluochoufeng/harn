//! Checks worktree bases and resolves branch conflicts against known daemon paths.

use super::{
    Form, Modal, PaletteCommand, ProjectId, Submission, WorkspaceId, advanced_button, choice,
    field, field_label, optional, text_input, warning_heading,
};
use crate::catalog::CatalogState;
use crate::daemon::{DaemonStatusModel, Operation};
use crate::ui::{HarnFonts, HarnPalette, render_spinning_icon};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{RadioGroup, StyledExt as _};
use gpui_kit::component::{
    Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Axis, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window, div, px,
};
use harn_protocol::{
    RpcErrorKind, WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreatePreflightParams,
    WorkspaceCreatePreflightResult as Check,
};
use std::time::Duration;

/// Matches the Web workspace dialog and keeps both branch options on one row.
const DIALOG_WIDTH_PX: f32 = 480.0;
/// Describes the daemon default until an existing branch is required.
const NEW_BRANCH_HINT: &str = "Auto-generated (harn-…)";

/// Coalesces base edits before asking the daemon to resolve a Git reference.
const BASE_DELAY: Duration = Duration::from_millis(300);

/// Owns project context, worktree settings and the latest base check.
pub(super) struct Create {
    project: ProjectId,
    parent: Option<WorkspaceId>,
    /// Accepts an optional display name for the workspace.
    pub(super) name: Entity<InputState>,
    /// Names the new or existing Git branch.
    pub(super) branch: Entity<InputState>,
    /// Overrides the daemon’s default starting reference.
    pub(super) base: Entity<InputState>,
    existing: bool,
    advanced: bool,
    version: u64,
    check: Option<Result<Check, String>>,
    /// Retains the daemon path while matching workspaces change.
    pub(super) conflict: Option<String>,
}

fn normalized(path: &str) -> String {
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    if path.starts_with('/') {
        format!("/{parts}")
    } else {
        parts
    }
}

fn default_base<'a>(
    catalog: Option<&'a CatalogState>,
    project: &ProjectId,
    parent: Option<&WorkspaceId>,
) -> &'a str {
    if let Some(w) = parent.and_then(|id| catalog?.workspace(id)) {
        return &w.branch_or_change;
    }
    catalog
        .and_then(|c| c.projects.iter().find(|p| p.id == *project))
        .map_or("main", |p| &p.default_base_ref)
}

impl Create {
    /// Starts with a new branch and optional parent worktree.
    pub(super) fn new(
        project: ProjectId,
        parent: Option<WorkspaceId>,
        catalog: Option<&CatalogState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let base = default_base(catalog, &project, parent.as_ref());
        let hint = if parent.is_some() {
            format!("Inherit ({base})")
        } else {
            format!("Default ({base})")
        };
        Self {
            project,
            parent,
            name: field("Defaults to branch name", window, cx),
            branch: field(NEW_BRANCH_HINT, window, cx),
            base: field(hint, window, cx),
            existing: false,
            advanced: false,
            version: 0,
            check: None,
            conflict: None,
        }
    }

    /// Returns the fixed width shared by both creation modes.
    pub(super) fn dialog_width(&self) -> Pixels {
        px(DIALOG_WIDTH_PX)
    }

    /// Names the live project or the branch supplying the parent worktree.
    pub(super) fn dialog_title(&self, catalog: Option<&CatalogState>) -> String {
        match &self.parent {
            Some(id) => catalog.and_then(|c| c.workspace(id)).map_or_else(
                || "Create Child Worktree".into(),
                |w| format!("Create child worktree from {}", w.branch_or_change),
            ),
            None => catalog
                .and_then(|c| c.projects.iter().find(|p| p.id == self.project))
                .map_or_else(
                    || "New Workspace".into(),
                    |p| format!("New isolated workspace in {}", p.name),
                ),
        }
    }

    fn summary(&self, catalog: &CatalogState, cx: &App) -> String {
        let base = match &self.check {
            Some(Ok(Check::Ready { resolved_base_ref })) => resolved_base_ref.clone(),
            _ => optional(&self.base, cx).unwrap_or_else(|| {
                default_base(Some(catalog), &self.project, self.parent.as_ref()).to_owned()
            }),
        };
        match (self.existing, optional(&self.branch, cx)) {
            (true, Some(branch)) => format!(
                "Creates an isolated worktree checking out existing branch {branch}. Diffs compare against {base}."
            ),
            (true, None) => {
                "Creates an isolated worktree checking out an existing local branch.".into()
            }
            (false, Some(branch)) => {
                format!("Creates an isolated worktree on new branch {branch} from {base}.")
            }
            (false, None) => format!("Creates an isolated worktree on a new branch from {base}."),
        }
    }

    /// Validates that the selected parent belongs to the requested project.
    pub(super) fn available(
        c: Option<&CatalogState>,
        id: &ProjectId,
        parent: Option<&WorkspaceId>,
    ) -> bool {
        c.is_some_and(|c| {
            c.projects.iter().any(|p| p.id == *id)
                && parent.is_none_or(|w| c.workspace(w).is_some_and(|w| w.project_id == *id))
        })
    }
    /// Checks that the creation context survived the latest projection.
    pub(super) fn valid(&self, status: &DaemonStatusModel) -> bool {
        Self::available(
            status.catalog.as_deref(),
            &self.project,
            self.parent.as_ref(),
        )
    }

    /// Requires a successful base check and any mandatory branch name.
    pub(super) fn ready(&self, cx: &App) -> bool {
        matches!(self.check, Some(Ok(Check::Ready { .. })))
            && (!self.existing || optional(&self.branch, cx).is_some())
    }

    /// Exposes a conflicting worktree path for navigation and reports whether handled.
    pub(super) fn failure(&mut self, kind: &RpcErrorKind) -> bool {
        if let RpcErrorKind::BranchInUse { conflict_path } = kind {
            self.conflict = Some(conflict_path.clone());
            true
        } else {
            false
        }
    }

    /// Sends a creation mode restricted by the selected parent.
    pub(super) fn submit(&self, m: &Modal, cx: &mut Context<Modal>) -> Submission {
        if !self.ready(cx) {
            return None;
        }
        let base_ref = optional(&self.base, cx);
        let branch_name = optional(&self.branch, cx);
        let mode = if self.existing && self.parent.is_none() {
            WorkspaceCreateMode::ExistingBranchWorktree {
                branch_name: branch_name?,
                base_ref,
            }
        } else {
            WorkspaceCreateMode::NewWorktree {
                branch_name,
                base_ref,
                parent_workspace_id: self.parent.clone(),
            }
        };
        let params = WorkspaceCreateParams {
            project_id: self.project.clone(),
            name: optional(&self.name, cx),
            mode,
        };
        m.request(
            Operation::Write,
            move |h| async move {
                h.workspace_create(&params)
                    .await
                    .map(|r| Some(r.workspace.id))
            },
            cx,
        )
    }

    fn preflight_message(&self) -> Option<String> {
        Some(match &self.check {
            None => "Checking project and base…".into(),
            Some(Err(err)) => err.clone(),
            Some(Ok(check)) => match check {
                Check::Ready { .. } => return None,
                Check::NotGitRepository => {
                    "Initialize a Git repository to create worktrees.".into()
                }
                Check::UnbornRepository => {
                    "Create the first commit before creating a worktree.".into()
                }
                Check::BaseRefNotFound { base_ref } => format!("Base ref not found · {base_ref}"),
                Check::InvalidBaseRef { base_ref, reason } => {
                    format!("Invalid base ref {base_ref} · {reason}")
                }
                Check::ParentHeadUnresolvable { reference } => {
                    format!("Cannot resolve parent HEAD · {reference}")
                }
                Check::ParentNotInRepository => {
                    "Parent worktree is outside this repository.".into()
                }
                _ => "Unsupported preflight result.".into(),
            },
        })
    }

    fn preflight_card(
        &self,
        disabled: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> Option<impl IntoElement> {
        let message = self.preflight_message()?;
        let (icon_el, fg, bg, border) = match &self.check {
            None => (
                render_spinning_icon(LucideIcon::LoaderCircle, px(14.), palette.fg_muted),
                palette.fg_muted,
                palette.elevated,
                palette.border,
            ),
            Some(Ok(_)) => (
                Icon::new(LucideIcon::TriangleAlert)
                    .size(px(14.))
                    .text_color(palette.decision_fg)
                    .flex_shrink_0()
                    .into_any_element(),
                palette.decision_fg,
                palette.decision_bg,
                palette.decision_bd,
            ),
            Some(Err(_)) => (
                Icon::new(LucideIcon::CircleAlert)
                    .size(px(14.))
                    .text_color(palette.error_fg)
                    .flex_shrink_0()
                    .into_any_element(),
                palette.error_fg,
                palette.error_bg,
                palette.error_bd,
            ),
        };
        let label = div()
            .id("preflight")
            .aria_label(message.clone())
            .test_support()
            .flex_1()
            .min_w_0()
            .child(message);
        Some(
            h_flex()
                .w_full()
                .gap_2()
                .rounded(px(8.))
                .px_3()
                .py_2()
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_size(px(12.))
                .text_color(fg)
                .child(icon_el)
                .child(label)
                .when(self.check.is_some(), |el| {
                    el.child(
                        Button::new("retry-preflight")
                            .ghost()
                            .xsmall()
                            .flex_shrink_0()
                            .label("Retry check")
                            .disabled(disabled)
                            .on_click(cx.listener(|m, _, w, cx| m.preflight(w, cx))),
                    )
                }),
        )
    }

    fn branch_mode(
        &self,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> impl IntoElement {
        let segment = |id, label: &'static str, existing| {
            let selected = self.existing == existing;
            let select = cx.listener(move |m, _, window, cx| {
                if let Form::Create(c) = &mut m.form {
                    c.existing = existing;
                    c.conflict = None;
                    m.error = None;
                    let hint = if existing {
                        "feat/existing-branch"
                    } else {
                        NEW_BRANCH_HINT
                    };
                    c.branch
                        .update(cx, |input, cx| input.set_placeholder(hint, window, cx));
                    cx.notify();
                }
            });
            choice(id, label, selected, busy, palette, select)
                .flex_1()
                .rounded(px(5.))
                .py_1()
                .text_center()
                .when(selected, |el| el.font_medium())
                .child(label)
        };
        RadioGroup::new("branch-mode")
            .axis(Axis::Horizontal)
            .aria_label("Branch mode")
            .h_flex()
            .w_full()
            .gap_1()
            .rounded(px(7.))
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.border)
            .p_1()
            .child(segment("new-branch", "New branch", false))
            .child(segment("existing-branch", "Existing local branch", true))
    }

    fn conflict_card(
        &self,
        path: &str,
        catalog: &CatalogState,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> impl IntoElement {
        let target = normalized(path);
        let mut card = v_flex()
            .w_full()
            .gap_2()
            .rounded(px(8.))
            .p_3()
            .bg(palette.decision_bg)
            .border_1()
            .border_color(palette.decision_bd)
            .text_size(px(11.5))
            .text_color(palette.decision_fg)
            .child(warning_heading(
                "Branch already in use",
                palette.decision_fg,
            ))
            .child(
                div()
                    .font_family(HarnFonts::global(cx).mono)
                    .child(format!("Conflict path: {path}")),
            );
        if let Some(w) = catalog
            .workspaces
            .iter()
            .filter(|w| !target.is_empty() && normalized(&w.path) == target)
            .min_by_key(|w| w.project_id != self.project)
        {
            let id = w.id.clone();
            card = card.child(
                h_flex().child(
                    Button::new("jump-conflict")
                        .primary()
                        .xsmall()
                        .label(format!("Jump to {}", w.name))
                        .disabled(busy)
                        .on_click(cx.listener(move |m, _, w, cx| {
                            m.finish(Some(PaletteCommand::Workspace(id.clone())), w, cx)
                        })),
                ),
            );
        } else {
            card = card.child(div().text_color(palette.fg_muted).child(
                "This branch is checked out outside Harn. Switch branches there or choose a different branch name."
            ));
        }
        card
    }

    fn advanced_fields(
        &self,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> impl IntoElement {
        let fonts = HarnFonts::global(cx);
        let branch_label = if self.existing {
            "Existing local branch"
        } else {
            "New branch name (optional)"
        };
        let base_label = if self.existing {
            "Base ref for diffs (optional)"
        } else {
            "Base ref (optional)"
        };
        let field = |id, label, input: Input| {
            v_flex()
                .w_full()
                .child(field_label(label, palette))
                .child(text_input(id, input.aria_label(label), busy))
        };
        let help = if self.existing {
            "Checks out this branch into a new worktree. Base ref below is only used for Diff comparisons."
        } else {
            "Leave blank to generate a branch name automatically."
        };
        v_flex()
            .w_full()
            .gap_3()
            .child(field(
                "workspace-name",
                "Workspace name (optional)",
                Input::new(&self.name),
            ))
            .when(self.parent.is_none(), |body| {
                body.child(self.branch_mode(busy, palette, cx))
            })
            .child(
                v_flex()
                    .items_start()
                    .child(field(
                        "branch-name",
                        branch_label,
                        Input::new(&self.branch).font_family(fonts.mono.clone()),
                    ))
                    .child(
                        div()
                            .mt_1()
                            .text_size(px(11.5))
                            .text_color(palette.fg_muted)
                            .child(help),
                    ),
            )
            .child(field(
                "base-ref",
                base_label,
                Input::new(&self.base).font_family(fonts.mono),
            ))
    }

    /// Shows preflight feedback and conflict navigation alongside editable settings.
    pub(super) fn render(
        &self,
        status: &DaemonStatusModel,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> AnyElement {
        let Some(c) = &status.catalog else {
            return div().into_any_element();
        };
        let summary = self.summary(c, cx);
        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .id("create-summary")
                    .aria_label(summary.clone())
                    .test_support()
                    .text_size(px(12.5))
                    .text_color(palette.fg_2)
                    .child(summary),
            )
            .children(self.preflight_card(busy || !status.synced, palette, cx))
            .child(
                h_flex().child(
                    advanced_button("advanced", self.advanced, palette)
                        .mt_0()
                        .disabled(busy)
                        .on_click(cx.listener(|m, _, _, cx| {
                            if let Form::Create(c) = &mut m.form {
                                c.advanced = !c.advanced;
                                cx.notify();
                            }
                        })),
                ),
            )
            .when(self.advanced, |body| {
                body.child(self.advanced_fields(busy, palette, cx))
            })
            .when_some(self.conflict.as_deref(), |body, path| {
                body.child(self.conflict_card(path, c, busy, palette, cx))
            })
            .into_any_element()
    }
}

impl Modal {
    /// Invalidates the previous result before starting the debounce timer.
    pub(super) fn schedule_preflight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Form::Create(c) = &mut self.form else {
            return;
        };
        c.version += 1;
        c.check = None;
        let version = c.version;
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(BASE_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if matches!(&this.form, Form::Create(c) if c.version == version) {
                    this.preflight(window, cx);
                }
            });
        }));
    }

    /// Resolves the current base and rejects superseded replies.
    pub(super) fn preflight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Form::Create(c) = &mut self.form else {
            return;
        };
        c.version += 1;
        c.check = None;
        let version = c.version;
        let params = WorkspaceCreatePreflightParams {
            project_id: c.project.clone(),
            parent_workspace_id: c.parent.clone(),
            base_ref: optional(&c.base, cx),
        };
        cx.notify();
        let Some(rx) = self.request(
            Operation::Query,
            move |h| async move { h.workspace_preflight_create(&params).await },
            cx,
        ) else {
            if let Form::Create(c) = &mut self.form {
                c.check = Some(Err("Check again after synchronization.".into()));
            }
            return;
        };
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update_in(cx, |m, window, cx| {
                if m.current(cx)
                    && let Form::Create(c) = &mut m.form
                    && version == c.version
                {
                    c.advanced |= matches!(
                        result,
                        Ok(Check::BaseRefNotFound { .. }
                            | Check::InvalidBaseRef { .. }
                            | Check::ParentHeadUnresolvable { .. })
                    );
                    c.check = Some(result.map_err(|err| err.to_string()));
                    if c.ready(cx)
                        && ![&c.name, &c.branch, &c.base]
                            .iter()
                            .any(|input| input.focus_handle(cx).is_focused(window))
                        && m.owner
                            .upgrade()
                            .is_some_and(|view| view.read(cx).daemon.status().synced)
                    {
                        m.confirm.focus(window, cx);
                    }
                    cx.notify();
                }
            });
        }));
    }
}
