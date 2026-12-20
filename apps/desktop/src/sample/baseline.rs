//! Deterministic baseline workspaces, threads, and diff fixtures.

use super::{
    SampleCatalog, SampleDiffFile, SampleDiffRow, SampleDiffRowKind, SampleFileStatus,
    SampleStepKind, SampleStepStatus, SampleThread, SampleTurn, SampleTurnEdit, SampleTurnStatus,
    SampleWorkStep, SampleWorkspace, SampleWorkspaceKind,
};
use crate::theme::ThreadBadgeState;

/// Builds the deterministic local baseline fixture dataset covering all 5 semantic states,
/// parent-child worktree hierarchy, bilingual Markdown, and structured Diff cards.
#[must_use]
pub(super) fn build_baseline() -> SampleCatalog {
    SampleCatalog {
        environment_name: "Local".to_owned(),
        project_name: "harn".to_owned(),
        workspaces: baseline_workspaces(),
        threads: baseline_threads(),
        diff_files: baseline_diff_files(),
    }
}

fn baseline_workspaces() -> Vec<SampleWorkspace> {
    vec![
        SampleWorkspace {
            id: "ws-main".to_owned(),
            title: "harn".to_owned(),
            branch: "main".to_owned(),
            kind: SampleWorkspaceKind::ProjectFolder,
            parent_id: None,
            state: ThreadBadgeState::Idle,
        },
        SampleWorkspace {
            id: "ws-layout-focus".to_owned(),
            title: "重构分栏与焦点状态".to_owned(),
            branch: "feat/workbench-layout".to_owned(),
            kind: SampleWorkspaceKind::GitWorktree,
            parent_id: Some("ws-main".to_owned()),
            state: ThreadBadgeState::Running,
        },
        SampleWorkspace {
            id: "ws-ime-check".to_owned(),
            title: "修复 IME 候选回车".to_owned(),
            branch: "fix/ime-enter".to_owned(),
            kind: SampleWorkspaceKind::GitWorktree,
            parent_id: Some("ws-layout-focus".to_owned()),
            state: ThreadBadgeState::NeedsDecision,
        },
        SampleWorkspace {
            id: "ws-docs".to_owned(),
            title: "同步协议与路线文档".to_owned(),
            branch: "chore/docs-sync".to_owned(),
            kind: SampleWorkspaceKind::GitWorktree,
            parent_id: Some("ws-main".to_owned()),
            state: ThreadBadgeState::Ready,
        },
        SampleWorkspace {
            id: "ws-diff-stress".to_owned(),
            title: "优化大 Diff 滚动".to_owned(),
            branch: "perf/diff-virtual".to_owned(),
            kind: SampleWorkspaceKind::GitWorktree,
            parent_id: Some("ws-main".to_owned()),
            state: ThreadBadgeState::Error,
        },
    ]
}

fn baseline_threads() -> Vec<SampleThread> {
    vec![
        SampleThread {
            id: "th-window".to_owned(),
            workspace_id: "ws-layout-focus".to_owned(),
            title: "收口三栏焦点状态机".to_owned(),
            driver_label: "Codex".to_owned(),
            state: ThreadBadgeState::Running,
            turns: vec![SampleTurn {
                id: "turn-1".to_owned(),
                status: SampleTurnStatus::Completed,
                prompt: "把三栏折叠和焦点回退抽成独立状态机，收起侧栏或 Diff 时如果焦点在被收起的面板里，自动回到输入框。".to_owned(),
                work_summary: Some("Worked for 12s".to_owned()),
                work_steps: vec![
                    SampleWorkStep {
                        id: "step-read-workbench".to_owned(),
                        kind: SampleStepKind::Read,
                        status: SampleStepStatus::Completed,
                        summary: "apps/desktop/src/workbench.rs".to_owned(),
                        detail: "184 lines".to_owned(),
                        output: None,
                    },
                    SampleWorkStep {
                        id: "step-edit-layout".to_owned(),
                        kind: SampleStepKind::Edit,
                        status: SampleStepStatus::Completed,
                        summary: "apps/desktop/src/layout.rs".to_owned(),
                        detail: "+8 -0".to_owned(),
                        output: None,
                    },
                    SampleWorkStep {
                        id: "step-test-desktop".to_owned(),
                        kind: SampleStepKind::Shell,
                        status: SampleStepStatus::Completed,
                        summary: "cargo test -p harn-desktop".to_owned(),
                        detail: "exit 0 · 0.8s".to_owned(),
                        output: Some(
                            "running 18 tests\ntest layout::tests::toggle_diff_returns_focus ... ok\ntest result: ok. 18 passed; 0 failed"
                                .to_owned(),
                        ),
                    },
                ],
                response_markdown: concat!(
                    "已将三栏显隐、宽度范围与焦点回退收口到 `apps/desktop/src/layout.rs`，并在收起时保持原宽度记录：\n\n",
                    "- 收起持有焦点的侧栏或 Diff 面板时，返回 `Some(PaneId::Composer)` 将焦点交还输入框。\n",
                    "- 拖动分栏后按最小/最大边界夹紧，折叠后再展开保持上次宽度。\n\n",
                    "```rust\n",
                    "pub fn toggle_diff(&mut self) -> Option<PaneId> {\n",
                    "    self.diff = self.diff.toggled();\n",
                    "    if !self.diff.is_visible() && self.focused_pane == PaneId::Diff {\n",
                    "        self.focused_pane = PaneId::Composer;\n",
                    "        return Some(PaneId::Composer);\n",
                    "    }\n",
                    "    None\n",
                    "}\n",
                    "```\n\n",
                    "| 面板 | 默认宽度 | 最小 / 最大宽度 |\n",
                    "| --- | --- | --- |\n",
                    "| Sidebar | `260px` | `180px` / `360px` |\n",
                    "| Stage | 自适应 | `440px` / — |\n",
                    "| Diff | `448px` | `280px` / `760px` |"
                )
                .to_owned(),
                edited_files: vec![
                    SampleTurnEdit {
                        filename: "layout.rs".to_owned(),
                        dir: "apps/desktop/src".to_owned(),
                        badge: "A".to_owned(),
                        status: SampleFileStatus::Added,
                        additions: 8,
                        deletions: 0,
                    },
                    SampleTurnEdit {
                        filename: "Cargo.toml".to_owned(),
                        dir: String::new(),
                        badge: "M".to_owned(),
                        status: SampleFileStatus::Modified,
                        additions: 1,
                        deletions: 1,
                    },
                ],
                usage_label: Some("18.4k in · 1.2k out".to_owned()),
            }],
        },
        SampleThread {
            id: "th-review".to_owned(),
            workspace_id: "ws-layout-focus".to_owned(),
            title: "审阅主题色板".to_owned(),
            driver_label: "Agy".to_owned(),
            state: ThreadBadgeState::Ready,
            turns: vec![SampleTurn {
                id: "turn-r1".to_owned(),
                status: SampleTurnStatus::Completed,
                prompt: "核对暗色与亮色色板和 tokens.css 的差异。".to_owned(),
                work_summary: Some("Worked for 4s".to_owned()),
                work_steps: vec![SampleWorkStep {
                    id: "step-read-tokens".to_owned(),
                    kind: SampleStepKind::Read,
                    status: SampleStepStatus::Completed,
                    summary: "apps/web/src/styles/tokens.css".to_owned(),
                    detail: "155 lines".to_owned(),
                    output: None,
                }],
                response_markdown: concat!(
                    "对比完成，基础表面色与五态语义色已与 `tokens.css` 保持一致：\n\n",
                    "1. Dark：`#111215` 侧栏、`#16171b` 画布、`#131418` 右侧抽屉。\n",
                    "2. Light：`#f5f6f8` 侧栏、`#ffffff` 画布、`#fafbfc` 右侧抽屉。"
                )
                .to_owned(),
                edited_files: Vec::new(),
                usage_label: Some("6.1k in · 420 out".to_owned()),
            }],
        },
        SampleThread {
            id: "th-ime".to_owned(),
            workspace_id: "ws-ime-check".to_owned(),
            title: "修复 IME 回车".to_owned(),
            driver_label: "Codex".to_owned(),
            state: ThreadBadgeState::NeedsDecision,
            turns: vec![SampleTurn {
                id: "turn-ime-1".to_owned(),
                status: SampleTurnStatus::Completed,
                prompt: "检查组合输入期间按回车是否会误触发提交。".to_owned(),
                work_summary: None,
                work_steps: Vec::new(),
                response_markdown: "已补齐 `shift` 守卫，下一步需要实机验证中文候选确认与长粘贴。"
                    .to_owned(),
                edited_files: Vec::new(),
                usage_label: None,
            }],
        },
        SampleThread {
            id: "th-main".to_owned(),
            workspace_id: "ws-main".to_owned(),
            title: "主分支".to_owned(),
            driver_label: "Codex".to_owned(),
            state: ThreadBadgeState::Idle,
            turns: vec![SampleTurn {
                id: "turn-main-1".to_owned(),
                status: SampleTurnStatus::Completed,
                prompt: "检查主分支当前状态。".to_owned(),
                work_summary: None,
                work_steps: Vec::new(),
                response_markdown: "工作区干净，未发现未提交改动。".to_owned(),
                edited_files: Vec::new(),
                usage_label: None,
            }],
        },
        SampleThread {
            id: "th-docs".to_owned(),
            workspace_id: "ws-docs".to_owned(),
            title: "文档核对".to_owned(),
            driver_label: "Qwen".to_owned(),
            state: ThreadBadgeState::Ready,
            turns: vec![SampleTurn {
                id: "turn-docs-1".to_owned(),
                status: SampleTurnStatus::Completed,
                prompt: "检查各设计文档的相对链接是否全部有效。".to_owned(),
                work_summary: None,
                work_steps: Vec::new(),
                response_markdown: "13 份文档共 332 个相对路径和锚点校验全部通过。".to_owned(),
                edited_files: Vec::new(),
                usage_label: None,
            }],
        },
        SampleThread {
            id: "th-stress".to_owned(),
            workspace_id: "ws-diff-stress".to_owned(),
            title: "大 Diff 渲染排查".to_owned(),
            driver_label: "Cursor".to_owned(),
            state: ThreadBadgeState::Error,
            turns: vec![SampleTurn {
                id: "turn-stress-1".to_owned(),
                status: SampleTurnStatus::Completed,
                prompt: "定位大文件 Diff 滚动掉帧原因。".to_owned(),
                work_summary: None,
                work_steps: Vec::new(),
                response_markdown: "需要切换为固定行高虚拟列表并缓存每行布局。".to_owned(),
                edited_files: Vec::new(),
                usage_label: None,
            }],
        },
    ]
}

fn baseline_diff_files() -> Vec<SampleDiffFile> {
    vec![
        SampleDiffFile {
            path: "apps/desktop/src/layout.rs".to_owned(),
            status: SampleFileStatus::Added,
            additions: 8,
            deletions: 0,
            rows: vec![
                SampleDiffRow {
                    kind: SampleDiffRowKind::HunkHeader,
                    old_line: None,
                    new_line: None,
                    text: "@@ -0,0 +1,8 @@ pub fn toggle_diff(&mut self)".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(1),
                    text: "pub fn toggle_diff(&mut self) -> Option<PaneId> {".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(2),
                    text: "    self.diff = self.diff.toggled();".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(3),
                    text: "    if !self.diff.is_visible() && self.focused_pane == PaneId::Diff {"
                        .to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(4),
                    text: "        self.focused_pane = PaneId::Composer;".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(5),
                    text: "        return Some(PaneId::Composer);".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(6),
                    text: "    }".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(7),
                    text: "    None".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(8),
                    text: "}".to_owned(),
                },
            ],
        },
        SampleDiffFile {
            path: "Cargo.toml".to_owned(),
            status: SampleFileStatus::Modified,
            additions: 1,
            deletions: 1,
            rows: vec![
                SampleDiffRow {
                    kind: SampleDiffRowKind::HunkHeader,
                    old_line: None,
                    new_line: None,
                    text: "@@ -7,5 +7,6 @@ members = [".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Context,
                    old_line: Some(7),
                    new_line: Some(7),
                    text: "    \"crates/harn-daemon\",".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Deleted,
                    old_line: Some(8),
                    new_line: None,
                    text: "    \"crates/harn-cli\",".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(8),
                    text: "    \"crates/harn-cli\",".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Added,
                    old_line: None,
                    new_line: Some(9),
                    text: "    \"apps/desktop\",".to_owned(),
                },
                SampleDiffRow {
                    kind: SampleDiffRowKind::Context,
                    old_line: Some(9),
                    new_line: Some(10),
                    text: "]".to_owned(),
                },
            ],
        },
    ]
}
