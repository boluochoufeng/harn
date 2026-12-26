//! Resolves palette and menu commands against the latest committed catalog.

use super::{Create, Form, Modal, ProjectForm, Removal, RemovalTarget as Target, WorkbenchView};
use crate::catalog::{Attention, Blocker};
use crate::daemon::DaemonStatusModel;
use crate::ui::{HarnPalette, render_status_glyph};
use gpui_kit::component::{
    Disableable as _, IconName, IndexPath, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    command::{Command, CommandItem, CommandState},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, TestSupportExt as _, WeakEntity, Window, div, px,
};
use harn_protocol::{ProjectId, ThreadId, WorkspaceId};

/// Shared reason reported when worktree creation is requested for a non-Git plain directory.
const REQUIRES_GIT_REASON: &str = "Requires a Git repository";

#[derive(Clone, PartialEq)]
/// Binds menu and palette actions to domain identities across projection updates.
pub(super) enum PaletteCommand {
    Thread(ThreadId),
    Workspace(WorkspaceId),
    /// Opens a new-thread draft targeting the project's root directory.
    NewRootThread(ProjectId),
    /// Opens the local checkout even while daemon writes are unavailable.
    OpenInEditor(WorkspaceId),
    Add,
    Create(ProjectId, Option<WorkspaceId>),
    Remove(Target),
    Settings,
    Sidebar,
    Diff,
    Theme,
}

fn is_plain_directory_target(
    catalog: Option<&crate::catalog::CatalogState>,
    project: &ProjectId,
    parent: Option<&WorkspaceId>,
) -> bool {
    let Some(catalog) = catalog else {
        return false;
    };
    if let Some(ws) = parent.and_then(|id| catalog.workspace(id)) {
        return ws.vcs_kind.is_plain_directory();
    }
    catalog
        .root_workspace(project)
        .is_some_and(|ws| ws.vcs_kind.is_plain_directory())
}

/// Explains the highest-priority thread deletion blocker.
pub(super) fn reason(blocker: Blocker) -> &'static str {
    match blocker {
        Blocker::MissingThread => "Thread no longer available",
        Blocker::MissingWorkspace => "Workspace no longer available",
        Blocker::Offline => "Offline or synchronizing",
        Blocker::Locked => "Removal in progress",
        Blocker::ActiveTurn => "Running or awaiting a decision",
        Blocker::Queued => "Queued follow-ups",
        Blocker::RunningChild => "Worker running",
        Blocker::Claimed => "Worker delivery in progress",
        Blocker::Pending => "Automatic delivery pending",
        Blocker::Uncertain => "Automatic delivery uncertain",
        Blocker::Assigned => "Active worker assignment",
    }
}

impl PaletteCommand {
    fn label(&self) -> &'static str {
        match self {
            Self::Thread(_) | Self::Workspace(_) => "Jump to workspace",
            Self::NewRootThread(_) => "New Thread (Project Root)",
            Self::OpenInEditor(_) => "Open Workspace in Editor",
            Self::Add => "Add Project",
            Self::Create(_, None) => "New Worktree",
            Self::Create(_, Some(_)) => "Create Child Worktree",
            Self::Remove(Target::Project(_)) => "Remove Project",
            Self::Remove(Target::Thread(_)) => "Delete Thread",
            Self::Remove(_) => "Remove Workspace",
            Self::Settings => "Settings",
            Self::Sidebar => "Toggle Sidebar",
            Self::Diff => "Toggle Diff",
            Self::Theme => "Toggle Theme",
        }
    }

    fn blocked(&self, status: &DaemonStatusModel) -> Option<&'static str> {
        let catalog = status.catalog.as_deref();
        match self {
            Self::Thread(id) => {
                return catalog
                    .and_then(|c| c.thread(id))
                    .is_none()
                    .then_some("Thread removed");
            }
            Self::Workspace(id) | Self::OpenInEditor(id) => {
                return catalog
                    .and_then(|c| c.workspace(id))
                    .is_none()
                    .then_some("Workspace removed");
            }
            Self::NewRootThread(id) => {
                return catalog
                    .and_then(|c| c.root_workspace(id))
                    .is_none()
                    .then_some("Project removed");
            }
            Self::Settings | Self::Sidebar | Self::Diff | Self::Theme => return None,
            Self::Remove(Target::Thread(id)) => {
                let Some(c) = catalog else {
                    return Some("Thread removed");
                };
                return c
                    .thread_deletion(id, status.synced.then_some(&status.locks))
                    .blocker
                    .map(reason);
            }
            Self::Remove(target) => {
                let Some(scope) = catalog.and_then(|c| c.scope(target.clone())) else {
                    return Some(match target {
                        Target::Project(_) => "Project removed",
                        Target::Workspace(id) | Target::Subtree(id)
                            if catalog
                                .is_some_and(|c| c.workspace(id).is_some_and(|w| c.is_root(w))) =>
                        {
                            "Removed with project"
                        }
                        _ => "Workspace removed",
                    });
                };
                if status.locks.conflicts(&scope) {
                    return Some("Removal in progress");
                }
            }
            Self::Create(id, parent) if !Create::available(catalog, id, parent.as_ref()) => {
                return Some("Project or parent unavailable");
            }
            Self::Create(id, parent) if is_plain_directory_target(catalog, id, parent.as_ref()) => {
                return Some(REQUIRES_GIT_REASON);
            }
            _ => {}
        }
        (!status.synced).then_some("Offline or synchronizing")
    }

    fn display(&self, status: &DaemonStatusModel) -> (String, bool) {
        let label = self.label();
        match self.blocked(status) {
            Some(reason) => (format!("{label} · {reason}"), true),
            None => (label.to_owned(), false),
        }
    }
}

fn project_context(status: &DaemonStatusModel) -> Option<(&ProjectId, Option<&WorkspaceId>)> {
    let catalog = status.catalog.as_ref()?;
    if let Some(id) = &status.navigation.active_workspace
        && let Some(w) = catalog.workspace(id)
    {
        Some((&w.project_id, Some(&w.id)))
    } else {
        Some((&catalog.projects.first()?.id, None))
    }
}

/// Retains search input and the last rendered row identities.
pub(super) struct Palette {
    /// Owns keyboard selection and filtering for this opening.
    pub(super) state: Entity<CommandState>,
    commands: Vec<PaletteCommand>,
}

impl Palette {
    /// Restores selection by command identity when the catalog reorders.
    pub(super) fn render(
        &mut self,
        owner: &Entity<WorkbenchView>,
        palette: HarnPalette,
        window: &mut Window,
        cx: &mut Context<Modal>,
    ) -> AnyElement {
        use PaletteCommand::*;
        let status = owner.read(cx).daemon.status();
        let mut commands = Vec::new();
        let mut items = Vec::new();
        let mut actions = vec![Add];
        if let Some(c) = &status.catalog {
            for t in c.palette_threads() {
                let Some(w) = c.workspace(&t.workspace_id) else {
                    continue;
                };
                let project = c
                    .projects
                    .iter()
                    .find(|p| p.id == w.project_id)
                    .map_or("", |p| p.name.as_str());
                let title = if t.title.trim().is_empty() {
                    "Untitled thread"
                } else {
                    &t.title
                };
                let text = format!(
                    "{title} · {project} / {} · {}",
                    w.branch_or_change,
                    t.status.as_str()
                );
                let badge = Attention::from(&t.status);
                commands.push(Thread(t.id.clone()));
                items.push(CommandItem::new().label(text.clone()).child(move |_, _| {
                    h_flex()
                        .gap_2()
                        .w_full()
                        .child(render_status_glyph(badge.into(), palette))
                        .child(div().truncate().child(text.clone()))
                }));
            }
        }
        if let Some((project, workspace)) = project_context(status) {
            actions.push(NewRootThread(project.clone()));
            actions.push(Create(project.clone(), None));
            if let Some(id) = workspace {
                actions.push(Create(project.clone(), Some(id.clone())));
                actions.push(OpenInEditor(id.clone()));
            }
            actions.push(Remove(Target::Project(project.clone())));
            if let Some(id) = workspace {
                actions.push(Remove(Target::Workspace(id.clone())));
                if let Some(id) = status.navigation.active_thread() {
                    actions.push(Remove(Target::Thread(id.clone())));
                }
            }
        }
        actions.extend([Settings, Sidebar, Diff, Theme]);
        for action in actions {
            let (label, disabled) = action.display(status);
            items.push(CommandItem::new().label(label).disabled(disabled));
            commands.push(action);
        }
        // Kit preserves row numbers. Restore the semantic target after the new model installs.
        if self.commands != commands
            && let Some(index) = self.state.read(cx).selected_index()
            && let Some(old) = self.commands.get(index.row)
            && let Some(next) = commands.iter().position(|cmd| cmd == old)
            && next != index.row
        {
            let state = self.state.clone();
            window.defer(cx, move |window, cx| {
                state.update(cx, |state, cx| {
                    state.set_selected_index(Some(IndexPath::new(next)), window, cx)
                })
            });
        }
        self.commands = commands.clone();
        let weak = cx.weak_entity();
        div()
            .id("command-palette")
            .on_action(cx.listener(
                |modal, _: &crate::workbench::bindings::OpenPalette, window, cx| {
                    if !crate::ui::composing(window, cx) {
                        modal.finish(None, window, cx);
                    }
                },
            ))
            .on_action(|_: &crate::workbench::bindings::CloseWindow, window, _| {
                window.remove_window()
            })
            .test_support()
            .child(
                Command::new(&self.state)
                    .bordered(false)
                    .items(items)
                    .max_h(px(340.))
                    .placeholder("Search threads and actions…")
                    .on_confirm(move |index, window, cx| {
                        if let Some(cmd) = commands.get(index.row) {
                            let _ = weak.update(cx, |modal, cx| {
                                if modal.current(cx)
                                    && let Some(owner) = modal.owner.upgrade()
                                    && cmd.blocked(owner.read(cx).daemon.status()).is_none()
                                {
                                    modal.finish(Some(cmd.clone()), window, cx);
                                }
                            });
                        }
                    }),
            )
            .into_any_element()
    }
}

fn menu_item_label(cmd: &PaletteCommand, status: &DaemonStatusModel) -> (String, bool) {
    let reason = cmd.blocked(status);
    let disabled = reason.is_some();
    let label = match (cmd, reason) {
        (PaletteCommand::OpenInEditor(_), None) => "Open in Editor".to_owned(),
        (PaletteCommand::NewRootThread(project), None) => {
            match status
                .catalog
                .as_ref()
                .and_then(|c| c.root_workspace(project))
            {
                Some(root) if root.vcs_kind.is_plain_directory() => {
                    "New Thread (project folder)".to_owned()
                }
                Some(root) => format!("New Thread · {} (root)", root.branch_or_change),
                None => "New Thread".to_owned(),
            }
        }
        _ => cmd.display(status).0,
    };
    (label, disabled)
}

fn menu(
    owner: WeakEntity<WorkbenchView>,
    commands: Vec<PaletteCommand>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |mut menu, _, cx| {
        let Some(view) = owner.upgrade() else {
            return menu;
        };
        for cmd in &commands {
            let (label, disabled) = menu_item_label(cmd, view.read(cx).daemon.status());
            let mut item = PopupMenuItem::new(label).disabled(disabled);
            if matches!(cmd, PaletteCommand::Remove(_)) {
                item = item.danger();
            }
            let cmd = cmd.clone();
            let owner = owner.clone();
            menu = menu.item(item.on_click(move |_, window, cx| {
                let (cmd, owner) = (cmd.clone(), owner.clone());
                window.defer(cx, move |window, cx| {
                    let _ = owner.update(cx, |view, cx| view.execute(cmd, window, cx));
                });
            }));
        }
        menu
    }
}

impl WorkbenchView {
    /// Offers quick thread-in-root and isolated worktree creation from a project row's `+` button.
    pub(in crate::workbench) fn project_create_menu(
        id: &ProjectId,
        name: &str,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        Button::new(format!("project-add-{id}"))
            .xsmall()
            .ghost()
            .compact()
            .icon(IconName::Plus)
            .accessibility_label(format!("New thread or worktree in {name}"))
            .dropdown_menu(menu(
                cx.weak_entity(),
                vec![
                    PaletteCommand::NewRootThread(id.clone()),
                    PaletteCommand::Create(id.clone(), None),
                ],
            ))
    }

    /// Builds the project-level action menu shared by the overflow trigger and right-click menu.
    pub(in crate::workbench) fn project_context_menu(
        id: &ProjectId,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        menu(
            cx.weak_entity(),
            vec![
                PaletteCommand::NewRootThread(id.clone()),
                PaletteCommand::Create(id.clone(), None),
                PaletteCommand::Remove(Target::Project(id.clone())),
            ],
        )
    }

    /// Offers project-wide creation and removal without folding its tree.
    pub(in crate::workbench) fn project_menu(
        id: &ProjectId,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        Button::new(format!("project-menu-{id}"))
            .xsmall()
            .ghost()
            .compact()
            .icon(IconName::Ellipsis)
            .accessibility_label("Project actions")
            .dropdown_menu(Self::project_context_menu(id, cx))
    }

    /// Targets the clicked workspace independently of sidebar selection.
    pub(in crate::workbench) fn workspace_menu(
        project: &ProjectId,
        id: &WorkspaceId,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        menu(
            cx.weak_entity(),
            vec![
                PaletteCommand::Create(project.clone(), Some(id.clone())),
                PaletteCommand::OpenInEditor(id.clone()),
                PaletteCommand::Remove(Target::Workspace(id.clone())),
            ],
        )
    }

    /// Binds the deletion entry to the clicked tab.
    pub(in crate::workbench) fn thread_menu(
        id: &ThreadId,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        menu(
            cx.weak_entity(),
            vec![PaletteCommand::Remove(Target::Thread(id.clone()))],
        )
    }

    /// Opens the active checkout by catalog identity without a daemon write.
    pub(in crate::workbench) fn open_workspace_in_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, Some(id))) = project_context(self.daemon.status()) {
            self.execute(PaletteCommand::OpenInEditor(id.clone()), window, cx);
        } else if self.can_navigate(window, cx) && self.quota_popover_open {
            self.quota_popover_open = false;
            cx.notify();
        }
    }

    /// Allows the native menu to present the form while a reopened window synchronizes.
    pub(in crate::workbench) fn open_add_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_navigate(window, cx) {
            self.present(Form::Add(ProjectForm::new(window, cx)), window, cx);
        }
    }

    /// Disables registration while the subscription is read-only.
    pub(in crate::workbench) fn add_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .compact()
            .icon(IconName::Plus)
            .label("Add project…")
            .disabled(!self.daemon.status().synced)
            .on_click(
                cx.listener(|this, _, window, cx| this.execute(PaletteCommand::Add, window, cx)),
            )
    }

    /// Opens one searchable command list in the live workbench.
    pub(in crate::workbench) fn open_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_navigate(window, cx) {
            let state = cx.new(|cx| CommandState::new(window, cx));
            self.present(
                Form::Palette(Palette {
                    state,
                    commands: vec![],
                }),
                window,
                cx,
            );
        }
    }

    /// Uses the same project as the palette, including when no workspace is selected.
    pub(in crate::workbench) fn new_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((project, _)) = project_context(self.daemon.status()) {
            let cmd = PaletteCommand::Create(project.clone(), None);
            if cmd.blocked(self.daemon.status()) == Some(REQUIRES_GIT_REASON) {
                window.push_notification("Worktrees require a Git repository.", cx);
                return;
            }
            self.execute(cmd, window, cx);
        }
    }

    /// Selects a zero-based tab in the same order as the stage header.
    pub(in crate::workbench) fn select_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_navigate(window, cx) {
            return;
        }
        let status = self.daemon.status();
        if let Some(id) = &status.navigation.active_workspace
            && let Some(c) = &status.catalog
            && let Some((t, _)) = c.tabs(id).get(index)
        {
            let id = t.id.clone();
            self.reset_navigation();
            self.daemon.select_thread(&id, cx);
            self.focus_active_center(window, cx);
        }
    }

    /// Cycles actionable threads or reports that none require attention.
    pub(in crate::workbench) fn next_attention(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_navigate(window, cx) {
            return;
        }
        let status = self.daemon.status();
        if let Some(c) = &status.catalog {
            if let Some(t) = c.next_attention(status.navigation.active_thread()) {
                self.execute(PaletteCommand::Thread(t.id.clone()), window, cx);
            } else {
                window.push_notification("All clear — no threads awaiting attention.", cx);
            }
        }
    }

    /// Revalidates menu and palette targets before dispatch.
    pub(super) fn execute(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_navigate(window, cx) || cmd.blocked(self.daemon.status()).is_some() {
            return;
        }
        match cmd {
            PaletteCommand::Thread(id) => {
                self.jump_thread(&id, None, cx);
                self.focus_active_center(window, cx);
            }
            PaletteCommand::Workspace(id) => {
                self.reset_navigation();
                self.daemon.select_workspace(&id, cx);
                self.focus_active_center(window, cx);
            }
            PaletteCommand::NewRootThread(project) => {
                if let Some(root_id) = self
                    .daemon
                    .status()
                    .catalog
                    .as_ref()
                    .and_then(|c| c.root_workspace(&project))
                    .map(|w| w.id.clone())
                {
                    self.new_thread_in_workspace(root_id, window, cx);
                }
            }
            PaletteCommand::OpenInEditor(id) => {
                if let Some(ws) = self
                    .daemon
                    .status()
                    .catalog
                    .as_ref()
                    .and_then(|c| c.workspace(&id))
                {
                    self.open_in_editor(
                        crate::editor::OpenTarget::Workspace {
                            root: ws.path.as_str().into(),
                        },
                        window,
                        cx,
                    );
                }
            }
            PaletteCommand::Add => self.open_add_project(window, cx),
            PaletteCommand::Create(project, parent) => self.present(
                Form::Create(Create::new(
                    project,
                    parent,
                    self.daemon.status().catalog.as_deref(),
                    window,
                    cx,
                )),
                window,
                cx,
            ),
            PaletteCommand::Remove(target) => {
                if let Some(r) = Removal::new(target, self.daemon.status()) {
                    self.present(Form::Remove(r), window, cx);
                }
            }
            PaletteCommand::Settings => self.toggle_settings(window, cx),
            PaletteCommand::Sidebar => self.toggle_sidebar(window, cx),
            PaletteCommand::Diff => self.toggle_diff(window, cx),
            PaletteCommand::Theme => self.toggle_theme(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Projection;
    use harn_protocol::{CatalogSnapshotNotification, Project, VcsKind, Workspace};

    fn status_with_git_and_plain_projects(synced: bool) -> DaemonStatusModel {
        let mut projection = Projection::default();
        projection
            .start(CatalogSnapshotNotification {
                projects: vec![
                    Project {
                        id: "git-proj".parse().unwrap(),
                        environment_id: "local".parse().unwrap(),
                        name: "repo".into(),
                        root_path: "/repo".into(),
                        root_workspace_id: "ws-git".parse().unwrap(),
                        default_base_ref: "main".into(),
                        created_at_ms: 1,
                        updated_at_ms: 1,
                    },
                    Project {
                        id: "plain-proj".parse().unwrap(),
                        environment_id: "local".parse().unwrap(),
                        name: "notes".into(),
                        root_path: "/tmp/notes".into(),
                        root_workspace_id: "ws-plain".parse().unwrap(),
                        default_base_ref: "main".into(),
                        created_at_ms: 2,
                        updated_at_ms: 2,
                    },
                ],
                workspaces: vec![
                    Workspace {
                        id: "ws-git".parse().unwrap(),
                        project_id: "git-proj".parse().unwrap(),
                        parent_workspace_id: None,
                        name: "repo".into(),
                        vcs_kind: VcsKind::ProjectFolder,
                        path: "/repo".into(),
                        branch_or_change: "main".into(),
                        base_ref: "main".into(),
                        preview_port: None,
                        memory_limit_mb: None,
                        sort_order: 0,
                        created_at_ms: 1,
                        updated_at_ms: 1,
                    },
                    Workspace {
                        id: "ws-plain".parse().unwrap(),
                        project_id: "plain-proj".parse().unwrap(),
                        parent_workspace_id: None,
                        name: "notes".into(),
                        vcs_kind: VcsKind::PlainDirectory,
                        path: "/tmp/notes".into(),
                        branch_or_change: "local".into(),
                        base_ref: "main".into(),
                        preview_port: None,
                        memory_limit_mb: None,
                        sort_order: 0,
                        created_at_ms: 2,
                        updated_at_ms: 2,
                    },
                ],
                threads: vec![],
                provider_instances: vec![],
            })
            .unwrap();
        let _ = projection.acknowledge();
        let catalog = projection.end().unwrap().unwrap();
        let mut status = DaemonStatusModel::disconnected();
        status.synced = synced;
        status.catalog = Some(catalog);
        status
    }

    #[test]
    fn command_blocking_and_menu_labels_enforce_plan_a_for_plain_directories() {
        let status = status_with_git_and_plain_projects(true);
        let git_proj: ProjectId = "git-proj".parse().unwrap();
        let plain_proj: ProjectId = "plain-proj".parse().unwrap();
        let ws_plain: WorkspaceId = "ws-plain".parse().unwrap();

        assert_eq!(
            menu_item_label(&PaletteCommand::NewRootThread(git_proj.clone()), &status),
            ("New Thread · main (root)".into(), false)
        );
        assert_eq!(
            menu_item_label(&PaletteCommand::Create(git_proj.clone(), None), &status),
            ("New Worktree".into(), false)
        );
        assert_eq!(
            PaletteCommand::Create(git_proj.clone(), None).display(&status),
            ("New Worktree".into(), false)
        );

        assert_eq!(
            menu_item_label(&PaletteCommand::NewRootThread(plain_proj.clone()), &status),
            ("New Thread (project folder)".into(), false)
        );
        assert_eq!(
            PaletteCommand::Create(plain_proj.clone(), None).blocked(&status),
            Some(REQUIRES_GIT_REASON)
        );
        assert_eq!(
            menu_item_label(&PaletteCommand::Create(plain_proj.clone(), None), &status),
            ("New Worktree · Requires a Git repository".into(), true)
        );
        assert_eq!(
            PaletteCommand::Create(plain_proj.clone(), Some(ws_plain.clone())).blocked(&status),
            Some(REQUIRES_GIT_REASON)
        );
        assert_eq!(
            menu_item_label(
                &PaletteCommand::Create(plain_proj.clone(), Some(ws_plain)),
                &status
            ),
            (
                "Create Child Worktree · Requires a Git repository".into(),
                true
            )
        );

        // Offline keeps local root drafting enabled while blocking worktree creation.
        let offline = status_with_git_and_plain_projects(false);
        assert_eq!(
            PaletteCommand::NewRootThread(git_proj.clone()).blocked(&offline),
            None
        );
        assert_eq!(
            PaletteCommand::Create(git_proj, None).blocked(&offline),
            Some("Offline or synchronizing")
        );
    }
}
