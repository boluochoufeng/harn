//! Native GPUI desktop workbench for Harn.

mod assets;
mod composer_input;
mod diff_model;
mod layout;
mod markdown;
mod sample;
mod streaming_replay;
mod theme;
mod workbench;

pub use composer_input::{
    ComposerInputGuard, CompositionShortcutAction, CompositionState, ShortcutModifiers,
    ShortcutPlatform, SubmissionStats, SubmitDecision, SubmitTrigger,
    classify_shortcut_during_composition,
};
pub use diff_model::{
    DiffAnchorSide, DiffDocument, DiffFileData, DiffFileKind, DiffHunkData, DiffLineData,
    DiffLineIdentity, DiffLineKind, DiffRevision, DiffSelectionKind, DiffSelectionSnapshot,
    INLINE_DIFF_MAX_LINES, MAX_ANNOTATION_LINE_SPAN, inline_diff_unit_for_lines,
    resolve_selection_snapshot,
};
pub use layout::{PaneId, PanelVisibility, WorkbenchLayout};
pub use streaming_replay::{
    DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT, DEFAULT_REPLAY_INTERVAL_MS, DEFAULT_STRESS_DIFF_LINES,
    DEFAULT_STRESS_HISTORY_TURNS, DIFF_LINES_ENV_VAR, DIFF_REFRESH_INTERVAL_ENV_VAR,
    DiffFixtureProfile, REPLAY_INTERVAL_ENV_VAR, ReplayEvent, ReplayScenario, ReplayStepKind,
    SCENARIO_ENV_VAR, STRESS_TURNS_ENV_VAR, StreamingReplayCursor, StreamingReplayScript,
    WorkbenchScenario, parse_replay_interval, replay_interval_from_env,
};
pub use theme::{HarnAppearance, HarnFonts, HarnPalette, ThreadBadgeState};

use gpui_kit::{
    App, AppContext as _, Bounds, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions,
    point, px, size,
};
use tracing_subscriber::EnvFilter;

use crate::assets::HarnAssets;
use crate::theme::apply_harn_theme;
use crate::workbench::{WorkbenchView, configure_app_bindings};

/// Initial logical window width in pixels.
const INITIAL_WINDOW_WIDTH_PX: f32 = 1380.0;

/// Initial logical window height in pixels.
const INITIAL_WINDOW_HEIGHT_PX: f32 = 880.0;

/// Minimum resizable window width in logical pixels.
const MIN_WINDOW_WIDTH_PX: f32 = 820.0;

/// Minimum resizable window height in logical pixels.
const MIN_WINDOW_HEIGHT_PX: f32 = 540.0;

/// Initializes tracing and runs the native GPUI desktop workbench event loop.
pub fn run() {
    init_tracing();

    gpui_kit::application()
        .with_assets(HarnAssets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            apply_harn_theme(HarnAppearance::Dark, cx);
            configure_app_bindings(cx);

            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(
                None,
                size(px(INITIAL_WINDOW_WIDTH_PX), px(INITIAL_WINDOW_HEIGHT_PX)),
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(MIN_WINDOW_WIDTH_PX), px(MIN_WINDOW_HEIGHT_PX))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Harn".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.), px(15.))),
                }),
                ..WindowOptions::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| WorkbenchView::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

fn init_tracing() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("harn_desktop=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
