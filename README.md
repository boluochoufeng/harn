# Harn

**Harn** (`harn` CLI · `harnd` daemon · `~/.harn/`) is an open-source (MIT / Apache-2.0) Rust + Tauri v2 **Meta-Harness** workspace for heterogeneous coding agents, with zero default outbound telemetry.

## Monorepo Layout

```text
.
├── AGENTS.md        # Verification commands & non-lintable Rust design taste
├── Cargo.toml       # Rust 2024 virtual workspace root & workspace lints
├── clippy.toml      # Clippy config (test-only unwrap allowance)
├── crates/          # Core Rust crates (added incrementally by vertical slice)
├── apps/
│   ├── web/         # Shared React + TypeScript UI
│   └── desktop/     # Thin Tauri v2 shell + local/SSH harnd management
└── docs/            # Architecture, MVP spec, protocol baseline & spike reports
```

## Documentation

Start at [docs/README.md](docs/README.md) for the full design baseline and pre-coding technical spike reports (plus scrubbed offline replay fixtures).
