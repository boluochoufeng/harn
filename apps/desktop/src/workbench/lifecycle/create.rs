//! Checks worktree bases and resolves branch conflicts against known daemon paths.

use super::{
    Form, Modal, PaletteCommand, ProjectId, Submission, WorkspaceId, field, input, optional,
};
use crate::catalog::CatalogState;
use crate::daemon::{DaemonStatusModel, Operation};
use crate::ui::HarnPalette;
use gpui_kit::component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::InputState,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div,
};
use harn_protocol::{
    RpcErrorKind, WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreatePreflightParams,
    WorkspaceCreatePreflightResult as Check,
};
use std::time::Duration;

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

impl Create {
    /// Starts with a new branch and optional parent worktree.
    pub(super) fn new(
        project: ProjectId,
        parent: Option<WorkspaceId>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        Self {
            project,
            parent,
            name: field("Workspace name (optional)", window, cx),
            branch: field("Branch name", window, cx),
            base: field("Base ref (optional)", window, cx),
            existing: false,
            advanced: false,
            version: 0,
            check: None,
            conflict: None,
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

    fn message(&self) -> String {
        match &self.check {
            None => "Checking project and base…".into(),
            Some(Err(err)) => err.clone(),
            Some(Ok(check)) => match check {
                Check::Ready { resolved_base_ref } => format!("Base · {resolved_base_ref}"),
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
        }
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
        let project = c
            .projects
            .iter()
            .find(|p| p.id == self.project)
            .map_or("", |p| p.name.as_str());
        let context = self
            .parent
            .as_ref()
            .and_then(|p| c.workspace(p))
            .map_or_else(|| project.to_owned(), |w| format!("{project} / {}", w.name));
        let message = self.message();
        let mut body = v_flex()
            .w_full()
            .gap_2()
            .child(context)
            .child(input("workspace-name", &self.name, busy))
            .when(self.parent.is_none(), |el| {
                el.child(
                    Checkbox::new("existing-branch")
                        .label("Use an existing branch")
                        .checked(self.existing)
                        .disabled(busy)
                        .on_click(cx.listener(|m, existing, _, cx| {
                            if let Form::Create(c) = &mut m.form {
                                c.existing = *existing;
                                c.conflict = None;
                                m.error = None;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(if self.existing {
                "Branch required · Base ref is only used for Diff."
            } else {
                "New branch · Leave blank to generate a name."
            })
            .child(input("branch-name", &self.branch, busy))
            .child(
                h_flex().child(
                    Button::new("advanced")
                        .ghost()
                        .compact()
                        .label(if self.advanced {
                            "Hide advanced options"
                        } else {
                            "Advanced options"
                        })
                        .on_click(cx.listener(|m, _, _, cx| {
                            if let Form::Create(c) = &mut m.form {
                                c.advanced = !c.advanced;
                                cx.notify();
                            }
                        })),
                ),
            )
            .when(self.advanced, |el| {
                el.child(input("base-ref", &self.base, busy))
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("preflight")
                            .aria_label(message.clone())
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .child(message),
                    )
                    .when(self.check.is_some(), |el| {
                        el.child(
                            Button::new("retry-preflight")
                                .compact()
                                .label("Check again")
                                .disabled(busy || !status.synced)
                                .on_click(cx.listener(|m, _, w, cx| m.preflight(w, cx))),
                        )
                    }),
            );
        if let Some(path) = &self.conflict {
            let target = normalized(path);
            let mut conflict = v_flex()
                .w_full()
                .gap_2()
                .rounded_md()
                .p_2()
                .bg(palette.decision_bg)
                .text_color(palette.decision_fg)
                .child(format!("Branch already in use at {path}"));
            if let Some(w) = c
                .workspaces
                .iter()
                .filter(|w| !target.is_empty() && normalized(&w.path) == target)
                .min_by_key(|w| w.project_id != self.project)
            {
                let id = w.id.clone();
                conflict = conflict.child(
                    h_flex().child(
                        Button::new("jump-conflict")
                            .compact()
                            .label("Jump to workspace")
                            .disabled(busy)
                            .on_click(cx.listener(move |m, _, w, cx| {
                                m.finish(Some(PaletteCommand::Workspace(id.clone())), w, cx)
                            })),
                    ),
                );
            }
            body = body.child(conflict);
        }
        body.into_any_element()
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
    pub(super) fn preflight(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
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
        self.task = Some(cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update(cx, |m, cx| {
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
                    cx.notify();
                }
            });
        }));
    }
}
