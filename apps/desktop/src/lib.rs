//! Native GPUI desktop workbench for Harn.

mod catalog;
mod composer;
mod conversation;
mod daemon;
mod decision;
mod fixtures;
mod provider;
mod queue;
mod review;
mod timeline;
mod ui;
mod workbench;
mod worker;

use gpui_kit::{
    App, AppContext as _, Bounds, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions,
    point, px, size,
};
use tracing_subscriber::EnvFilter;

use crate::ui::{HarnAppearance, HarnAssets, apply_harn_theme};
use crate::workbench::{WorkbenchView, configure_app_bindings};

/// Initial logical window width in pixels.
const INITIAL_WINDOW_WIDTH_PX: f32 = 1380.0;

/// Initial logical window height in pixels.
const INITIAL_WINDOW_HEIGHT_PX: f32 = 880.0;

/// Minimum resizable window width in logical pixels.
const MIN_WINDOW_WIDTH_PX: f32 = 820.0;

/// Minimum resizable window height in logical pixels.
const MIN_WINDOW_HEIGHT_PX: f32 = 540.0;

/// Reports invalid desktop startup configuration before any window or socket is opened.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StartupError(String);

/// Initializes tracing and runs the native GPUI desktop workbench event loop.
///
/// # Errors
///
/// Returns [`StartupError`] when the selected fixture scenario is invalid.
pub fn run() -> Result<(), StartupError> {
    init_tracing();
    let scenario = fixtures::WorkbenchScenario::from_env()?;

    gpui_kit::application()
        .with_assets(HarnAssets)
        .run(move |cx: &mut App| {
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

            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| WorkbenchView::startup(scenario, window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}

fn init_tracing() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("harn_desktop=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
