//! Native GPUI desktop workbench for Harn.

mod catalog;
mod composer;
mod conversation;
mod daemon;
mod decision;
mod editor;
mod env;
#[cfg(any(debug_assertions, test))]
mod fixtures;
mod prefs;
mod provider;
mod queue;
mod review;
mod timeline;
mod ui;
#[cfg_attr(
    not(any(debug_assertions, test)),
    expect(
        irrefutable_let_patterns,
        reason = "live content guards become irrefutable when the fixture variant is compiled out"
    )
)]
mod workbench;
mod worker;

use gpui_kit::{
    App, AppContext as _, Bounds, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions,
    point, px, size,
};
use tracing_subscriber::EnvFilter;

#[cfg(all(test, target_os = "macos"))]
use crate::ui::HarnAppearance;
use crate::ui::{HarnAssets, apply_harn_theme};
use crate::workbench::{WorkbenchView, configure_app_bindings};

/// Keeps window-independent launch intent and appearance across Dock reopens.
#[derive(Default)]
struct DesktopLifecycle {
    prefs_store: prefs::PrefsStore,
    prefs: prefs::DesktopPrefs,
    daemon_stopped_by_user: bool,
    launch_env: env::LaunchEnvCache,
}

impl gpui_kit::Global for DesktopLifecycle {}

#[derive(Clone, Copy)]
enum Startup {
    Live,
    #[cfg(all(test, target_os = "macos"))]
    Disconnected,
    #[cfg(any(debug_assertions, test))]
    Fixture(fixtures::WorkbenchScenario),
}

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
    #[cfg(any(debug_assertions, test))]
    let scenario = fixtures::WorkbenchScenario::from_env()?.map_or(Startup::Live, Startup::Fixture);
    #[cfg(not(any(debug_assertions, test)))]
    let scenario = Startup::Live;

    let app = gpui_kit::application().with_assets(HarnAssets);
    #[cfg(target_os = "macos")]
    app.on_reopen(move |cx| {
        if let Some(handle) = cx.windows().first() {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
        } else if cx.has_global::<DesktopLifecycle>() {
            open_workbench(scenario, None, cx);
        }
    });
    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        let prefs_store = if matches!(scenario, Startup::Live) {
            prefs::PrefsStore::system()
        } else {
            prefs::PrefsStore::default()
        };
        let prefs = prefs_store.load();
        apply_harn_theme(prefs.appearance, cx);
        cx.set_global(DesktopLifecycle {
            prefs_store,
            prefs,
            ..Default::default()
        });
        configure_app_bindings(cx);
        #[cfg(target_os = "macos")]
        register_menu_reopen(scenario, cx);
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        open_workbench(scenario, None, cx);
    });
    Ok(())
}

#[cfg(target_os = "macos")]
fn register_menu_reopen(scenario: Startup, cx: &mut App) {
    fn register<A: gpui_kit::Action>(scenario: Startup, cx: &mut App) {
        cx.on_action(move |action: &A, cx| {
            if cx.windows().is_empty() {
                open_workbench(scenario, Some(action.boxed_clone()), cx);
            }
        });
    }

    register::<workbench::NewThread>(scenario, cx);
    register::<workbench::AddProject>(scenario, cx);
    register::<workbench::OpenPalette>(scenario, cx);
    register::<workbench::OpenSettings>(scenario, cx);
    register::<workbench::OpenGeneralSettings>(scenario, cx);
    register::<workbench::OpenDaemonSettings>(scenario, cx);
}

fn open_workbench(
    scenario: Startup,
    initial_action: Option<Box<dyn gpui_kit::Action>>,
    cx: &mut App,
) {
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
        let view = cx.new(|cx| WorkbenchView::startup(scenario, window, cx));
        if let Some(action) = initial_action {
            // GPUI defers dispatch until the focused workbench has rendered its action handlers.
            window.dispatch_action(action, cx);
        }
        view
    })
    .detach_and_log_err(cx);
    cx.activate(true);
}

fn init_tracing() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("harn_desktop=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    //! Exercises native menu actions with no window to receive them.

    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Action, TestAppContext};

    #[gpui_kit::test]
    fn menu_actions_reopen_the_requested_surface(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(DesktopLifecycle::default());
            apply_harn_theme(HarnAppearance::Dark, cx);
            configure_app_bindings(cx);
            register_menu_reopen(Startup::Disconnected, cx);
        });
        for (action, section) in [
            (
                &workbench::OpenSettings as &dyn Action,
                "daemon-status-badge",
            ),
            (&workbench::OpenGeneralSettings, "settings-theme-light"),
            (&workbench::OpenDaemonSettings, "daemon-status-badge"),
            (&workbench::OpenPalette, "command-palette"),
            (&workbench::AddProject, "project-path"),
            (&workbench::NewThread, "live-connection"),
        ] {
            cx.update(|cx| {
                assert!(cx.windows().is_empty());
                cx.dispatch_action(action);
            });
            cx.run_until_parked();
            cx.update(|cx| {
                let windows = cx.windows();
                assert_eq!(windows.len(), 1);
                windows[0]
                    .update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear(cx);
                        assert!(window.try_find(section).is_some(), "{section}");
                        window.remove_window();
                    })
                    .unwrap();
            });
            cx.run_until_parked();
        }
    }
}
