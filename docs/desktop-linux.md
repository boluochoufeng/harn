# Harn on Linux

## What CI covers

The [Rust job](../.github/workflows/ci.yml) on `ubuntu-latest` builds and tests the workspace without a display, checks that the daemon, CLI and shared client stay free of GUI dependencies, and runs release Clippy for the native GPUI desktop without Web assets. The [desktop plan](design/harn-gpui-plan.md) records Linux CI results. These checks cover compilation and headless behavior. They do not launch a graphical session or produce a Linux release package.

## Build from source

Use a Rust toolchain supporting Edition 2024 and Git 2.36 or newer. On Ubuntu, run these commands from the repository root to install the same native dependencies as CI and build all three binaries.

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  clang libclang-dev pkg-config libfontconfig1-dev libfreetype-dev \
  libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
cargo build --release --locked -p harn-desktop -p harn-daemon -p harn-cli
```

The three binaries live in `target/release/`. Building them requires no Node.js, npm or Web assets. To run agents, install at least one of `codex`, `agy`, `qwen` or `cursor-agent` on `PATH`.

## Run without a display

From the repository root, start the daemon in one terminal and use the CLI in a second terminal with the same user account.

```bash
# Terminal 1
target/release/harnd

# Terminal 2
target/release/harn status --json
target/release/harn daemon stop  # when idle
```

The daemon stores state in `~/.harn/` and listens on `~/.harn/run/harnd.sock`. To isolate a trial, set the same `HARN_HOME` in both terminals before starting. Desktop preferences live separately in `$XDG_CONFIG_HOME/harn/preferences.json` (default `~/.config/harn/preferences.json`).

## Desktop session and verification gaps

In a graphical session, run `target/release/harn-desktop`. It connects to the local daemon or starts the sibling `harnd`. In **Settings → General**, the automatic editor setting tries a usable `$VISUAL`, then `$EDITOR`, then `xdg-open`. Install `xdg-utils` if you need the system opener on Ubuntu.

Live Linux desktop testing is still needed for the following features.

- Wayland and X11 window rendering and GPU driver compatibility.
- System IME composition with IBus or Fcitx5 in GPUI text fields.
- File and workspace handoff to desktop applications through `xdg-open`.

Harn does not yet ship or validate AppImage, `.deb` or Flatpak packages.
