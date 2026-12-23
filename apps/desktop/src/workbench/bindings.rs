//! Desktop keyboard shortcuts, GPUI actions, and native application menus.

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::{App, KeyBinding, Menu, MenuItem, actions};

actions!(
    harn_desktop,
    [
        FindInThread,
        OpenPalette,
        NextAttention,
        JumpBack,
        NewThread,
        NewWorkspace,
        Quit,
        CloseWindow,
        ToggleSidebar,
        ToggleDiff,
        ToggleDaemonStatus,
        FocusComposer,
        ToggleTheme,
    ]
);

/// Registers desktop keyboard shortcuts and native menus on the GPUI application.
pub(crate) fn configure_app_bindings(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-n", NewThread, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-n", NewThread, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", FindInThread, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", FindInThread, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-k", OpenPalette, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-k", OpenPalette, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-j", NextAttention, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-j", NextAttention, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-[", JumpBack, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-[", JumpBack, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-n", NewWorkspace, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-n", NewWorkspace, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-q", Quit, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-q", Quit, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseWindow, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-w", CloseWindow, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-d", ToggleDiff, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-d", ToggleDiff, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-l", FocusComposer, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-l", FocusComposer, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-t", ToggleTheme, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-t", ToggleTheme, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-,", ToggleDaemonStatus, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-,", ToggleDaemonStatus, None),
    ]);

    cx.on_action(|_: &Quit, cx| {
        cx.quit();
    });

    cx.set_menus(vec![
        Menu {
            name: "Harn".into(),
            items: vec![
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::separator(),
                MenuItem::action("Quit Harn", Quit),
            ],
            disabled: false,
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Undo", Undo),
                MenuItem::action("Redo", Redo),
                MenuItem::separator(),
                MenuItem::action("Cut", Cut),
                MenuItem::action("Copy", Copy),
                MenuItem::action("Paste", Paste),
                MenuItem::separator(),
                MenuItem::action("Select All", SelectAll),
            ],
            disabled: false,
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::action("Toggle Diff Panel", ToggleDiff),
                MenuItem::separator(),
                MenuItem::action("Focus Composer", FocusComposer),
                MenuItem::action("Daemon Status", ToggleDaemonStatus),
                MenuItem::action("Toggle Theme", ToggleTheme),
            ],
            disabled: false,
        },
    ]);
}
