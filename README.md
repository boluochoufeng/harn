# Harn

[English](README.md) · [简体中文](README.zh-CN.md)

**A local-first workbench where different coding agents collaborate on the same codebase — human-steered, vendor-neutral, and private by default.**

> **Pre-release** · The native GPUI desktop app, Web workbench and `harn` CLI share one local `harnd` daemon. Try the macOS Apple Silicon bundle or build the desktop from source on macOS or Linux. See the [client architecture](docs/design/harn-client-architecture.md).

---

## Why Harn?

- **No single coding agent is best at everything.** You often want one agent to implement a feature, another to review the changes or hunt edge cases, and a third to try an alternative approach — yet each agent CLI locks its history, approvals, and workflow into its own silo.
- **Real work happens in parallel.** Running multiple tasks in one checkout causes branch and file collisions, while juggling terminal tabs buries approvals and finished work.
- **Agents collaborate, while you stay in the driver's seat.** Harn treats coding agents as pluggable collaborators above your Git worktrees — keeping workspaces, conversations, review feedback, and permissions in one local, vendor-neutral workbench with zero default outbound telemetry.

## What You Can Do Today

### Work in the native GPUI desktop app
- Harn connects to the local daemon or starts it automatically. Onboarding finds installed agent CLIs and guides account setup.
- Open **Settings** in a dialog centered over the entire workbench to manage **Providers**, **Workers**, **General** and **Daemon**. Click the **Quota HUD** to inspect reported limits and usage in a popover.
- Review full changes and annotate lines in **Diff**. Open an external editor from the workspace or command palette, or jump from Diff to a file and line in a supported editor. On macOS, use native menus and reopen the window from the Dock.

### Collaborate across different coding agents in one codebase
- Works today with **Codex** (native `codex app-server`) as well as **Antigravity** (`agy`), **Qwen Code** (`qwen`), and **Cursor Agent** (`cursor-agent`) over the shared ACP v1 transport, and is built to expand to additional coding agents over time.
- Run multiple independent conversations (`1:N` tabs) from different agents inside the same Git worktree — for example, implement with one agent while reviewing or refining with another.
- Dispatch workers in parallel to review changes in the same worktree or edit in isolated child worktrees (reporting bounded change summaries and keeping branches for review). The parent thread can resume when the batch finishes.
- Review changes in one shared Diff view (`Working tree` and `Against base`), leave line or range comments on either side, and batch-send review notes straight to **any** agent thread — with two-way jumps between conversation items and exact diff lines.

### Parallelize tasks cleanly with Git worktrees
- Organize repositories into Git worktrees — including child worktrees branched from an existing worktree — with preflight checks for branches in use on creation and dirty trees on safe removal.
- Jump straight to threads waiting for your approval, finished, or errored via `Ctrl+J` / `Cmd+J` (and `Ctrl+[` / `Cmd+[` to return) or Search & Jump (`Ctrl+K` / `Cmd+K`), while keeping the spatial sidebar stable.

### Stay in control of permissions and execution
- Choose each agent's permission mode explicitly (for example, Codex's `Read-only`, `Workspace write`, `Approve for me`, or `Full access`, or the modes advertised by Antigravity, Qwen Code, and Cursor Agent), and pick model / reasoning effort per thread.
- Configure multiple isolated accounts per agent (`Host default` or Harn-managed isolated homes), view per-account quota and rate-limit status where reported, control per-account worker dispatch access (`Settings → Workers`, with per-driver read-only / isolated-write notes), and append per-account system instructions where supported (such as Antigravity).
- Handle inline approval prompts and structured clarifying questions (docked at the bottom with step/all views and validation) — including auto-review outcomes and expandable reasons when reported by the agent.
- Follow live streaming responses alongside collapsible execution details (reasoning summaries, shell commands, web searches, MCP/dynamic tools, sub-agent activity, context compaction, and per-turn plans), queue follow-up instructions (`Queue next`) while a turn is running, monitor per-thread token/context usage where reported, and search across the thread with `Ctrl+F` / `Cmd+F`.

### Local-first and scriptable
- The daemon stores shared state in `~/.harn/`. Desktop preferences stay in your OS configuration directory. Harn sends no telemetry by default.
- Inspect or automate workflows from the terminal with the `harn` CLI (`status`, `project`, `ws`, `provider`, `thread`, `worker`) using `--json` output.

---

## Quick Start

### 1. Native desktop trial on Apple Silicon

Use **macOS 14+**, **Git 2.36+** and at least one local agent CLI on `PATH` (`codex`, `agy`, `qwen` or `cursor-agent`). The trial bundle requires **no Rust, Node.js or Web server**.

1. Download and extract `Harn-<version>-macos-arm64.zip` when available. Open `Harn.app` there or drag it to `/Applications`. The standalone `harn` CLI sits beside the app.
2. Local trial builds use ad-hoc signatures and have no Apple notarization. If Gatekeeper blocks a downloaded copy, verify its source before trying **right-click → Open**. For a trusted copy, you can also run `xattr -dr com.apple.quarantine Harn.app` from the folder containing the app.
3. Harn starts the bundled `harnd` automatically on first launch. Onboarding finds your agent CLIs and guides setup and login. Add a local project before or after setting up an account.

**Cmd+W** closes the window. Click Harn in the Dock to reopen it. **Cmd+Q** quits the UI. In both cases, the daemon and active runs continue. When idle, stop it under **Settings → Daemon → Stop Local Daemon** or run `harn daemon stop` (`./harn daemon stop` from the extracted folder).

To build a local trial bundle, install Rust with Edition 2024 support and the Xcode command line tools. Run these commands from the repository root. Verification defaults to the archive in `dist/macos/` for the workspace version and host architecture. You can also pass a ZIP file or staged directory.

```bash
cargo xtask package-macos
cargo xtask verify-macos
```

The build signs ad hoc by default. For Developer ID distribution, set `SIGN_IDENTITY` to your Developer ID Application identity and `NOTARY_PROFILE` to a configured notarytool keychain profile to submit and staple the app. Local verification does not establish Apple notarization.

### 2. Native desktop from source on macOS or Linux

Use Rust with Edition 2024 support and the Git and agent prerequisites above. On Linux, follow the [Ubuntu dependency and runtime guide](docs/desktop-linux.md). CI covers compilation and headless tests. Live Wayland and X11 sessions still need verification.

The following command builds `harnd` and then runs `harn-desktop` from the same directory. The desktop connects to an existing local `harnd` or starts it automatically.

```bash
cargo xtask desktop
```

### 3. Web workbench and CLI

For the Web UI, install Node.js and npm. If a desktop-launched daemon is already running, stop it when idle before starting the WebSocket bridge on the same home.

Terminal 1 — start `harnd` with the loopback WebSocket bridge:

```bash
cargo run -p harn-daemon -- --ws-listen 127.0.0.1:4869
```

Terminal 2 — install frontend dependencies and start Vite:

```bash
cd apps/web
npm install
npm run dev
```

Open `http://127.0.0.1:5173/` in your browser.

> **Want to explore the UI first without installing any agent or starting `harnd`?**
> Run only Terminal 2 and open `http://127.0.0.1:5173/?transport=mock`.

#### Your first two minutes in Harn

1. **Add your agents**: Open **Settings** (gear icon or `Ctrl+,` / `Cmd+,`) and add the local coding agents you use (**Codex**, **Antigravity**, **Qwen Code**, or **Cursor Agent**).
2. **Add a project**: Click `+` in the sidebar to add a local Git repository or folder, and optionally create a Git worktree for your task.
3. **Run agents together**: Open one or more threads in the same worktree (using the same or different agents), pick model / reasoning effort / permission mode, and send prompts — or queue follow-ups while a turn runs.
4. **Review & hand feedback across threads**: Click **Diff** (or press `Ctrl+Shift+D` / `Cmd+Shift+D`) to open the **Changes** panel, leave line comments on specific hunks, and batch-send them to whichever agent thread should address them.

#### Using the CLI

Use an instance ID from `provider ls` in place of `INSTANCE_ID`. The last command stops the shared daemon when idle.

```bash
cargo run -p harn-cli -- status --json
cargo run -p harn-cli -- project add /path/to/repo --json
cargo run -p harn-cli -- provider ls --json
cargo run -p harn-cli -- provider update INSTANCE_ID --label Work --json
cargo run -p harn-cli -- ws ls --json
cargo run -p harn-cli -- thread ls --json
cargo run -p harn-cli -- worker list --json
cargo run -p harn-cli -- daemon stop
```

To run an isolated instance without touching `~/.harn/`, pass `--data-dir` and `--socket` to `harnd` (and `--socket` or `HARN_SOCKET` to `harn`).

---

## Roadmap

Planned user-facing capabilities not yet implemented:

- **One-click cross-agent handoff**: Pass a task directly from one agent to another in the same or a child worktree, with a deterministic context snapshot and automatic permission downgrade for safety.
- **More coding agents & richer interactions**: Expand to additional agent runtimes and native capabilities (such as native steer, slash commands, and media attachments).
- **Built-in terminal**: A collapsible human shell per worktree right inside the workbench.
- **Live app preview & element picker**: Preview local dev servers beside your chat and click UI elements to attach context directly to a prompt.
- **Remote Linux hosts over SSH**: Connect to remote workspaces over SSH with automatic daemon setup and reconnection.
- **Linux distribution packages and Windows support**.
- **Mobile Web access** for monitoring tasks and handling approvals from smaller screens. Today the Web workbench connects to a local daemon.
- **Optional Linux resource limits** for workspace processes.

---

## For Contributors & Architecture

<details>
<summary>Monorepo layout, verification commands, and design docs</summary>

### Monorepo Layout

```text
.
├── AGENTS.md                   # Verification commands & Rust design conventions
├── Cargo.toml                  # Rust 2024 workspace root & shared lints
├── clippy.toml                 # Clippy configuration (test-only unwrap allowance)
├── crates/
│   ├── harn-paths/             # Local data, socket and daemon executable paths
│   ├── harn-client/            # Shared Rust RPC client and daemon startup for desktop and CLI
│   ├── harn-protocol/          # RPC DTOs, NDJSON framing & ts-rs TypeScript export
│   ├── harn-store/             # Embedded Turso single-writer store & schema
│   ├── harn-vcs/               # Git worktree lifecycle & structured diff engine
│   ├── harn-ledger/            # Quota snapshots, token ledger & isolated homes
│   ├── harn-agent/             # AgentDriver trait, native Codex & shared ACP driver (Agy/Qwen/Cursor)
│   ├── harn-daemon/            # Authoritative `harnd` daemon (Unix socket + WS bridge)
│   └── harn-cli/               # Machine-readable `harn` CLI client
├── apps/
│   ├── web/                    # React 19 + TypeScript + Vite workbench UI
│   └── desktop/                # Native GPUI workbench & static macOS packaging assets (packaging/macos/)
├── xtask/                      # Cargo tasks for development, verification & macOS packaging
└── docs/                       # Architecture, product specs, roadmap & spike reports
```

### Verification

After installing the npm dependencies in `apps/web`, run `cargo xtask check` from the repository root for both Rust and Web checks. Use `--rust-only` or `--web-only` to select one suite. The Rust suite also checks dependency isolation and runs Clippy on the release desktop.

Individual Rust workspace commands:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps
cargo test --workspace
```

Regenerate `apps/web/src/generated/protocol.ts` whenever `crates/harn-protocol` DTOs change:

```bash
cargo xtask update-ts
```

Web frontend:

```bash
cd apps/web
npm run typecheck
npm test
npm run build
```

### Design Documentation

See [docs/README.md](docs/README.md) for architecture, UX specs, roadmap status, and technical spike reports.

</details>

## License

Harn is available under the [MIT + NO CLAUDE License (MITNC-1.0)](LICENSE). It grants MIT-style permissions to use, modify, and redistribute Harn, subject to the exclusion of Anthropic and other parties defined in Section 2. Redistributions and derivative works must retain that exclusion.

Unless you explicitly state otherwise, contributions you submit for inclusion in Harn are licensed under MITNC-1.0 without additional terms or conditions.
