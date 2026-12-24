//! Browses daemon directories without resolving or trimming paths on the desktop host.

use super::{Form, Modal, Submission, field, optional};
use crate::daemon::Operation;
use crate::ui::{HarnFonts, HarnPalette};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, px,
};
use harn_protocol::{FsDirEntry, FsListDirParams, FsListDirResult, ProjectAddParams};

/// Matches the Web dialog width for manual path entry.
const DIALOG_WIDTH_CLOSED_PX: f32 = 460.0;
/// Gives the directory browser the same space as the Web picker.
const DIALOG_WIDTH_BROWSER_PX: f32 = 540.0;
/// Reserves the Web form's fixed base-ref column beside the flexible display name.
const BASE_REF_COL_WIDTH_PX: f32 = 185.0;
/// Matches the Web list minimum so short listings retain clickable blank space.
const LIST_MIN_HEIGHT_PX: f32 = 120.0;
/// Caps the list at the Web picker's scroll threshold.
const LIST_MAX_HEIGHT_PX: f32 = 200.0;
/// Keeps each folder's click target at the Web row height even in long listings.
const ROW_HEIGHT_PX: f32 = 28.0;

enum Picker {
    Closed,
    Loading {
        path: Option<String>,
        previous: Option<FsListDirResult>,
    },
    Failed {
        path: Option<String>,
        error: String,
    },
    Open(FsListDirResult),
}

impl Picker {
    fn is_open(&self) -> bool {
        matches!(self, Self::Open(_))
    }

    fn target_path(&self) -> Option<String> {
        match self {
            Self::Open(dir) => Some(dir.current_path.clone()),
            Self::Loading { path, .. } | Self::Failed { path, .. } => path.clone(),
            Self::Closed => None,
        }
    }

    fn take_listing(&mut self) -> Option<FsListDirResult> {
        match std::mem::replace(self, Self::Closed) {
            Self::Open(dir) => Some(dir),
            Self::Loading { previous, .. } => previous,
            _ => None,
        }
    }

    fn listing(&self) -> Option<&FsListDirResult> {
        match self {
            Self::Open(dir) => Some(dir),
            Self::Loading { previous, .. } => previous.as_ref(),
            _ => None,
        }
    }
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
    selected_path: Option<String>,
    advanced: bool,
    hidden: bool,
    version: u64,
}

impl ProjectForm {
    /// Starts with manual path entry and a closed browser.
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            path: field("/absolute/path/to/project", window, cx),
            name: field("Defaults to folder name", window, cx),
            base_ref: field("Auto-detect (fallback: main)", window, cx),
            filter: field("Filter folders...", window, cx),
            picker: Picker::Closed,
            selected_path: None,
            advanced: false,
            hidden: false,
            version: 0,
        }
    }

    /// Keeps the dialog wide while the browser loads or displays an error.
    pub(super) fn dialog_width(&self) -> Pixels {
        px(if self.picker_visible() {
            DIALOG_WIDTH_BROWSER_PX
        } else {
            DIALOG_WIDTH_CLOSED_PX
        })
    }

    fn picker_visible(&self) -> bool {
        !matches!(self.picker, Picker::Closed)
    }

    /// Invalidates outstanding listings without replacing the manual path.
    pub(super) fn close_picker(&mut self) {
        self.version += 1;
        self.picker = Picker::Closed;
        self.selected_path = None;
        self.hidden = false;
    }

    fn path(&self, cx: &App) -> Option<String> {
        let value = self.path.read(cx).value();
        (!value.trim().is_empty()).then(|| value.to_string())
    }

    /// Allows submission of the entered path independently of browser navigation.
    pub(super) fn ready(&self, cx: &App) -> bool {
        self.path(cx).is_some()
    }

    /// Registers the chosen directory without modifying the projection.
    pub(super) fn submit(&self, modal: &Modal, cx: &mut Context<Modal>) -> Submission {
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
        let fonts = HarnFonts::global(cx);
        let picker_visible = self.picker_visible();
        let label = |text: &'static str| {
            div()
                .mb_1()
                .text_size(px(12.))
                .text_color(palette.fg_2)
                .child(text)
        };
        let input = |id: &'static str, field: Input| {
            div()
                .id(id)
                .test_support()
                .w_full()
                .child(field.small().disabled(busy))
        };
        let help = "Must be an existing directory on the harnd host. Opens directly as the project \
                    folder; use + anytime to create isolated Git worktrees.";
        v_flex()
            .w_full()
            .items_start()
            .child(label("Project folder path"))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(input(
                            "project-path",
                            Input::new(&self.path)
                                .font_family(fonts.mono.clone())
                                .aria_label("Project folder path"),
                        )),
                    )
                    .child(
                        Button::new("browse")
                            .small()
                            .flex_shrink_0()
                            .icon(LucideIcon::FolderOpen)
                            .label("Browse")
                            .aria_expanded(picker_visible)
                            .when(picker_visible, |b| b.bg(palette.hover))
                            .disabled(busy)
                            .on_click(cx.listener(|m, _, w, cx| {
                                if let Form::Add(p) = &m.form {
                                    if p.picker_visible() {
                                        m.close_browser(cx);
                                    } else {
                                        m.browse(p.path(cx), w, cx);
                                    }
                                }
                            })),
                    ),
            )
            .when(picker_visible, |body| {
                body.child(self.browser(busy, palette, cx))
            })
            .child(
                div()
                    .w_full()
                    .mt_1()
                    .text_size(px(11.5))
                    .text_color(palette.fg_muted)
                    .child(help),
            )
            .child(
                Button::new("project-advanced")
                    .ghost()
                    .compact()
                    .small()
                    .mt_3()
                    .px_0()
                    .icon(if self.advanced {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .aria_expanded(self.advanced)
                    .accessibility_label("Advanced")
                    .text_color(palette.fg_2)
                    .child(div().text_size(px(12.5)).font_medium().child("Advanced"))
                    .disabled(busy)
                    .on_click(cx.listener(|m, _, _, cx| {
                        if let Form::Add(p) = &mut m.form {
                            p.advanced = !p.advanced;
                            cx.notify();
                        }
                    })),
            )
            .when(self.advanced, |body| {
                body.child(
                    h_flex()
                        .mt_3()
                        .w_full()
                        .items_start()
                        .gap(px(10.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(label("Display name (optional)"))
                                .child(input(
                                    "project-name",
                                    Input::new(&self.name).aria_label("Display name (optional)"),
                                )),
                        )
                        .child(
                            v_flex()
                                .w(px(BASE_REF_COL_WIDTH_PX))
                                .flex_shrink_0()
                                .child(label("Base ref (optional)"))
                                .child(input(
                                    "project-base-ref",
                                    Input::new(&self.base_ref)
                                        .aria_label("Base ref (optional)")
                                        .font_family(fonts.mono)
                                        .px_1p5()
                                        // The monospace hint needs 10px to fit within BASE_REF_COL_WIDTH_PX.
                                        .when(self.base_ref.read(cx).value().is_empty(), |input| {
                                            input.text_size(px(10.))
                                        }),
                                )),
                        ),
                )
            })
            .into_any_element()
    }

    fn filter_query(&self, cx: &App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    fn visible_entries<'a>(&'a self, filter: &'a str) -> impl Iterator<Item = &'a FsDirEntry> {
        self.picker
            .listing()
            .into_iter()
            .flat_map(|dir| &dir.entries)
            .filter(move |entry| filter.is_empty() || entry.name.to_lowercase().contains(filter))
    }

    /// Discards a hidden selection so clearing the filter cannot restore it.
    pub(super) fn prune_selection_for_filter(&mut self, cx: &App) {
        if let Some(path) = &self.selected_path
            && !self
                .visible_entries(&self.filter_query(cx))
                .any(|entry| entry.path == *path)
        {
            self.selected_path = None;
        }
    }

    fn browser(&self, busy: bool, palette: HarnPalette, cx: &Context<Modal>) -> impl IntoElement {
        let listing = self.picker.listing();
        let interactive = !busy && self.picker.is_open();
        let filter = self.filter_query(cx);
        let visible: Vec<_> = self.visible_entries(&filter).collect();
        let selected = self
            .selected_path
            .as_ref()
            .and_then(|path| visible.iter().copied().find(|entry| entry.path == *path));
        let entries = match &self.picker {
            Picker::Failed { error, .. } => browse_error(error, busy, palette, cx),
            _ => self.entries(visible, &filter, interactive, palette, cx),
        };
        v_flex()
            .w_full()
            .mt_2()
            .rounded(px(8.))
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.border_strong)
            .overflow_hidden()
            .child(self.toolbar(busy, palette, cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        Icon::new(IconName::Search)
                            .size(px(12.))
                            .text_color(palette.fg_muted)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .id("folder-filter")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Input::new(&self.filter)
                                    .aria_label("Filter folders")
                                    .appearance(false)
                                    .xsmall()
                                    .disabled(busy),
                            ),
                    ),
            )
            .child(
                div()
                    .id("folder-entries")
                    .test_support()
                    .w_full()
                    .min_h(px(LIST_MIN_HEIGHT_PX))
                    .max_h(px(LIST_MAX_HEIGHT_PX))
                    .overflow_y_scroll()
                    .when(interactive, |list| {
                        list.on_click(cx.listener(Modal::clear_folder_selection))
                    })
                    .child(entries),
            )
            .when_some(listing.filter(|dir| dir.truncated), |card, dir| {
                let notice = format!(
                    "Showing first {} folders. Type a more specific path above to jump directly.",
                    dir.entries.len(),
                );
                card.child(
                    div()
                        .w_full()
                        .border_t_1()
                        .border_color(palette.border)
                        .px(px(10.))
                        .py_1()
                        .text_size(px(11.))
                        .text_color(palette.fg_muted)
                        .child(notice),
                )
            })
            .child(self.browser_footer(selected, interactive, palette, cx))
    }

    fn toolbar(&self, busy: bool, palette: HarnPalette, cx: &Context<Modal>) -> impl IntoElement {
        let listing = self.picker.listing();
        let parent = listing.and_then(|dir| dir.parent_path.clone());
        let loading = matches!(self.picker, Picker::Loading { .. });
        h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .px_2()
            .py(px(6.))
            .border_b_1()
            .border_color(palette.border)
            .child(
                Button::new("home")
                    .ghost()
                    .xsmall()
                    .icon(LucideIcon::House)
                    .tooltip("Go to home directory")
                    .disabled(busy)
                    .on_click(cx.listener(|m, _, w, cx| m.browse(None, w, cx))),
            )
            .child(
                Button::new("parent")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowUp)
                    .tooltip("Parent directory")
                    .disabled(busy || parent.is_none() || loading)
                    .on_click(cx.listener(move |m, _, w, cx| m.browse(parent.clone(), w, cx))),
            )
            .child(breadcrumbs(
                listing.map_or("", |dir| &dir.current_path),
                busy,
                palette,
                cx,
            ))
            .child(
                Button::new("hidden")
                    .ghost()
                    .xsmall()
                    .icon(if self.hidden {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    })
                    .tooltip(if self.hidden {
                        "Hide hidden folders"
                    } else {
                        "Show hidden folders"
                    })
                    .disabled(busy)
                    .on_click(cx.listener(|m, _, w, cx| {
                        if let Form::Add(p) = &mut m.form
                            && p.picker_visible()
                        {
                            let path = p.picker.target_path();
                            p.hidden = !p.hidden;
                            m.browse(path, w, cx);
                        }
                    })),
            )
            .child(
                Button::new("close-browser")
                    .ghost()
                    .xsmall()
                    .icon(LucideIcon::X)
                    .tooltip("Close directory browser")
                    .disabled(busy)
                    .on_click(cx.listener(|m, _, _, cx| m.close_browser(cx))),
            )
    }

    fn entries(
        &self,
        visible: Vec<&FsDirEntry>,
        filter: &str,
        interactive: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> AnyElement {
        let message = |text: &'static str| {
            div()
                .w_full()
                .py_6()
                .text_center()
                .text_size(px(12.))
                .text_color(palette.fg_muted)
                .child(text)
                .into_any_element()
        };
        if self.picker.listing().is_none() {
            return message("Loading folders…");
        }
        if visible.is_empty() {
            return message(if filter.is_empty() {
                "No subdirectories"
            } else {
                "No matching folders"
            });
        }
        v_flex()
            .w_full()
            .p_1()
            .gap(px(1.))
            .children(visible.into_iter().map(|entry| {
                let selected = self.selected_path.as_ref() == Some(&entry.path);
                folder_row(entry, selected, interactive, palette, cx)
            }))
            .into_any_element()
    }

    fn browser_footer(
        &self,
        selected: Option<&FsDirEntry>,
        interactive: bool,
        palette: HarnPalette,
        cx: &Context<Modal>,
    ) -> impl IntoElement {
        let (path, is_git_repo) = match (selected, self.picker.listing()) {
            (Some(entry), _) => (entry.path.as_str(), entry.is_git_repo),
            (_, Some(dir)) => (dir.current_path.as_str(), dir.is_git_repo),
            _ => ("", false),
        };
        let path = SharedString::from(path.to_owned());
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .px(px(10.))
            .py(px(8.))
            .bg(palette.canvas)
            .border_t_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .when(is_git_repo, |left| {
                        left.child(
                            Icon::new(LucideIcon::FolderGit2)
                                .size(px(13.))
                                .text_color(palette.ready_fg)
                                .flex_shrink_0(),
                        )
                    })
                    .child(
                        div()
                            .id("folder-target")
                            .aria_label(path.clone())
                            .test_support()
                            .min_w_0()
                            .truncate()
                            .font_family(HarnFonts::global(cx).mono)
                            .text_size(px(11.5))
                            .text_color(palette.fg_2)
                            .child(path.clone()),
                    )
                    .when(selected.is_some(), |left| {
                        left.child(
                            Button::new("clear-folder-selection")
                                .ghost()
                                .xsmall()
                                .flex_shrink_0()
                                .icon(LucideIcon::X)
                                .tooltip("Clear selection")
                                .accessibility_label("Clear selection")
                                .disabled(!interactive)
                                .on_click(cx.listener(Modal::clear_folder_selection)),
                        )
                    }),
            )
            .child(
                Button::new("use-folder")
                    .primary()
                    .xsmall()
                    .flex_shrink_0()
                    .icon(IconName::Check)
                    .label(if selected.is_some() {
                        "Use selected"
                    } else {
                        "Use current folder"
                    })
                    .disabled(!interactive)
                    .on_click(cx.listener(move |m, _, w, cx| m.use_folder(path.clone(), w, cx))),
            )
    }
}

fn browse_error(error: &str, busy: bool, palette: HarnPalette, cx: &Context<Modal>) -> AnyElement {
    let error = SharedString::from(error.to_owned());
    v_flex()
        .w_full()
        .items_start()
        .gap_2()
        .p(px(10.))
        .child(
            div()
                .id("form-error")
                .aria_label(error.clone())
                .test_support()
                .text_size(px(12.))
                .text_color(palette.error_fg)
                .child(error),
        )
        .child(
            Button::new("picker-go-home")
                .compact()
                .disabled(busy)
                .label("Go to home directory")
                .on_click(cx.listener(|m, _, w, cx| m.browse(None, w, cx))),
        )
        .into_any_element()
}

fn breadcrumbs(
    current: &str,
    busy: bool,
    palette: HarnPalette,
    cx: &Context<Modal>,
) -> impl IntoElement {
    let mono = HarnFonts::global(cx).mono;
    let crumb = |id: String, label: &str, path: &str, last: bool| {
        let text = div()
            .font_family(mono.clone())
            .text_size(px(11.5))
            .child(label.to_owned());
        if last {
            return text
                .id(id)
                .aria_label(label.to_owned())
                .test_support()
                .font_medium()
                .text_color(palette.fg)
                .px_1()
                .py_0p5()
                .flex_shrink_0()
                .into_any_element();
        }
        let path = path.to_owned();
        Button::new(id)
            .ghost()
            .xsmall()
            .flex_shrink_0()
            .disabled(busy)
            .accessibility_label(label.to_owned())
            .child(text.text_color(palette.fg_2))
            .on_click(cx.listener(move |m, _, w, cx| m.browse(Some(path.clone()), w, cx)))
            .into_any_element()
    };
    let mut bar = h_flex()
        .id("breadcrumbs")
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(2.))
        .px_1()
        .overflow_x_scroll();
    if !current.starts_with('/') {
        return bar.when(!current.is_empty(), |bar| {
            bar.child(crumb("crumb-0".into(), current, current, true))
        });
    }
    let mut segments = current
        .split('/')
        .filter(|s| !s.is_empty())
        .enumerate()
        .peekable();
    bar = bar.child(crumb(
        "crumb-root".into(),
        "/",
        "/",
        segments.peek().is_none(),
    ));
    let mut path = String::new();
    while let Some((i, segment)) = segments.next() {
        path.push('/');
        path.push_str(segment);
        bar = bar
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(11.))
                    .text_color(palette.fg_muted)
                    .flex_shrink_0(),
            )
            .child(crumb(
                format!("crumb-{i}"),
                segment,
                &path,
                segments.peek().is_none(),
            ));
    }
    bar
}

fn folder_row(
    entry: &FsDirEntry,
    selected: bool,
    interactive: bool,
    palette: HarnPalette,
    cx: &Context<Modal>,
) -> impl IntoElement {
    let path = entry.path.clone();
    let (icon, aria) = if entry.is_git_repo {
        (
            Icon::new(LucideIcon::FolderGit2).text_color(palette.ready_fg),
            format!("{} · Git", entry.name),
        )
    } else {
        (
            Icon::new(IconName::Folder).text_color(palette.fg_muted),
            entry.name.clone(),
        )
    };
    let group = SharedString::from(format!("folder-{path}"));
    h_flex()
        .id(group.clone())
        .group(group.clone())
        .aria_label(aria)
        .aria_selected(selected)
        .test_support()
        .w_full()
        .flex_shrink_0()
        .h(px(ROW_HEIGHT_PX))
        .items_center()
        .gap_2()
        .rounded(px(6.))
        .px_2()
        .when(selected, |row| row.bg(palette.active).font_medium())
        .when(interactive, |row| {
            let path = path.clone();
            row.cursor_pointer()
                .when(!selected, |row| row.hover(move |s| s.bg(palette.hover)))
                .on_click(cx.listener(move |m, event: &ClickEvent, w, cx| {
                    cx.stop_propagation();
                    if event.click_count() >= 2 {
                        m.browse(Some(path.clone()), w, cx);
                    } else if let Form::Add(p) = &mut m.form {
                        p.selected_path = Some(path.clone());
                        cx.notify();
                    }
                }))
        })
        .child(icon.size(px(14.)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .text_color(palette.fg)
                .child(entry.name.clone()),
        )
        .child(
            Button::new(format!("open-folder-{path}"))
                .ghost()
                .xsmall()
                .accessibility_label(format!("Open {}", entry.name))
                .opacity(if selected { 0.75 } else { 0. })
                .group_hover(group, |s| s.opacity(1.))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(13.))
                        .text_color(palette.fg_muted),
                )
                .disabled(!interactive)
                .on_click(cx.listener(move |m, _, w, cx| {
                    cx.stop_propagation();
                    m.browse(Some(path.clone()), w, cx);
                })),
        )
}

impl Modal {
    fn clear_folder_selection(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Form::Add(p) = &mut self.form {
            p.selected_path = None;
            cx.notify();
        }
    }

    fn close_browser(&mut self, cx: &mut Context<Self>) {
        if let Form::Add(p) = &mut self.form {
            self.task = None;
            p.close_picker();
            cx.notify();
        }
    }

    fn use_folder(&mut self, path: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if let Form::Add(p) = &self.form {
            p.path.update(cx, |s, cx| s.set_value(path, window, cx));
            self.error = None;
            self.close_browser(cx);
        }
    }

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
        p.selected_path = None;
        p.filter.update(cx, |s, cx| s.set_value("", window, cx));
        let previous = p.picker.take_listing();
        p.picker = Picker::Loading { path, previous };
        p.version += 1;
        let version = p.version;
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update(cx, |m, cx| {
                if m.current(cx)
                    && let Form::Add(p) = &mut m.form
                    && p.version == version
                    && let Picker::Loading { path, .. } = &mut p.picker
                {
                    p.picker = match result {
                        Ok(dir) => Picker::Open(dir),
                        Err(err) => Picker::Failed {
                            path: path.take(),
                            error: format!("Cannot open folder. {err}"),
                        },
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}
