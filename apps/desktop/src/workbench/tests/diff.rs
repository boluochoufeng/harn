//! Headless GPUI integration tests covering structured virtualized Diff rendering, 50,000-line
//! row recycling identity, cross-screen Shift and drag selection, long lines, panel resize, and
//! focus stability during background refreshes and streaming updates.

use std::time::Instant;

use gpui_kit::base::Root;
use gpui_kit::component::diff::{
    DiffFileStatus, DiffInlineUnit, DiffLinePosition, DiffSide as KitDiffSide,
};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Entity, EntityInputHandler as _, Focusable as _,
    InputEvent as _, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollDelta, Size, TestAppContext, VisualTestContext, Window,
    point, px, size,
};

use super::super::bindings::configure_app_bindings;
use super::super::layout::{MAX_DIFF_WIDTH_PX, MIN_DIFF_WIDTH_PX, PaneId};
use super::super::{ReplayDriver, WorkbenchView};
use crate::fixtures::{DiffFixtureProfile, ReplayScenario, SampleCatalog, WorkbenchScenario};
use crate::review::{
    DiffAnchorSide, DiffDocument, DiffFileData, DiffFileKind, DiffLineKind, DiffSelectionKind,
    INLINE_DIFF_MAX_LINES, resolve_selection_snapshot,
};
use crate::ui::{HarnAppearance, apply_harn_theme};

fn init_desktop_app(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_harn_theme(HarnAppearance::Dark, cx);
        configure_app_bindings(cx);
    });
}

fn open_workbench_with(
    scenario: WorkbenchScenario,
    window_size: Size<Pixels>,
    cx: &mut TestAppContext,
) -> (Entity<WorkbenchView>, VisualTestContext) {
    init_desktop_app(cx);
    let mut content = None;
    let window = cx.open_window(window_size, |window, cx| {
        let view = cx.new(|cx| {
            WorkbenchView::new_with_workbench_scenario(scenario, ReplayDriver::Manual, window, cx)
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = content.expect("window builder should create WorkbenchView");
    let mut visual_cx = VisualTestContext::from_window(window.into(), cx);
    visual_cx.update(|window, _| {
        window.activate_window();
    });
    settle_frames(&mut visual_cx, 3);
    (view, visual_cx)
}

fn settle_frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    cx.run_until_parked();
}

fn shift_click(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
    let modifiers = Modifiers {
        shift: true,
        ..Default::default()
    };
    window.dispatch_event(
        MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
    window.dispatch_event(
        MouseDownEvent {
            position,
            button: MouseButton::Left,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
    window.dispatch_event(
        MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers,
            click_count: 1,
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
}

fn clipboard_text(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    })
}

fn copy_from_diff(cx: &mut VisualTestContext) -> String {
    cx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        window.within("harn-diff-panel").press("secondary-c", cx);
    });
    settle_frames(cx, 2);
    clipboard_text(cx)
}

fn side_line_index(
    view: &Entity<WorkbenchView>,
    file_path: &str,
    side: DiffAnchorSide,
    line_num: u32,
    cx: &mut VisualTestContext,
) -> (usize, usize) {
    cx.update(|_, cx| {
        let doc = view.read(cx).diff_document();
        let file_idx = doc
            .files
            .iter()
            .position(|file| file.display_path() == file_path)
            .expect("target file must exist in DiffDocument");
        let file = &doc.files[file_idx];
        let mut idx = 0usize;
        for hunk in &file.hunks {
            for line in &hunk.lines {
                let candidate = match side {
                    DiffAnchorSide::Old => line.old_line,
                    DiffAnchorSide::New => line.new_line,
                };
                if let Some(num) = candidate {
                    if num == line_num {
                        return (file_idx, idx);
                    }
                    idx += 1;
                }
            }
        }
        panic!("line {side:?} L{line_num} not found in {file_path}");
    })
}

fn line_gutter_center(
    view: &Entity<WorkbenchView>,
    file_path: &str,
    side: DiffAnchorSide,
    line_num: u32,
    cx: &mut VisualTestContext,
) -> Point<Pixels> {
    let (file_idx, line_ix) = side_line_index(view, file_path, side, line_num, cx);
    let (row_id, gutter_id) = match side {
        DiffAnchorSide::Old => ("old", "old-gutter"),
        DiffAnchorSide::New => ("new", "new-gutter"),
    };
    cx.update(|window, _| {
        window
            .within(("diff-file", file_idx))
            .within((row_id, line_ix))
            .within(gutter_id)
            .find(("line", line_ix))
            .bounds()
            .center()
    })
}

#[gpui_kit::test]
fn structured_diff_renders_all_statuses_and_toggles_file_collapse(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::SmallControl,
            diff_refresh_interval: None,
        },
        size(px(1380.), px(880.)),
        cx,
    );

    let (statuses, first_path, doc_stats, inline_unit) = visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        let state = wb.diff_state().read(cx);
        let statuses: Vec<DiffFileStatus> = state.files().iter().map(|f| f.status()).collect();
        let first_path = state.files()[0].path().to_string();
        let doc_stats = wb.diff_document().total_stats();
        let state_stats = state.files().iter().fold((0usize, 0usize), |(a, d), f| {
            (a + f.additions(), d + f.deletions())
        });
        assert_eq!(doc_stats, state_stats);
        (statuses, first_path, doc_stats, state.inline_unit())
    });

    assert_eq!(inline_unit, Some(DiffInlineUnit::Word));
    assert!(statuses.contains(&DiffFileStatus::Added));
    assert!(statuses.contains(&DiffFileStatus::Deleted));
    assert!(statuses.contains(&DiffFileStatus::Renamed));
    assert!(statuses.contains(&DiffFileStatus::Modified));
    assert!(doc_stats.0 > 0 && doc_stats.1 > 0);

    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", 0usize))
            .click("collapse-file", cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        assert!(
            view.read(cx)
                .diff_state()
                .read(cx)
                .is_file_collapsed(&first_path)
        );
    });

    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", 0usize))
            .click("collapse-file", cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        assert!(
            !view
                .read(cx)
                .diff_state()
                .read(cx)
                .is_file_collapsed(&first_path)
        );
    });
}

#[gpui_kit::test]
fn stress_50k_diff_virtualizes_rows_and_preserves_identity_after_recycling(
    cx: &mut TestAppContext,
) {
    let started = Instant::now();
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::Stress {
                target_lines: 50_000,
            },
            diff_refresh_interval: None,
        },
        size(px(1380.), px(880.)),
        cx,
    );
    let mount_elapsed = started.elapsed();

    let (total_lines, painted_sources, inline_unit, targets) = visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        let doc = wb.diff_document();
        let total_lines = doc.total_line_count();
        let painted_sources = window.find_all("source").len();
        let inline_unit = wb.diff_state().read(cx).inline_unit();

        let deleted_file = doc.files[1].display_path().to_owned();
        let deleted_line = doc.files[1].hunks[0].lines[20]
            .old_line
            .expect("deleted file has old_line");

        let renamed_file = doc.files[2].display_path().to_owned();
        let renamed_old_line = doc.files[2].hunks[0].lines[2]
            .old_line
            .expect("renamed deleted line has old_line");
        let renamed_old_path = doc.files[2]
            .old_path
            .clone()
            .expect("renamed file has old_path");

        let mid_file_idx = doc.files.len() / 2;
        let mid_hunk = &doc.files[mid_file_idx].hunks[doc.files[mid_file_idx].hunks.len() / 2];
        let mid_line = mid_hunk
            .lines
            .iter()
            .find(|line| line.new_line.is_some())
            .expect("mid hunk has a new-side line");
        let mid_target = (
            doc.files[mid_file_idx].display_path().to_owned(),
            DiffAnchorSide::New,
            mid_line.new_line.expect("new_line present"),
            doc.files[mid_file_idx].display_path().to_owned(),
            mid_line.content.clone(),
        );

        let last_file = doc.files.last().expect("stress diff has trailing file");
        let last_hunk = last_file.hunks.last().expect("trailing file has hunks");
        let last_line = last_hunk
            .lines
            .iter()
            .rev()
            .filter(|line| line.new_line.is_some())
            .nth(4)
            .expect("trailing hunk has a new-side line clear of the bottom scrollbar");
        let end_target = (
            last_file.display_path().to_owned(),
            DiffAnchorSide::New,
            last_line.new_line.expect("new_line present"),
            last_file.display_path().to_owned(),
            last_line.content.clone(),
        );

        let targets = vec![
            (
                deleted_file.clone(),
                DiffAnchorSide::Old,
                deleted_line,
                deleted_file,
                doc.files[1].hunks[0].lines[20].content.clone(),
            ),
            (
                renamed_file,
                DiffAnchorSide::Old,
                renamed_old_line,
                renamed_old_path,
                doc.files[2].hunks[0].lines[2].content.clone(),
            ),
            mid_target,
            end_target,
        ];
        (total_lines, painted_sources, inline_unit, targets)
    });

    assert_eq!(total_lines, 50_000);
    assert_eq!(inline_unit, None);
    assert!(
        painted_sources > 0 && painted_sources < 150,
        "expected bounded virtualized row count for 50,000 lines, got {painted_sources} (mount={mount_elapsed:?})"
    );

    for (display_path, side, line_num, expected_anchor_path, expected_content) in targets {
        let kit_side = match side {
            DiffAnchorSide::Old => KitDiffSide::Original,
            DiffAnchorSide::New => KitDiffSide::Modified,
        };
        visual_cx.update(|_, cx| {
            let state = view.read(cx).diff_state().clone();
            state.update(cx, |state, cx| {
                state.scroll_to_line(
                    DiffLinePosition::new(display_path.clone(), kit_side, line_num as usize),
                    cx,
                );
            });
        });
        settle_frames(&mut visual_cx, 4);

        let (file_idx, line_ix) =
            side_line_index(&view, &display_path, side, line_num, &mut visual_cx);
        let (row_id, gutter_id) = match side {
            DiffAnchorSide::Old => ("old", "old-gutter"),
            DiffAnchorSide::New => ("new", "new-gutter"),
        };
        let (line_bounds, body_bounds, pinned_header_bounds) = visual_cx.update(|window, _| {
            let line_bounds = window
                .within(("diff-file", file_idx))
                .within((row_id, line_ix))
                .within(gutter_id)
                .find(("line", line_ix))
                .bounds();
            let body_bounds = window.find("diff-body").bounds();
            let pinned_header_bounds = window
                .try_find(("diff-pinned-header", file_idx))
                .map(|el| el.bounds());
            (line_bounds, body_bounds, pinned_header_bounds)
        });
        visual_cx.update(|window, cx| {
            window
                .within(("diff-file", file_idx))
                .within((row_id, line_ix))
                .within(gutter_id)
                .click(("line", line_ix), cx);
        });
        settle_frames(&mut visual_cx, 2);

        visual_cx.update(|_, cx| {
            let kit_selected = view.read(cx).diff_state().read(cx).selected_lines();
            let snap = view.read(cx).diff_selection().unwrap_or_else(|| {
                panic!(
                    "clicking gutter line must populate DiffSelectionSnapshot: target=({display_path}, {side:?}, L{line_num}), kit_selected={kit_selected:?}, line_bounds={line_bounds:?}, body_bounds={body_bounds:?}, pinned_header_bounds={pinned_header_bounds:?}"
                )
            });
            assert_eq!(snap.display_path, display_path);
            assert_eq!(snap.anchor_path(), Some(expected_anchor_path.as_str()));
            assert_eq!(snap.lines.len(), 1);
            let identity = &snap.lines[0];
            assert_eq!(identity.side, side);
            assert_eq!(identity.file_path, expected_anchor_path);
            assert_eq!(identity.content, expected_content);
            match side {
                DiffAnchorSide::Old => assert_eq!(identity.old_line, Some(line_num)),
                DiffAnchorSide::New => assert_eq!(identity.new_line, Some(line_num)),
            }
        });
    }

    // Jump back to the top and confirm row count stays virtualized.
    visual_cx.update(|_, cx| {
        let state = view.read(cx).diff_state().clone();
        state.update(cx, |state, cx| {
            state.scroll_to_file("crates/harn-bench/src/added_module.rs", cx);
        });
    });
    settle_frames(&mut visual_cx, 3);
    let top_painted = visual_cx.update(|window, _| window.find_all("source").len());
    assert!(
        top_painted > 0 && top_painted < 150,
        "expected bounded painted rows after returning to top, got {top_painted}"
    );
}

#[gpui_kit::test]
fn cross_screen_shift_and_drag_range_selection_preserve_offscreen_recycled_rows(
    cx: &mut TestAppContext,
) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::Stress {
                target_lines: 50_000,
            },
            diff_refresh_interval: None,
        },
        size(px(1380.), px(700.)),
        cx,
    );

    let added_path = "crates/harn-bench/src/added_module.rs";

    // Case A: Shift+Click across recycled screens (L5 -> scroll down -> Shift+Click L210).
    let (file_idx, start_ix) =
        side_line_index(&view, added_path, DiffAnchorSide::New, 5, &mut visual_cx);
    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", file_idx))
            .within(("new", start_ix))
            .within("new-gutter")
            .click(("line", start_ix), cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        let state = view.read(cx).diff_state().clone();
        state.update(cx, |state, cx| {
            state.scroll_to_line(
                DiffLinePosition::new(added_path, KitDiffSide::Modified, 210),
                cx,
            );
        });
    });
    settle_frames(&mut visual_cx, 4);

    let start_row_still_mounted = visual_cx.update(|window, _| {
        window
            .within(("diff-file", file_idx))
            .try_find(("new", start_ix))
            .is_some()
    });
    assert!(
        !start_row_still_mounted,
        "line 5 should be recycled offscreen before Shift+Click at line 210"
    );

    let end_point = line_gutter_center(&view, added_path, DiffAnchorSide::New, 210, &mut visual_cx);
    visual_cx.update(|window, cx| {
        shift_click(window, end_point, cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        let snap = view
            .read(cx)
            .diff_selection()
            .expect("Shift+Click should produce cross-screen selection");
        assert_eq!(snap.anchor_path(), Some(added_path));
        assert_eq!(
            snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: added_path.to_owned(),
                side: DiffAnchorSide::New,
                start_line: 5,
                end_line: 210,
                annotation_eligible: false,
            }
        );
        assert_eq!(snap.lines.len(), 206);
        assert_eq!(snap.lines[0].new_line, Some(5));
        assert_eq!(snap.lines[95].new_line, Some(100));
        assert_eq!(snap.lines[205].new_line, Some(210));
    });

    let copied = copy_from_diff(&mut visual_cx);
    assert!(copied.contains("new=5"), "copied text missing start line");
    assert!(
        copied.contains("new=100"),
        "copied text missing recycled middle line"
    );
    assert!(copied.contains("new=210"), "copied text missing end line");
    assert!(
        !copied.contains("\n+"),
        "copied source text must not include unified diff '+' prefixes"
    );

    // Case B: Pointer drag held across wheel scrolling so anchor line recycles offscreen.
    visual_cx.update(|_, cx| {
        let state = view.read(cx).diff_state().clone();
        state.update(cx, |state, cx| {
            state.scroll_to_line(
                DiffLinePosition::new(added_path, KitDiffSide::Modified, 10),
                cx,
            );
        });
    });
    settle_frames(&mut visual_cx, 4);

    let drag_start = line_gutter_center(&view, added_path, DiffAnchorSide::New, 10, &mut visual_cx);
    visual_cx.update(|window, cx| {
        window.dispatch_event(
            MouseDownEvent {
                position: drag_start,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    });

    visual_cx.update(|window, cx| {
        window.scroll(
            "diff-body",
            ScrollDelta::Pixels(point(px(0.), px(-2_200.))),
            cx,
        );
    });
    settle_frames(&mut visual_cx, 4);

    let (drag_end_line, drag_end_point) = visual_cx.update(|window, cx| {
        let doc = view.read(cx).diff_document();
        let file = &doc.files[0];
        let body = window.find("diff-body").bounds();
        let max_line = file.hunks[0].lines.len();
        let file_scope = gpui_kit::ElementId::from(("diff-file", 0usize));
        for candidate in 100..=max_line {
            let line_ix = candidate - 1;
            let row_scope = gpui_kit::ElementId::from(("new", line_ix));
            let line_id = gpui_kit::ElementId::from(("line", line_ix));
            if let Some(el) = window.find_all(line_id).into_iter().find(|el| {
                let path = el.path();
                let b = el.bounds();
                path.contains(&file_scope)
                    && path.contains(&row_scope)
                    && b.top() > body.top() + px(80.)
                    && b.bottom() < body.bottom() - px(80.)
            }) {
                return (candidate as u32, el.bounds().center());
            }
        }
        panic!("expected a mid-viewport visible added-file line after scrolling 2200px");
    });

    visual_cx.update(|window, cx| {
        window.dispatch_event(
            MouseMoveEvent {
                position: drag_end_point,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            MouseUpEvent {
                position: drag_end_point,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        let snap = view
            .read(cx)
            .diff_selection()
            .expect("cross-screen pointer drag should produce selection");
        assert_eq!(
            snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: added_path.to_owned(),
                side: DiffAnchorSide::New,
                start_line: 10,
                end_line: drag_end_line,
                annotation_eligible: true,
            }
        );
        assert_eq!(snap.lines.len(), (drag_end_line - 10 + 1) as usize);
    });

    // Case C: Dual-side Old selection on Renamed file uses old_path and preserves tabs + CJK.
    let renamed_new = "crates/harn-bench/src/anchor_map.rs";
    let renamed_old = "crates/harn-bench/src/old_anchor_map.rs";
    visual_cx.update(|_, cx| {
        let state = view.read(cx).diff_state().clone();
        state.update(cx, |state, cx| {
            state.scroll_to_line(
                DiffLinePosition::new(renamed_new, KitDiffSide::Original, 12),
                cx,
            );
        });
    });
    settle_frames(&mut visual_cx, 4);

    let (ren_idx, old_start_ix) =
        side_line_index(&view, renamed_new, DiffAnchorSide::Old, 12, &mut visual_cx);
    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", ren_idx))
            .within(("old", old_start_ix))
            .within("old-gutter")
            .click(("line", old_start_ix), cx);
    });
    let old_end_point =
        line_gutter_center(&view, renamed_new, DiffAnchorSide::Old, 14, &mut visual_cx);
    visual_cx.update(|window, cx| {
        shift_click(window, old_end_point, cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        let snap = view
            .read(cx)
            .diff_selection()
            .expect("old-side selection on renamed file should resolve");
        assert_eq!(snap.display_path, renamed_new);
        assert_eq!(snap.anchor_path(), Some(renamed_old));
        assert_eq!(
            snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: renamed_old.to_owned(),
                side: DiffAnchorSide::Old,
                start_line: 12,
                end_line: 14,
                annotation_eligible: true,
            }
        );
        assert_eq!(snap.lines.len(), 3);
        assert!(
            snap.lines
                .iter()
                .all(|line| line.kind == DiffLineKind::Deleted && line.file_path == renamed_old)
        );
    });

    let old_copied = copy_from_diff(&mut visual_cx);
    assert!(old_copied.contains("旧路径\t🦀"));
    assert!(old_copied.contains("old=12"));
    assert!(old_copied.contains("old=14"));
}

#[gpui_kit::test]
fn long_lines_horizontal_scroll_and_panel_resize_preserve_stability(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::SmallControl,
            diff_refresh_interval: None,
        },
        size(px(1380.), px(820.)),
        cx,
    );

    let mod_path = "apps/desktop/src/workbench/diff.rs";
    visual_cx.update(|_, cx| {
        let state = view.read(cx).diff_state().clone();
        state.update(cx, |state, cx| {
            state.scroll_to_line(
                DiffLinePosition::new(mod_path, KitDiffSide::Modified, 19),
                cx,
            );
        });
    });
    settle_frames(&mut visual_cx, 4);

    let (mod_idx, long_ix) =
        side_line_index(&view, mod_path, DiffAnchorSide::New, 20, &mut visual_cx);
    let (_, normal_ix_res) =
        side_line_index(&view, mod_path, DiffAnchorSide::New, 18, &mut visual_cx);

    let (before_long, before_normal) = visual_cx.update(|window, _| {
        let long = window
            .within(("diff-file", mod_idx))
            .within(("new", long_ix))
            .find("source")
            .bounds();
        let normal = window
            .within(("diff-file", mod_idx))
            .within(("new", normal_ix_res))
            .find("source")
            .bounds();
        (long, normal)
    });
    assert!(
        (f32::from(before_long.size.height) - f32::from(before_normal.size.height)).abs() < 1.0,
        "soft_wrap=false must keep extreme long line at single row height: long={before_long:?}, normal={before_normal:?}"
    );

    // Select the long line before scrolling and resizing.
    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", mod_idx))
            .within(("new", long_ix))
            .within("new-gutter")
            .click(("line", long_ix), cx);
    });
    settle_frames(&mut visual_cx, 2);

    // Horizontal wheel moves X without moving Y.
    let before_h = visual_cx.update(|window, _| {
        window
            .within(("diff-file", mod_idx))
            .within(("new", long_ix))
            .find("source")
            .bounds()
    });
    visual_cx.update(|window, cx| {
        window.scroll(
            "diff-body",
            ScrollDelta::Pixels(point(px(-160.), px(0.))),
            cx,
        );
    });
    settle_frames(&mut visual_cx, 3);
    let after_h = visual_cx.update(|window, _| {
        window
            .within(("diff-file", mod_idx))
            .within(("new", long_ix))
            .find("source")
            .bounds()
    });
    assert!(
        after_h.left() < before_h.left(),
        "horizontal scroll should shift source left: before={before_h:?}, after={after_h:?}"
    );
    assert_eq!(after_h.top(), before_h.top());

    // Vertical wheel moves Y without moving X (scroll upward to keep `long_ix` in viewport).
    visual_cx.update(|window, cx| {
        window.scroll("diff-body", ScrollDelta::Pixels(point(px(0.), px(80.))), cx);
    });
    settle_frames(&mut visual_cx, 3);
    let after_v = visual_cx.update(|window, _| {
        window
            .within(("diff-file", mod_idx))
            .within(("new", long_ix))
            .find("source")
            .bounds()
    });
    assert!(
        after_v.top() > after_h.top(),
        "vertical scroll should move source downward: before={after_h:?}, after={after_v:?}"
    );
    assert_eq!(after_v.left(), after_h.left());

    // Clamp width updates across min/max bounds and verify selection + row height remain stable.
    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| {
            wb.layout.record_split_sizes(&[260.0, 600.0, 120.0]);
            assert_eq!(wb.layout.diff_width_px(), MIN_DIFF_WIDTH_PX);
            cx.notify();
        });
    });
    settle_frames(&mut visual_cx, 3);
    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| {
            wb.layout.record_split_sizes(&[260.0, 600.0, 1_100.0]);
            assert_eq!(wb.layout.diff_width_px(), MAX_DIFF_WIDTH_PX);
            cx.notify();
        });
    });
    settle_frames(&mut visual_cx, 3);

    visual_cx.update(|window, cx| {
        let after_resize = window
            .within(("diff-file", mod_idx))
            .within(("new", long_ix))
            .find("source")
            .bounds();
        assert!(
            (f32::from(after_resize.size.height) - f32::from(before_normal.size.height)).abs()
                < 1.0
        );
        let snap = view
            .read(cx)
            .diff_selection()
            .expect("selection should survive horizontal scroll and panel resize");
        assert_eq!(snap.display_path, mod_path);
        assert_eq!(snap.lines[0].new_line, Some(20));
    });
}

#[gpui_kit::test]
fn background_diff_refresh_and_streaming_never_steal_composer_focus_and_invalidate_stale_selection(
    cx: &mut TestAppContext,
) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::ReplaySmall,
            diff: DiffFixtureProfile::SmallControl,
            diff_refresh_interval: None,
        },
        size(px(1380.), px(880.)),
        cx,
    );

    let first_path = visual_cx.update(|_, cx| {
        view.read(cx).diff_document().files[0]
            .display_path()
            .to_owned()
    });

    // Collapse the first file and establish a Diff selection.
    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", 0usize))
            .click("collapse-file", cx);
    });
    settle_frames(&mut visual_cx, 2);

    let (mod_idx, mod_ix) = side_line_index(
        &view,
        "apps/desktop/src/workbench/diff.rs",
        DiffAnchorSide::New,
        20,
        &mut visual_cx,
    );
    visual_cx.update(|window, cx| {
        window
            .within(("diff-file", mod_idx))
            .within(("new", mod_ix))
            .within("new-gutter")
            .click(("line", mod_ix), cx);
    });
    settle_frames(&mut visual_cx, 2);
    visual_cx.update(|_, cx| {
        assert!(view.read(cx).diff_selection().is_some());
    });

    // Return focus to Composer and enter a bilingual draft.
    visual_cx.update(|window, cx| {
        view.update(cx, |wb, cx| wb.focus_composer(window, cx));
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| {
            state.replace_text_in_range(None, "并发刷新 Diff 与流式回复时保持焦点", window, cx);
        });
    });
    settle_frames(&mut visual_cx, 2);

    let initial_rev = visual_cx.update(|_, cx| view.read(cx).diff_document().revision);
    for _ in 0..4 {
        visual_cx.update(|_, cx| {
            view.update(cx, |wb, cx| {
                wb.refresh_diff_snapshot(cx);
                let _ = wb.step_replay(cx);
            });
        });
        settle_frames(&mut visual_cx, 2);
        visual_cx.update(|window, cx| {
            let wb = view.read(cx);
            assert!(
                wb.fixture()
                    .conversation
                    .composer()
                    .focus_handle(cx)
                    .is_focused(window),
                "background diff refresh and streaming must not steal composer focus"
            );
            assert_eq!(
                wb.fixture()
                    .conversation
                    .composer()
                    .read(cx)
                    .value()
                    .as_ref(),
                "并发刷新 Diff 与流式回复时保持焦点"
            );
        });
    }

    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert!(wb.diff_document().revision > initial_rev);
        assert!(
            wb.diff_selection().is_none(),
            "stale selection snapshot must be invalidated after diff refresh"
        );
        assert!(
            wb.diff_state().read(cx).selected_lines().is_none(),
            "DiffState selection must be cleared after refresh"
        );
        assert!(
            wb.diff_state().read(cx).is_file_collapsed(&first_path),
            "collapsed state for surviving file path should persist across refresh"
        );
    });

    // Clicking the header refresh button must also keep focus in Composer.
    visual_cx.update(|window, cx| {
        window.click("diff-refresh-btn", cx);
    });
    settle_frames(&mut visual_cx, 2);
    visual_cx.update(|window, cx| {
        assert!(
            view.read(cx)
                .fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
    });

    // Focusing Diff via open_diff_panel and pressing Escape returns focus to Composer.
    visual_cx.update(|window, cx| {
        view.update(cx, |wb, cx| wb.open_diff_panel(window, cx));
    });
    settle_frames(&mut visual_cx, 2);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.layout.focused_pane(), PaneId::Diff);
        assert!(wb.diff_state().read(cx).focus_handle(cx).is_focused(window));
        let esc = Keystroke::parse("escape").expect("valid escape keystroke");
        let _ = window.dispatch_keystroke(esc, cx);
    });
    settle_frames(&mut visual_cx, 2);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.layout.focused_pane(), PaneId::Composer);
        assert!(
            wb.fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

#[gpui_kit::test]
fn inline_diff_unit_auto_degrades_and_recovers_across_document_updates(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::SmallControl,
            diff_refresh_interval: None,
        },
        size(px(1380.), px(880.)),
        cx,
    );

    let initial_rev = visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(
            wb.diff_state().read(cx).inline_unit(),
            Some(DiffInlineUnit::Word)
        );
        wb.diff_document().revision
    });

    let mut large_doc = SampleCatalog::baseline_with_diff(DiffFixtureProfile::Stress {
        target_lines: INLINE_DIFF_MAX_LINES + 1,
    })
    .diff;
    large_doc.revision = initial_rev.next();
    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| wb.apply_diff_document(large_doc, cx));
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(
            wb.diff_document().total_line_count(),
            INLINE_DIFF_MAX_LINES + 1
        );
        assert_eq!(wb.diff_state().read(cx).inline_unit(), None);
    });

    let mut small_doc = SampleCatalog::baseline_with_diff(DiffFixtureProfile::SmallControl).diff;
    small_doc.revision = initial_rev.next().next();
    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| wb.apply_diff_document(small_doc, cx));
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(
            wb.diff_state().read(cx).inline_unit(),
            Some(DiffInlineUnit::Word)
        );
    });
}

#[gpui_kit::test]
fn truncated_and_empty_diff_files_render_notices_and_preserve_stats(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::SmallControl,
            diff_refresh_interval: None,
        },
        size(px(1380.), px(880.)),
        cx,
    );

    let next_rev = visual_cx.update(|_, cx| view.read(cx).diff_document().revision.next());
    let truncated = DiffFileData {
        status: DiffFileKind::Modified,
        old_path: Some("apps/desktop/src/huge.rs".to_owned()),
        new_path: Some("apps/desktop/src/huge.rs".to_owned()),
        additions: 420,
        deletions: 180,
        is_binary: false,
        is_truncated: true,
        hunks: Vec::new(),
    };
    let empty_added = DiffFileData::new_from_hunks(
        DiffFileKind::Added,
        None,
        Some("apps/desktop/src/empty_new.rs".to_owned()),
        Vec::new(),
    );
    let empty_deleted = DiffFileData::new_from_hunks(
        DiffFileKind::Deleted,
        Some("apps/desktop/src/empty_old.rs".to_owned()),
        None,
        Vec::new(),
    );
    let doc = DiffDocument::new(next_rev, vec![truncated, empty_added, empty_deleted]);

    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| wb.apply_diff_document(doc, cx));
    });
    settle_frames(&mut visual_cx, 3);

    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.diff_document().total_stats(), (420, 180));
        assert_eq!(wb.diff_state().read(cx).files().len(), 3);
        assert!(
            resolve_selection_snapshot(
                wb.diff_document(),
                &gpui_kit::component::diff::DiffLineRange::new(
                    "apps/desktop/src/huge.rs",
                    KitDiffSide::Modified,
                    1,
                    1,
                ),
            )
            .is_none()
        );
        assert!(
            window
                .within(("diff-file", 0usize))
                .find_by_label("+420 -180")
                .visible()
        );
        assert!(
            window
                .within(("diff-file", 0usize))
                .find_by_label("File diff truncated due to size limits.")
                .visible()
        );
        assert!(
            window
                .within(("diff-file", 1usize))
                .find_by_label("Empty file added.")
                .visible()
        );
        assert!(
            window
                .within(("diff-file", 2usize))
                .find_by_label("Empty file deleted.")
                .visible()
        );
    });
}

#[gpui_kit::test]
fn diff_chrome_click_focuses_diff_state_and_narrow_headers_stay_in_bounds(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_with(
        WorkbenchScenario {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::Stress {
                target_lines: 50_000,
            },
            diff_refresh_interval: None,
        },
        size(px(1020.), px(720.)),
        cx,
    );

    // Clicking `collapse-file` calls `window.prevent_default()` and must not steal Composer focus.
    visual_cx.update(|window, cx| {
        assert!(
            view.read(cx)
                .fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
        window
            .within(("diff-file", 0usize))
            .click("collapse-file", cx);
    });
    settle_frames(&mut visual_cx, 2);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(
            wb.fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window),
            "clicking collapse-file must not steal focus from Composer"
        );
        window
            .within(("diff-file", 0usize))
            .click("collapse-file", cx);
    });
    settle_frames(&mut visual_cx, 2);

    // Clicking the Diff panel header chrome focuses `diff_state` so keyboard nav works.
    let (header_pos, diff_body_bounds, refresh_bounds) = visual_cx.update(|window, _| {
        let body = window.find("diff-body").bounds();
        let refresh = window.find("diff-refresh-btn").bounds();
        (
            point(body.left() + px(24.), body.top() - px(22.)),
            body,
            refresh,
        )
    });
    visual_cx.update(|window, cx| {
        window.dispatch_event(
            MouseMoveEvent {
                position: header_pos,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            MouseDownEvent {
                position: header_pos,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            MouseUpEvent {
                position: header_pos,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    });
    settle_frames(&mut visual_cx, 2);

    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(
            wb.diff_state().read(cx).focus_handle(cx).is_focused(window),
            "clicking diff header chrome must focus DiffState for keyboard navigation (pos={header_pos:?}, body={diff_body_bounds:?}, refresh={refresh_bounds:?}, focused_pane={:?})",
            wb.layout.focused_pane()
        );
        let esc = Keystroke::parse("escape").expect("valid escape keystroke");
        let _ = window.dispatch_keystroke(esc, cx);
    });
    settle_frames(&mut visual_cx, 2);

    // Clamp Diff to MIN_DIFF_WIDTH_PX (280px) with Sidebar collapsed so breadcrumb shares Stage.
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(
            wb.fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
        view.update(cx, |wb, cx| {
            wb.toggle_sidebar(window, cx);
            wb.layout.record_split_sizes(&[540.0, 120.0]);
            assert_eq!(wb.layout.diff_width_px(), MIN_DIFF_WIDTH_PX);
            cx.notify();
        });
    });
    settle_frames(&mut visual_cx, 3);

    visual_cx.update(|window, _| {
        let diff_body = window.find("diff-body").bounds();
        let refresh = window.find("diff-refresh-btn").bounds();
        let collapse = window.find("diff-collapse-btn").bounds();
        assert!(
            refresh.right() <= diff_body.right() && collapse.right() <= diff_body.right(),
            "diff header buttons must stay inside 280px panel: body={diff_body:?}, refresh={refresh:?}, collapse={collapse:?}"
        );

        let diff_toggle = window.find("stage-toggle-diff").bounds();
        let add_pane = window.find("stage-add-side-pane").bounds();
        assert!(
            diff_toggle.right() <= diff_body.left() && add_pane.right() <= diff_body.left(),
            "stage header buttons must stay left of diff panel: diff_left={:?}, diff_toggle={diff_toggle:?}, add_pane={add_pane:?}",
            diff_body.left()
        );
    });
}
