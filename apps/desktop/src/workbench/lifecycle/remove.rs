//! Binds destructive confirmation and dirty-worktree consent to a reviewed scope.

use super::{
    Form, Modal, RemovalTarget as Target, Submission, choice, commands::reason, warning_heading,
};
use crate::catalog::{CatalogState, RemovalScope};
use crate::daemon::{DaemonStatusModel, Operation};
use crate::ui::{HarnFonts, HarnPalette};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{RadioGroup, StyledExt as _};
use gpui_kit::component::{Disableable as _, Icon, checkbox::Checkbox, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{
    ProjectRemoveParams, RemoveMode, RpcErrorKind, ThreadDeleteParams, ThreadId,
    WorkspaceChildPolicy, WorkspaceId, WorkspaceRemoveParams,
};

/// Matches Web's review width for project and workspace removal.
const DIALOG_WIDTH_REMOVAL_PX: f32 = 480.0;
/// Keeps the shorter thread confirmation at Web's default dialog width.
const DIALOG_WIDTH_THREAD_PX: f32 = 460.0;

/// Routes a structured deletion failure to its owning dialog.
pub(super) enum Outcome {
    Dismiss,
    Reviewed,
    Other,
}

struct Dirty {
    warning: String,
    authorized: bool,
}

/// Tracks the reviewed members separately from the in-flight submission.
pub(super) struct Removal {
    target: Target,
    scope: RemovalScope,
    submitted: Option<(RemovalScope, u64)>,
    waiting_for_catalog: bool,
    revision: u64,
    changes: Option<[String; 3]>,
    dirty: Option<Dirty>,
}

fn names(ids: &[WorkspaceId], c: &CatalogState) -> String {
    if ids.is_empty() {
        return "None".into();
    }
    ids.iter()
        .map(|id| {
            c.workspace(id)
                .map_or_else(|| id.as_str(), |w| w.name.as_str())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn heading(title: &'static str, palette: HarnPalette) -> Div {
    div()
        .font_semibold()
        .text_size(px(12.5))
        .text_color(palette.fg)
        .child(title)
}

fn consequence(title: &'static str, palette: HarnPalette) -> Div {
    v_flex()
        .rounded(px(8.))
        .bg(palette.elevated)
        .border_1()
        .border_color(palette.border)
        .p_3()
        .gap_1p5()
        .text_size(px(12.))
        .text_color(palette.fg_2)
        .child(heading(title, palette))
}

impl Removal {
    /// Freezes the initial target and the names visible to the user.
    pub(super) fn new(target: Target, status: &DaemonStatusModel) -> Option<Self> {
        let scope = status.catalog.as_ref()?.scope(target.clone())?;
        Some(Self {
            target,
            scope,
            submitted: None,
            waiting_for_catalog: false,
            revision: 0,
            changes: None,
            dirty: None,
        })
    }

    /// Sizes the review for the selected kind of removal.
    pub(super) fn dialog_width(&self) -> Pixels {
        px(match self.target {
            Target::Thread(_) => DIALOG_WIDTH_THREAD_PX,
            _ => DIALOG_WIDTH_REMOVAL_PX,
        })
    }

    /// Identifies the target from the current catalog without changing the reviewed scope.
    pub(super) fn dialog_title(&self, catalog: Option<&CatalogState>) -> String {
        match &self.target {
            Target::Project(id) => catalog
                .and_then(|c| c.projects.iter().find(|p| p.id == *id))
                .map_or_else(
                    || "Remove Project".into(),
                    |p| format!("Remove project {}", p.name),
                ),
            Target::Workspace(id) | Target::Subtree(id) => {
                catalog.and_then(|c| c.workspace(id)).map_or_else(
                    || "Remove Workspace".into(),
                    |w| format!("Remove workspace {}", w.name),
                )
            }
            Target::Thread(_) => "Delete thread".into(),
        }
    }

    fn expected(&self, scope: &RemovalScope) -> Vec<WorkspaceId> {
        let mut ids = scope.ids();
        if let Target::Subtree(root) = &self.target {
            ids.retain(|id| id != root);
        }
        ids
    }

    fn differences(
        &self,
        old: &RemovalScope,
        actual: &[WorkspaceId],
        c: &CatalogState,
    ) -> [String; 3] {
        let (added, removed) = old.difference(&self.expected(old), actual);
        let removed = removed
            .iter()
            .map(|(id, name)| name.unwrap_or_else(|| id.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        [
            format!("Added · {}", names(&added, c)),
            format!(
                "Removed · {}",
                if removed.is_empty() { "None" } else { &removed }
            ),
            format!("Updated scope · {}", names(actual, c)),
        ]
    }

    /// Revokes consent on membership changes and reports whether the target survives.
    pub(super) fn refresh(&mut self, status: &DaemonStatusModel) -> bool {
        let Some(c) = status.catalog.as_deref() else {
            return false;
        };
        let Some(next) = c.scope(self.target.clone()) else {
            return false;
        };
        if !next.same_members(&self.scope) {
            self.changes = Some(self.differences(&self.scope, &self.expected(&next), c));
            self.revision += 1;
            self.waiting_for_catalog = false;
            self.scope = next;
            self.dirty = None;
        }
        true
    }

    /// Rejects confirmation clicks painted for an earlier membership.
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    /// Checks live blockers and any required consent before submission.
    pub(super) fn enabled(&self, status: &DaemonStatusModel) -> bool {
        status.synced
            && !self.waiting_for_catalog
            && self.dirty.as_ref().is_none_or(|d| d.authorized)
            && status
                .catalog
                .as_deref()
                .and_then(|c| self.scope.revalidated(c, &status.locks))
                .is_some_and(|s| !status.locks.conflicts(&s))
    }

    /// Distinguishes initial, revised and forced confirmation actions.
    pub(super) fn label(&self) -> &'static str {
        match self.target {
            Target::Thread(_) => "Delete thread",
            Target::Project(_) if self.dirty.is_some() => "Force remove project",
            _ if self.dirty.is_some() => "Force remove",
            _ if self.changes.is_some() => "Confirm updated scope",
            Target::Project(_) => "Remove project",
            Target::Workspace(_) | Target::Subtree(_) => "Remove workspace",
        }
    }

    /// Sends only the reviewed workspace IDs required by the selected policy.
    pub(super) fn submit(&self, m: &Modal, cx: &mut Context<Modal>) -> Submission {
        let remove_mode = if self.dirty.as_ref().is_some_and(|d| d.authorized) {
            RemoveMode::Force
        } else {
            RemoveMode::Safe
        };
        let op = Operation::Remove(self.scope.clone());
        let expected = self.expected(&self.scope);
        match self.target.clone() {
            Target::Project(project_id) => m.request(
                op,
                move |h| async move {
                    h.project_remove(&ProjectRemoveParams {
                        project_id,
                        remove_mode,
                        expected_workspace_ids: expected,
                    })
                    .await
                    .map(|_| None)
                },
                cx,
            ),
            Target::Workspace(workspace_id) | Target::Subtree(workspace_id) => {
                let child_policy = if matches!(self.target, Target::Subtree(_)) {
                    WorkspaceChildPolicy::RemoveChildren {
                        expected_descendant_ids: expected,
                    }
                } else {
                    WorkspaceChildPolicy::KeepChildren
                };
                m.request(
                    op,
                    move |h| async move {
                        h.workspace_remove(&WorkspaceRemoveParams {
                            workspace_id,
                            remove_mode,
                            child_policy,
                        })
                        .await
                        .map(|_| None)
                    },
                    cx,
                )
            }
            Target::Thread(thread_id) => m.request(
                op,
                move |h| async move {
                    h.thread_delete(&ThreadDeleteParams { thread_id })
                        .await
                        .map(|_| None)
                },
                cx,
            ),
        }
    }

    /// Retains the submitted names and consumes any force authorization.
    pub(super) fn submitted(&mut self) {
        self.submitted = Some((self.scope.clone(), self.revision));
        self.dirty = None;
    }

    /// Converts daemon scope and dirty-worktree errors into fresh review requirements.
    pub(super) fn failure(&mut self, kind: &RpcErrorKind, status: &DaemonStatusModel) -> Outcome {
        let Some(c) = status.catalog.as_deref() else {
            return Outcome::Dismiss;
        };
        let Some((sent, submitted_revision)) = self.submitted.take() else {
            return Outcome::Other;
        };
        match kind {
            RpcErrorKind::NotFound => Outcome::Dismiss,
            RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids,
            } => {
                self.dirty = None;
                // A newer projection wins even if membership has returned to the submitted set.
                if self.revision == submitted_revision {
                    self.waiting_for_catalog = sent.same_members(&self.scope);
                    self.changes = Some(self.differences(&sent, actual_workspace_ids, c));
                }
                self.revision += 1;
                Outcome::Reviewed
            }
            RpcErrorKind::DirtyWorkspace {
                dirty_files,
                dirty_workspace_ids,
            } if !matches!(self.target, Target::Thread(_)) => {
                if self.revision == submitted_revision {
                    let affected = if dirty_workspace_ids.is_empty() {
                        "Affected workspaces not specified".to_owned()
                    } else {
                        names(dirty_workspace_ids, c)
                    };
                    self.dirty = Some(Dirty {
                        warning: format!(
                            "{dirty_files} uncommitted or untracked files · {affected}."
                        ),
                        authorized: false,
                    });
                }
                Outcome::Reviewed
            }
            _ => Outcome::Other,
        }
    }

    fn thread_review(
        id: &ThreadId,
        c: &CatalogState,
        status: &DaemonStatusModel,
        palette: HarnPalette,
    ) -> Div {
        let Some(t) = c.thread(id) else {
            return div();
        };
        let deletion = c.thread_deletion(id, status.synced.then_some(&status.locks));
        let notice = |id: &'static str, text: SharedString, icon, bg, border, fg| {
            h_flex()
                .id(id)
                .aria_label(text.clone())
                .test_support()
                .rounded(px(8.))
                .p_3()
                .gap_2()
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_size(px(12.))
                .text_color(fg)
                .child(Icon::new(icon).size(px(14.)).text_color(fg).flex_shrink_0())
                .child(div().flex_1().min_w_0().child(text))
        };
        let deleted =
            "Messages, event history, queue records, and worker batches dispatched by this thread.";
        let kept = "Workspace files, Git branches, and diff annotations. Links back to this thread will be cleared.";
        v_flex()
            .w_full()
            .gap_3()
            .child(div().text_size(px(13.)).text_color(palette.fg).child(format!(
                "Permanently delete “{}”? This cannot be undone.", t.title
            )))
            .child(consequence("Will be permanently deleted", palette)
                .child(deleted))
            .child(consequence("Will be kept", palette)
                .child(kept)
                .when(deletion.detached > 0, |card| {
                    let text = format!(
                        "{} child threads will be detached. {} nested workers will become top-level tabs.",
                        deletion.detached, deletion.promoted
                    );
                    card.child(div()
                        .id("detached-threads")
                        .aria_label(text.clone())
                        .test_support()
                        .text_color(palette.decision_fg)
                        .child(text))
                }))
            .when(deletion.undelivered > 0, |body| {
                body.child(notice(
                    "undelivered",
                    format!("{} undelivered worker results will be lost.", deletion.undelivered).into(),
                    LucideIcon::TriangleAlert,
                    palette.decision_bg, palette.decision_bd, palette.decision_fg,
                ))
            })
            .when_some(deletion.blocker, |body, blocker| {
                body.child(notice(
                    "delete-blocker", reason(blocker).into(), LucideIcon::CircleAlert,
                    palette.error_bg, palette.error_bd, palette.error_fg,
                ))
            })
    }

    fn child_policy(
        &self,
        root: &WorkspaceId,
        count: usize,
        names: &str,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> impl IntoElement {
        let option = |id, label: &'static str, caption: SharedString, target: Target| {
            let selected = self.target == target;
            let select = cx.listener(move |m, _, window, cx| {
                let Some(owner) = m.owner.upgrade() else {
                    return;
                };
                if !m.submitting
                    && let Form::Remove(current) = &m.form
                    && current.target != target
                    && let Some(mut next) =
                        Self::new(target.clone(), owner.read(cx).daemon.status())
                {
                    next.revision = current.revision + 1;
                    m.form = Form::Remove(next);
                    m.error = None;
                    m.cancel.focus(window, cx);
                    cx.notify();
                }
            });
            choice(id, label, selected, busy, palette, select)
                .h_flex()
                .items_start()
                .gap_2()
                .rounded(px(6.))
                .p_1p5()
                .child(
                    h_flex()
                        .justify_center()
                        .flex_shrink_0()
                        .mt_0p5()
                        .size(px(14.))
                        .rounded_full()
                        .border_1()
                        .border_color(if selected {
                            palette.ink_bg
                        } else {
                            palette.fg_muted
                        })
                        .when(selected, |dot| {
                            dot.child(div().size(px(8.)).rounded_full().bg(palette.ink_bg))
                        }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().font_medium().text_color(palette.fg).child(label))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.fg_muted)
                                .child(caption),
                        ),
                )
        };
        RadioGroup::new("child-policy")
            .aria_label("Child workspace policy")
            .v_flex()
            .rounded(px(8.))
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.border)
            .p_2p5()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.5))
                            .text_color(palette.fg)
                            .font_semibold()
                            .child(format!("Child workspaces ({count})")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(HarnFonts::global(cx).mono)
                            .text_size(px(11.5))
                            .text_color(palette.fg_muted)
                            .child(names.to_owned()),
                    ),
            )
            .child(option(
                "keep-children",
                "Detach children",
                "Keep descendant workspaces and promote direct children to top-level.".into(),
                Target::Workspace(root.clone()),
            ))
            .child(option(
                "remove-children",
                "Remove all descendants",
                format!("Also remove {count} descendant workspace(s) and their managed worktrees.")
                    .into(),
                Target::Subtree(root.clone()),
            ))
    }

    fn dirty_card(dirty: &Dirty, disabled: bool, palette: HarnPalette, cx: &Context<Modal>) -> Div {
        v_flex()
            .rounded(px(8.))
            .bg(palette.error_bg)
            .border_1()
            .border_color(palette.error_bd)
            .p_3()
            .gap_2()
            .child(warning_heading(
                "Uncommitted changes detected",
                palette.error_fg,
            ))
            .child(
                div()
                    .id("dirty-warning")
                    .aria_label(dirty.warning.clone())
                    .test_support()
                    .text_size(px(12.5))
                    .text_color(palette.fg)
                    .child(dirty.warning.clone()),
            )
            .child(
                Checkbox::new("force-consent")
                    .checked(dirty.authorized)
                    .disabled(disabled)
                    .label("Discard uncommitted changes and force removal")
                    .on_click(cx.listener(|m, checked, _, cx| {
                        if let Form::Remove(r) = &mut m.form
                            && let Some(d) = &mut r.dirty
                        {
                            d.authorized = *checked;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(palette.error_fg)
                    .child(
                        "Force removal also overrides locked worktrees and initialized submodules.",
                    ),
            )
    }

    /// Lists consequences, blockers and any outstanding review requirements.
    pub(super) fn render(
        &self,
        status: &DaemonStatusModel,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> AnyElement {
        let Some(c) = status.catalog.as_deref() else {
            return div().into_any_element();
        };
        if let Target::Thread(id) = &self.target {
            return Self::thread_review(id, c, status, palette).into_any_element();
        }
        let mut body = v_flex()
            .w_full()
            .gap_3()
            .when_some(self.changes.as_ref(), |body, lines| {
                body.child(
                    v_flex()
                        .id("scope-changes")
                        .aria_label(lines.join("\n"))
                        .test_support()
                        .rounded(px(8.))
                        .bg(palette.decision_bg)
                        .border_1()
                        .border_color(palette.decision_bd)
                        .text_color(palette.decision_fg)
                        .text_size(px(12.))
                        .p_3()
                        .gap_1p5()
                        .child(warning_heading(
                            "Scope changed — review before confirming",
                            palette.decision_fg,
                        ))
                        .children(lines.iter().cloned()),
                )
            })
            .when(self.waiting_for_catalog, |body| {
                body.child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.fg_muted)
                        .child("Waiting for the updated catalog before you can confirm."),
                )
            });
        let fonts = HarnFonts::global(cx);
        let mono = |text: String| {
            div()
                .font_family(fonts.mono.clone())
                .text_size(px(11.5))
                .child(text)
        };
        let deleted = consequence("Will be permanently deleted", palette);
        let mut kept = v_flex()
            .px_3()
            .py_1()
            .gap_1()
            .text_size(px(12.))
            .text_color(palette.fg_2)
            .child(heading("Will be kept", palette));
        let ids = self.scope.ids();
        let scope = names(&ids, c);
        let mut kept_detail = String::new();
        let (worktrees, records) = match &self.target {
            Target::Thread(_) => unreachable!("thread confirmation has its own consequences"),
            Target::Project(id) => {
                let Some(p) = c.projects.iter().find(|p| p.id == *id) else {
                    return div().into_any_element();
                };
                let managed = ids
                    .iter()
                    .filter_map(|id| c.workspace(id))
                    .filter(|w| w.vcs_kind.is_managed_worktree())
                    .count();
                kept_detail = format!("Project folder · {}", p.root_path);
                kept = kept.child(mono(kept_detail.clone()));
                let count = ids.len();
                (
                    format!("Managed Git worktree directories on disk ({managed} known)."),
                    format!(
                        "Harn will stop active sessions and delete records for all {count} workspace(s), including threads, diff annotations, checkpoints, and artifact index records."
                    ),
                )
            }
            Target::Workspace(id) | Target::Subtree(id) => {
                let Some(w) = c.workspace(id) else {
                    return div().into_any_element();
                };
                let children = c.collect_descendant_workspaces(w);
                let subtree = matches!(self.target, Target::Subtree(_));
                if !children.is_empty() {
                    let names = children
                        .iter()
                        .map(|w| w.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    body = body.child(self.child_policy(
                        id,
                        children.len(),
                        &names,
                        busy,
                        palette,
                        cx,
                    ));
                    if !subtree {
                        kept_detail = format!("Child worktrees · {names}");
                        kept = kept
                            .child("All descendants. Direct children become top-level workspaces.")
                            .child(mono(names));
                    }
                }
                let path = if subtree && !children.is_empty() {
                    format!("{} and all managed descendant worktree directories", w.path)
                } else {
                    w.path.clone()
                };
                (path, "Harn will stop active sessions and delete the selected workspace records, including threads, diff annotations, checkpoints, and artifact index records.".into())
            }
        };
        let branches = "Local Git branches and external files referenced by artifacts.";
        let summary = format!(
            "Will be permanently deleted · {worktrees}\n{records}\n{scope}\nWill be kept · {kept_detail}\n{branches}"
        );
        let deleted = match self.target {
            Target::Project(_) => deleted.child(worktrees),
            _ => deleted.child(mono(worktrees)),
        };
        body.child(
            v_flex()
                .id("removal-scope")
                .aria_label(summary)
                .test_support()
                .gap_2()
                .child(deleted.child(records))
                .child(kept.child(branches)),
        )
        .when_some(self.dirty.as_ref(), |body, dirty| {
            body.child(Self::dirty_card(dirty, busy || !status.synced, palette, cx))
        })
        .into_any_element()
    }
}
