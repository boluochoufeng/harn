//! Binds destructive confirmation and dirty-worktree consent to a reviewed scope.

use super::{Form, Modal, RemovalTarget as Target, Submission, commands::reason};
use crate::catalog::{CatalogState, RemovalScope};
use crate::daemon::{DaemonStatusModel, Operation};
use crate::ui::HarnPalette;
use gpui_kit::component::{Disableable as _, checkbox::Checkbox, v_flex};
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div,
};
use harn_protocol::{
    ProjectRemoveParams, RemoveMode, RpcErrorKind, ThreadDeleteParams, WorkspaceChildPolicy,
    WorkspaceId, WorkspaceRemoveParams,
};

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
    changes: Option<String>,
    dirty: Option<Dirty>,
}

fn names(ids: &[WorkspaceId], c: &CatalogState) -> String {
    if ids.is_empty() {
        return "None".into();
    }
    ids.iter()
        .map(|id| {
            c.workspace(id)
                .map_or_else(|| id.to_string(), |w| format!("{} ({id})", w.name))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn notice(id: &'static str, text: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .aria_label(text.clone())
        .test_support()
        .rounded_md()
        .p_2()
        .bg(bg)
        .text_color(fg)
        .child(text)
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

    fn expected(&self, scope: &RemovalScope) -> Vec<WorkspaceId> {
        let mut ids = scope.ids();
        if let Target::Subtree(root) = &self.target {
            ids.retain(|id| id != root);
        }
        ids
    }

    fn differences(&self, old: &RemovalScope, actual: &[WorkspaceId], c: &CatalogState) -> String {
        let (added, removed) = old.difference(&self.expected(old), actual);
        let removed = removed
            .iter()
            .map(|(id, name)| format!("{} ({id})", name.unwrap_or("Unknown")))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Scope changed. Review and confirm again.\nAdded · {}\nRemoved · {}\nUpdated scope · {}",
            names(&added, c),
            if removed.is_empty() { "None" } else { &removed },
            names(actual, c)
        )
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
        if self.dirty.is_some() {
            "Force remove"
        } else if self.changes.is_some() {
            "Confirm updated scope"
        } else if matches!(self.target, Target::Thread(_)) {
            "Delete thread"
        } else {
            "Remove"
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
                            "{dirty_files} uncommitted or untracked files · {affected}. Force also removes locked worktrees and initialized submodules."
                        ),
                        authorized: false,
                    });
                }
                Outcome::Reviewed
            }
            _ => Outcome::Other,
        }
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
        let mut body = v_flex().w_full().gap_2();
        if let Target::Thread(id) = &self.target {
            let Some(t) = c.thread(id) else {
                return body.into_any_element();
            };
            let deletion = c.thread_deletion(id, status.synced.then_some(&status.locks));
            body = body.child(format!(
                "Permanently delete “{}” and its conversation history?",
                t.title
            ));
            if deletion.detached > 0 {
                let text = format!(
                    "{} child threads will be detached. {} nested workers will become top-level tabs.",
                    deletion.detached, deletion.promoted
                );
                body = body.child(notice(
                    "detached-threads",
                    text,
                    palette.decision_bg,
                    palette.decision_fg,
                ));
            }
            if deletion.undelivered > 0 {
                let text = format!(
                    "{} undelivered worker results will be lost.",
                    deletion.undelivered
                );
                body = body.child(notice(
                    "undelivered",
                    text,
                    palette.decision_bg,
                    palette.decision_fg,
                ));
            }
            if let Some(blocker) = deletion.blocker {
                let text = reason(blocker);
                body = body.child(notice(
                    "delete-blocker",
                    text,
                    palette.error_bg,
                    palette.error_fg,
                ));
            }
            return body.into_any_element();
        }
        let mut kept = "Original project folder and local branches".to_owned();
        match &self.target {
            Target::Project(id) => {
                if let Some(p) = c.projects.iter().find(|p| p.id == *id) {
                    body = body.child(format!("Remove project “{}” from Harn?", p.name));
                }
            }
            Target::Workspace(id) | Target::Subtree(id) => {
                let Some(w) = c.workspace(id) else {
                    return body.into_any_element();
                };
                let children = c.collect_descendant_workspaces(w);
                let subtree = matches!(self.target, Target::Subtree(_));
                if !children.is_empty() && !subtree {
                    kept.push_str(" · Child worktrees · ");
                    kept.push_str(
                        &children
                            .iter()
                            .map(|w| w.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                let id = id.clone();
                body = body.child(
                    Checkbox::new("remove-children")
                        .checked(subtree)
                        .disabled(busy)
                        .label("Also remove descendant worktrees")
                        .on_click(cx.listener(move |m, checked, w, cx| {
                            let Some(owner) = m.owner.upgrade() else {
                                return;
                            };
                            let target = if *checked {
                                Target::Subtree(id.clone())
                            } else {
                                Target::Workspace(id.clone())
                            };
                            if let Form::Remove(current) = &m.form
                                && let Some(mut next) =
                                    Self::new(target, owner.read(cx).daemon.status())
                            {
                                next.revision = current.revision + 1;
                                m.form = Form::Remove(next);
                                m.error = None;
                                m.cancel.focus(w, cx);
                                cx.notify();
                            }
                        })),
                );
            }
            Target::Thread(_) => unreachable!("thread confirmation has its own consequences"),
        }
        if let Some(text) = &self.changes {
            body = body.child(notice(
                "scope-changes",
                text.clone(),
                palette.decision_bg,
                palette.decision_fg,
            ));
        }
        if self.waiting_for_catalog {
            body = body.child("Waiting for the updated catalog before you can confirm.");
        }
        let summary = format!(
            "Permanently remove · Workspace records, threads and managed worktree directories\n{}\nKeep · {kept}",
            names(&self.scope.ids(), c)
        );
        body = body.child(
            div()
                .id("removal-scope")
                .aria_label(summary.clone())
                .test_support()
                .child(summary),
        );
        if let Some(dirty) = &self.dirty {
            body = body
                .child(notice(
                    "dirty-warning",
                    dirty.warning.clone(),
                    palette.error_bg,
                    palette.error_fg,
                ))
                .child(
                    Checkbox::new("force-consent")
                        .checked(dirty.authorized)
                        .disabled(busy || !status.synced)
                        .label("Discard these changes and force removal")
                        .on_click(cx.listener(|m, checked, _, cx| {
                            if let Form::Remove(r) = &mut m.form
                                && let Some(d) = &mut r.dirty
                            {
                                d.authorized = *checked;
                                cx.notify();
                            }
                        })),
                );
        }
        body.into_any_element()
    }
}
