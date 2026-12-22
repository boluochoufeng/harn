//! Browses daemon directories without resolving or trimming paths on the desktop host.

use super::{Form, Modal, Submission, field, input, optional};
use crate::daemon::Operation;
use crate::ui::HarnPalette;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div, px,
};
use harn_protocol::{FsListDirParams, FsListDirResult, ProjectAddParams};

enum Picker {
    Closed,
    Loading(Option<String>),
    Failed(Option<String>),
    Open(FsListDirResult),
}

/// Keeps the directory browser inside the registration form.
pub(super) struct ProjectForm {
    /// Preserves the exact path submitted to the daemon.
    pub(super) path: Entity<InputState>,
    /// Overrides the project name inferred from its directory.
    pub(super) name: Entity<InputState>,
    /// Overrides the default base for new worktrees.
    pub(super) base_ref: Entity<InputState>,
    /// Filters the current listing locally without another query.
    pub(super) filter: Entity<InputState>,
    picker: Picker,
    hidden: bool,
    version: u64,
}

impl ProjectForm {
    /// Starts with manual path entry and a closed browser.
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            path: field("Absolute project folder path", window, cx),
            name: field("Project name (optional)", window, cx),
            base_ref: field("Default base ref (optional)", window, cx),
            filter: field("Filter folders", window, cx),
            picker: Picker::Closed,
            hidden: false,
            version: 0,
        }
    }
    /// Invalidates outstanding listings without replacing the manual path.
    pub(super) fn close_picker(&mut self) {
        self.version += 1;
        self.picker = Picker::Closed;
    }

    fn path(&self, cx: &App) -> Option<String> {
        let path = self.path.read(cx).value();
        (!path.is_empty()).then(|| path.to_string())
    }

    /// Requires a path and an explicit choice from any open browser.
    pub(super) fn ready(&self, cx: &App) -> bool {
        self.path(cx).is_some() && matches!(self.picker, Picker::Closed)
    }

    /// Registers the chosen directory without modifying the projection.
    pub(super) fn submit(&self, modal: &Modal, cx: &mut Context<Modal>) -> Submission {
        if !self.ready(cx) {
            return None;
        }
        let params = ProjectAddParams {
            root_path: self.path(cx)?,
            name: optional(&self.name, cx),
            default_base_ref: optional(&self.base_ref, cx),
        };
        modal.request(
            Operation::Write,
            move |h| async move { h.project_add(&params).await.map(|r| Some(r.workspace.id)) },
            cx,
        )
    }

    /// Displays remote directory navigation and project details in one surface.
    pub(super) fn render(
        &self,
        busy: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> AnyElement {
        let mut body = v_flex()
            .w_full()
            .gap_2()
            .child("Local folder or Git repository")
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(input("project-path", &self.path, busy)),
                    )
                    .child(
                        Button::new("browse")
                            .label(if matches!(self.picker, Picker::Closed) {
                                "Browse…"
                            } else {
                                "Close browser"
                            })
                            .disabled(busy)
                            .on_click(cx.listener(|m, _, window, cx| {
                                if let Form::Add(p) = &mut m.form {
                                    if matches!(p.picker, Picker::Closed) {
                                        let path = p.path(cx);
                                        m.browse(path, window, cx);
                                    } else {
                                        m.task = None;
                                        m.error = None;
                                        p.close_picker();
                                        cx.notify();
                                    }
                                }
                            })),
                    ),
            )
            .child(input("project-name", &self.name, busy))
            .child(input("project-base-ref", &self.base_ref, busy));
        if matches!(self.picker, Picker::Closed) {
            return body.into_any_element();
        }
        let parent = match &self.picker {
            Picker::Open(dir) => dir.parent_path.clone(),
            _ => None,
        };
        body = body.child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("home")
                        .compact()
                        .label("Home")
                        .disabled(busy)
                        .on_click(cx.listener(|m, _, w, cx| m.browse(None, w, cx))),
                )
                .child(
                    Button::new("parent")
                        .compact()
                        .label("Parent")
                        .disabled(busy || parent.is_none())
                        .on_click(cx.listener(move |m, _, w, cx| m.browse(parent.clone(), w, cx))),
                )
                .child(
                    Checkbox::new("hidden")
                        .label("Show hidden")
                        .checked(self.hidden)
                        .disabled(busy)
                        .on_click(cx.listener(|m, hidden, w, cx| {
                            if let Form::Add(p) = &mut m.form {
                                p.hidden = *hidden;
                                let path = match &p.picker {
                                    Picker::Open(dir) => Some(dir.current_path.clone()),
                                    Picker::Loading(path) | Picker::Failed(path) => path.clone(),
                                    Picker::Closed => return,
                                };
                                m.browse(path, w, cx);
                            }
                        })),
                ),
        );
        if matches!(self.picker, Picker::Loading(_)) {
            body = body.child("Loading folders…");
        }
        let Picker::Open(dir) = &self.picker else {
            return body.into_any_element();
        };
        let mut crumbs = h_flex().id("breadcrumbs").w_full().overflow_x_scroll();
        if dir.current_path.starts_with('/') && dir.current_path != "/" {
            crumbs = crumbs.child(
                Button::new("crumb-root")
                    .compact()
                    .ghost()
                    .label("/")
                    .disabled(busy)
                    .on_click(cx.listener(|m, _, w, cx| m.browse(Some("/".into()), w, cx))),
            );
        }
        for (i, part) in dir
            .current_path
            .match_indices('/')
            .map(|(i, _)| i)
            .filter(|i| *i > 0)
            .chain([dir.current_path.len()])
            .enumerate()
        {
            let path = dir.current_path[..part].to_owned();
            let label = path.rsplit('/').next().unwrap_or_default();
            crumbs = crumbs.child(
                Button::new(format!("crumb-{i}"))
                    .compact()
                    .ghost()
                    .label(format!("/{label}"))
                    .disabled(busy)
                    .on_click(cx.listener(move |m, _, w, cx| m.browse(Some(path.clone()), w, cx))),
            );
        }
        let filter = self.filter.read(cx).value().to_lowercase();
        let rows = dir
            .entries
            .iter()
            .filter(|e| e.name.to_lowercase().contains(&filter))
            .map(|entry| {
                let path = entry.path.clone();
                let label = format!(
                    "{}{}",
                    entry.name,
                    if entry.is_git_repo { "   · Git" } else { "" }
                );
                div()
                    .id(format!("folder-{path}"))
                    .aria_label(label.clone())
                    .test_support()
                    .w_full()
                    .py_1()
                    .px_2()
                    .truncate()
                    .rounded_md()
                    .child(label)
                    .when(!busy, |row| {
                        row.cursor_pointer()
                            .hover(move |s| s.bg(palette.hover))
                            .on_click(
                                cx.listener(move |m, _, w, cx| m.browse(Some(path.clone()), w, cx)),
                            )
                    })
            });
        body.child(crumbs)
            .child(input("folder-filter", &self.filter, busy))
            .child(
                v_flex()
                    .id("folder-entries")
                    .w_full()
                    .max_h(px(148.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when(dir.truncated, |el| {
                el.child("Only part of this directory is shown. Enter an exact path above.")
            })
            .child(
                Button::new("use-folder")
                    .disabled(busy)
                    .label(if dir.is_git_repo {
                        "Use this Git repository"
                    } else {
                        "Use this folder"
                    })
                    .on_click(cx.listener(|m, _, window, cx| {
                        if let Form::Add(p) = &mut m.form
                            && let Picker::Open(dir) = &p.picker
                        {
                            p.path.update(cx, |s, cx| {
                                s.set_value(dir.current_path.clone(), window, cx)
                            });
                            p.picker = Picker::Closed;
                            cx.notify();
                        }
                    })),
            )
            .into_any_element()
    }
}

impl Modal {
    fn browse(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Form::Add(p) = &self.form else { return };
        let params = FsListDirParams {
            path: path.clone(),
            show_hidden: p.hidden,
        };
        let Some(rx) = self.request(
            Operation::Query,
            move |h| async move { h.fs_list_dir(&params).await },
            cx,
        ) else {
            return;
        };
        let Form::Add(p) = &mut self.form else { return };
        p.filter.update(cx, |s, cx| s.set_value("", window, cx));
        p.picker = Picker::Loading(path.clone());
        p.version += 1;
        let version = p.version;
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update(cx, |m, cx| {
                if m.current(cx)
                    && let Form::Add(p) = &mut m.form
                    && p.version == version
                {
                    p.picker = match result {
                        Ok(dir) => Picker::Open(dir),
                        Err(err) => {
                            m.error = Some(format!("Cannot open folder. {err}"));
                            Picker::Failed(path)
                        }
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}
