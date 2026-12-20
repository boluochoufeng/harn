//! Local fixture catalog models and queries for window, reading stage, and diff verification.

mod baseline;
mod stress;

use crate::theme::ThreadBadgeState;

/// Maximum parent-chain hops inspected when computing worktree depth (guards against cycles).
const MAX_WORKSPACE_DEPTH_HOPS: usize = 8;

/// Backing kind of a workspace displayed in the spatial sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleWorkspaceKind {
    /// Protected project root directory (`project_folder`).
    ProjectFolder,
    /// Isolated linked Git worktree.
    GitWorktree,
}

/// A workspace entry displayed in the spatial sidebar tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleWorkspace {
    /// Stable workspace identifier.
    pub(crate) id: String,
    /// Human-readable primary row title.
    pub(crate) title: String,
    /// Branch or change name shown on the monospace subtitle line.
    pub(crate) branch: String,
    /// Whether this entry is the project root or a linked Git worktree.
    pub(crate) kind: SampleWorkspaceKind,
    /// Optional parent workspace identifier for indented child worktrees.
    pub(crate) parent_id: Option<String>,
    /// Aggregated semantic attention state.
    pub(crate) state: ThreadBadgeState,
}

/// Tool icon classification for a work-rail step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleStepKind {
    /// File read / inspect step.
    Read,
    /// File edit step.
    Edit,
    /// Shell command step.
    Shell,
}

/// Execution status of a single tool step in the collapsible work rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleStepStatus {
    /// Step is currently running and may still receive streamed output chunks.
    Running,
    /// Step has finished executing.
    Completed,
}

/// Lifecycle status of a conversation turn in the reading stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleTurnStatus {
    /// Turn is actively receiving streamed chunks.
    Streaming,
    /// Turn has completed and shows its completed footer.
    Completed,
}

/// A single execution step inside a turn's collapsible work rail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleWorkStep {
    /// Stable step identifier unique within its owning turn.
    pub(crate) id: String,
    /// Step category used for icon and semantic styling.
    pub(crate) kind: SampleStepKind,
    /// Execution status controlling icon and live state styling.
    pub(crate) status: SampleStepStatus,
    /// Short human-readable summary of the action.
    pub(crate) summary: String,
    /// Duration or completion detail.
    pub(crate) detail: String,
    /// Optional expandable monospace output produced by the step.
    pub(crate) output: Option<String>,
}

/// A file edit summary rendered inside a turn's `Edited N files` accordion card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleTurnEdit {
    /// Short filename (for example, `"layout.rs"`).
    pub(crate) filename: String,
    /// Parent directory path (for example, `"apps/desktop/src"`), or empty for root files.
    pub(crate) dir: String,
    /// Short status letter (`"A"`, `"M"`, `"D"`).
    pub(crate) badge: String,
    /// File status used for semantic coloring.
    pub(crate) status: SampleFileStatus,
    /// Added line count.
    pub(crate) additions: usize,
    /// Deleted line count.
    pub(crate) deletions: usize,
}

/// One user-to-assistant turn displayed in the center conversation stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleTurn {
    /// Stable turn identifier.
    pub(crate) id: String,
    /// Lifecycle status controlling footer visibility and live streaming behavior.
    pub(crate) status: SampleTurnStatus,
    /// User prompt text.
    pub(crate) prompt: String,
    /// Collapsed work-rail summary line (for example, `"Worked for 12s"`).
    pub(crate) work_summary: Option<String>,
    /// Expandable execution steps inside the work rail.
    pub(crate) work_steps: Vec<SampleWorkStep>,
    /// Final Markdown response rendered in the turn body.
    pub(crate) response_markdown: String,
    /// Files edited during this turn for the `Edited N files` accordion card.
    pub(crate) edited_files: Vec<SampleTurnEdit>,
    /// Lightweight turn usage metadata shown in the footer (for example, `"18.4k in · 1.2k out"`).
    pub(crate) usage_label: Option<String>,
}

/// A conversation thread belonging to a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleThread {
    /// Stable thread identifier.
    pub(crate) id: String,
    /// Owning workspace identifier.
    pub(crate) workspace_id: String,
    /// Concise tab title.
    pub(crate) title: String,
    /// Driver label displayed next to the tab title.
    pub(crate) driver_label: String,
    /// Current 5-state semantic badge.
    pub(crate) state: ThreadBadgeState,
    /// Ordered conversation turns.
    pub(crate) turns: Vec<SampleTurn>,
}

/// Classification of a single row in a structured unified Diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleDiffRowKind {
    /// `@@ -a,b +c,d @@` hunk header row.
    HunkHeader,
    /// Unchanged context line present on both sides.
    Context,
    /// Newly added line on the new side.
    Added,
    /// Removed line on the old side.
    Deleted,
}

/// One line inside a sample Diff file card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleDiffRow {
    /// Row kind controlling gutter and tint.
    pub(crate) kind: SampleDiffRowKind,
    /// Optional 1-based line number on the old side.
    pub(crate) old_line: Option<u32>,
    /// Optional 1-based line number on the new side.
    pub(crate) new_line: Option<u32>,
    /// Text content without trailing newline.
    pub(crate) text: String,
}

/// Git file status badge for a diff card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleFileStatus {
    /// Newly added file.
    Added,
    /// Modified existing file.
    Modified,
    /// Deleted file.
    #[expect(
        dead_code,
        reason = "baseline fixtures cover Added/Modified; Deleted is exercised by structured diff fixtures"
    )]
    Deleted,
}

impl SampleFileStatus {
    /// Returns the short Git status label displayed in the file header pill.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

/// A modified file displayed in the right Diff inspector panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SampleDiffFile {
    /// Repository-relative file path.
    pub(crate) path: String,
    /// Semantic Git status.
    pub(crate) status: SampleFileStatus,
    /// Count of added lines in this file.
    pub(crate) additions: usize,
    /// Count of deleted lines in this file.
    pub(crate) deletions: usize,
    /// Ordered diff rows for this file.
    pub(crate) rows: Vec<SampleDiffRow>,
}

/// Self-contained local fixture catalog used without requiring `harnd` or live agents.
#[derive(Debug, Clone)]
pub(crate) struct SampleCatalog {
    /// Environment heading shown in the spatial sidebar.
    pub(crate) environment_name: String,
    /// Project heading shown under the environment.
    pub(crate) project_name: String,
    /// Ordered workspace tree rows.
    pub(crate) workspaces: Vec<SampleWorkspace>,
    /// Threads across all sample workspaces.
    pub(crate) threads: Vec<SampleThread>,
    /// Structured diff files for the active workspace preview.
    pub(crate) diff_files: Vec<SampleDiffFile>,
}

impl SampleCatalog {
    /// Builds the deterministic local baseline fixture dataset.
    #[must_use]
    pub(crate) fn baseline() -> Self {
        baseline::build_baseline()
    }

    /// Builds a fixture catalog whose active thread (`th-window`) holds `history_turns`
    /// deterministic bilingual historical turns for control or stress runs.
    #[must_use]
    pub(crate) fn with_history(history_turns: usize) -> Self {
        stress::build_history_catalog(history_turns)
    }

    /// Returns all threads belonging to `workspace_id`.
    #[must_use]
    pub(crate) fn threads_for_workspace(&self, workspace_id: &str) -> Vec<&SampleThread> {
        self.threads
            .iter()
            .filter(|thread| thread.workspace_id == workspace_id)
            .collect()
    }

    /// Finds a thread by identifier.
    #[must_use]
    pub(crate) fn thread(&self, thread_id: &str) -> Option<&SampleThread> {
        self.threads.iter().find(|thread| thread.id == thread_id)
    }

    /// Finds a mutable thread by identifier.
    #[must_use]
    pub(crate) fn thread_mut(&mut self, thread_id: &str) -> Option<&mut SampleThread> {
        self.threads
            .iter_mut()
            .find(|thread| thread.id == thread_id)
    }

    /// Finds a workspace by identifier.
    #[must_use]
    pub(crate) fn workspace(&self, workspace_id: &str) -> Option<&SampleWorkspace> {
        self.workspaces
            .iter()
            .find(|workspace| workspace.id == workspace_id)
    }

    /// Computes tree indentation depth (`0` for root, `1+` for nested child worktrees) by walking
    /// `parent_id` links.
    #[must_use]
    pub(crate) fn workspace_depth(&self, workspace_id: &str) -> usize {
        let mut depth = 0;
        let mut current = self.workspace(workspace_id);
        while let Some(parent_id) = current.and_then(|ws| ws.parent_id.as_deref()) {
            depth += 1;
            if depth >= MAX_WORKSPACE_DEPTH_HOPS {
                break;
            }
            current = self.workspace(parent_id);
        }
        depth
    }

    /// Returns total `(additions, deletions)` across all sample diff files.
    #[must_use]
    pub(crate) fn total_diff_stats(&self) -> (usize, usize) {
        self.diff_files.iter().fold((0, 0), |(add, del), file| {
            (add + file.additions, del + file.deletions)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::SampleCatalog;
    use crate::theme::ThreadBadgeState;

    #[test]
    fn baseline_covers_all_five_semantic_states_and_valid_parents() {
        let catalog = SampleCatalog::baseline();
        let workspace_ids: HashSet<&str> =
            catalog.workspaces.iter().map(|ws| ws.id.as_str()).collect();

        for workspace in &catalog.workspaces {
            if let Some(parent_id) = workspace.parent_id.as_deref() {
                assert!(
                    workspace_ids.contains(parent_id),
                    "missing parent {parent_id}"
                );
            }
            assert!(
                !catalog.threads_for_workspace(&workspace.id).is_empty(),
                "workspace {} should have at least one sample thread",
                workspace.id
            );
        }

        assert_eq!(catalog.workspace_depth("ws-main"), 0);
        assert_eq!(catalog.workspace_depth("ws-layout-focus"), 1);
        assert_eq!(catalog.workspace_depth("ws-ime-check"), 2);

        let states: HashSet<ThreadBadgeState> =
            catalog.workspaces.iter().map(|ws| ws.state).collect();
        assert_eq!(states.len(), 5);
    }

    #[test]
    fn diff_totals_match_file_rows() {
        let catalog = SampleCatalog::baseline();
        let (add, del) = catalog.total_diff_stats();
        assert_eq!(add, 9);
        assert_eq!(del, 1);
    }
}
