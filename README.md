# Harn

**Harn** (`harn` CLI · `harnd` daemon · `~/.harn/`) is an open-source (`MIT OR Apache-2.0`) Rust 2024 + React **Meta-Harness** workbench for running heterogeneous coding agents side by side across Git worktrees, with zero default outbound telemetry.

> **Status:** Active pre-release development. The Rust daemon, CLI, storage layer, VCS/diff engine, Codex/ACP drivers, and React web workbench are functional locally; the Tauri desktop shell, embedded PTY, local preview proxy, Tab Hand Off engine, and SSH remote bootstrap are still on the roadmap.

## Key Capabilities (Implemented)

- **Heterogeneous agent runtimes (`crates/harn-agent`, `crates/harn-ledger`)**
  - Native `codex app-server` driver with Harn's 4-mode permission model (`own` / `ask` / `auto` / `full-access`), honest policy readback, and Unix PGID process-tree reaping.
  - Generic ACP driver (`agent-client-protocol`) tested against `agy`, `cursor-agent`, and `qwen`, including per-model reasoning effort probing, subscription tier & quota-pool reporting, per-instance system instructions, and `auto_review` metadata.
  - Multi-account credential isolation (`CODEX_HOME` / XDG home overrides) and quota/token tracking.
- **Authoritative daemon & durable state (`crates/harn-daemon`, `crates/harn-store`)**
  - Local Unix socket + optional loopback-only WebSocket JSON-RPC 2.0 server with code-as-SSOT TypeScript bindings (`crates/harn-protocol` via `ts-rs`).
  - Embedded Turso single-writer store (`~/.harn/state.db`) with deterministic `ThreadStatus` transitions, monotonic `EventSeq` subscriptions, daemon-owned persisted follow-up queues (`Queue next`), per-turn plans, structured prompt attachments, and secret-answer redaction.
- **Git worktree lifecycle & precision diff review (`crates/harn-vcs`, `apps/web`)**
  - Parent/child Git worktree creation, safe/force removal, dirty-workspace and branch-in-use preflight checks, and read-only `WorkingTree` / `AgainstBase` structured diffs.
  - Dual-side (`Old` / `New`) line and range review annotations with atomic `annotation.send_batch` anchor validation, `Captured patch` & `diff_note` jump-to-hunk navigation, unique shift relocation, staleness/disconnect protection, persisted `sent_turn_id` (`View message`) backlinks, and cross-thread origin/draft restoration.
- **Web workbench & CLI (`apps/web`, `crates/harn-cli`)**
  - React 19 + TypeScript workbench featuring a fixed spatial sidebar, unified Settings & Providers onboarding, streaming-isolated turn timeline, GFM/syntax-highlighted code blocks, `WorkRail`, inline approval cards, and in-thread trace search (`Mod+F`).
  - Scriptable `harn` CLI (`status`, `project`, `ws`, `provider`, `thread`) with `--json` output.

## Roadmap (Not Yet Implemented)

- Embedded human PTY (`harn-shell` / `shell.*`)
- Deterministic Tab Hand Off engine (`thread.hand_off` + permission downgrade flow)
- Local reverse-proxy preview & DOM picker (`harn-preview` / `preview.*`)
- SSH remote `harnd` bootstrap & port tunneling (`A4` / `B5`)
- Native Tauri v2 desktop wrapper (`apps/desktop`) and Linux cgroups v2 sandboxing (`harn-sandbox`)

See [docs/design/harn-roadmap-and-agents-guide.md](docs/design/harn-roadmap-and-agents-guide.md) for slice-by-slice status.

## Quick Start

### Prerequisites

- **Rust** toolchain supporting Rust Edition 2024
- **Node.js** & `npm` (for `apps/web`)
- **Git >= 2.36** (required for `git worktree list --porcelain -z`)
- Optional local agent CLIs on `PATH`: `codex`, `agy`, `cursor-agent`, or `qwen`

### 1. Run `harnd` and the Web Workbench

Start the daemon with the loopback WebSocket bridge enabled (default port `4869`):

```bash
cargo run -p harn-daemon -- --ws-listen 127.0.0.1:4869
```

In a second terminal, install frontend dependencies and launch Vite (proxies `/ws` to `http://127.0.0.1:4869` by default):

```bash
cd apps/web
npm install
npm run dev
```

Open `http://127.0.0.1:5173/` in your browser:
- Default: connects live to `harnd` via `/ws` (override with `?ws=ws://127.0.0.1:<port>` or `HARN_WS_TARGET`).
- Offline UI preview without `harnd`: open `http://127.0.0.1:5173/?transport=mock`.

### 2. Use the `harn` CLI

```bash
cargo run -p harn-cli -- status --json
cargo run -p harn-cli -- project add /path/to/repo --json
cargo run -p harn-cli -- provider ls --json
cargo run -p harn-cli -- ws ls --json
cargo run -p harn-cli -- thread ls --json
```

Pass `--data-dir` / `--socket` to `harnd` (and `--socket` or `HARN_SOCKET` to `harn`) to run completely isolated test instances without touching `~/.harn`.

## Monorepo Layout

```text
.
├── AGENTS.md                   # Verification commands & Rust design conventions
├── Cargo.toml                  # Rust 2024 virtual workspace root & shared lints
├── clippy.toml                 # Clippy configuration (test-only unwrap allowance)
├── crates/
│   ├── harn-protocol/          # Code-as-SSOT RPC DTOs, NDJSON framing & ts-rs export
│   ├── harn-store/             # Embedded Turso single-writer persistence & migrations
│   ├── harn-vcs/               # Git worktree lineage & structured diff engine
│   ├── harn-ledger/            # Credential isolation, quota snapshots & token ledger
│   ├── harn-agent/             # AgentDriver trait, native Codex & generic ACP drivers
│   ├── harn-daemon/            # Authoritative `harnd` daemon (Unix socket + WS bridge)
│   └── harn-cli/               # Machine-readable `harn` CLI client
├── apps/
│   ├── web/                    # React 19 + TypeScript + Vite workbench UI
│   └── desktop/                # Placeholder for future thin Tauri v2 desktop shell
└── docs/                       # Architecture, MVP & UX specs, and spike reports
```

## Development & Verification

### Rust Workspace

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps
cargo test --workspace
```

When protocol DTOs in `crates/harn-protocol` change, regenerate `apps/web/src/generated/protocol.ts`:

```bash
HARN_UPDATE_TS=1 cargo test -p harn-protocol
```

### Web Frontend

```bash
cd apps/web
npm run typecheck
npm test
npm run build
```

## Documentation

Start at [docs/README.md](docs/README.md) for the full documentation index, including:

- [Architecture Design](docs/design/harn-architecture.md)
- [MVP Product & Interaction Spec](docs/design/harn-mvp-spec.md)
- [Conversation UX & Stage Spec](docs/design/harn-conversation-ux-spec.md)
- [Agy ACP Iteration Plan](docs/design/harn-agy-acp-plan.md)
- [Vertical Slice Roadmap](docs/design/harn-roadmap-and-agents-guide.md)
- [Pre-Coding Technical Spikes](docs/README.md#pre-coding-technical-spikes)

## License

Dual-licensed under **MIT OR Apache-2.0** (as declared in [Cargo.toml](Cargo.toml)).
