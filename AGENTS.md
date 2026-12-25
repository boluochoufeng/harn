# AGENTS.md

Harn (`harn` / `harnd`) is a Rust 2024 monorepo. Design specs and spike reports live in `docs/README.md` as evolving references — when current code or user instructions diverge from earlier docs, follow the code and latest user direction.

## Compatibility & Breaking Changes

Harn is in active pre-release development: do **not** preserve backwards compatibility with older Harn versions. Prefer clean breaking changes across any Harn-owned interface, data format, or implementation whenever they produce better product design, architecture, or simpler code.

## Verification

- Run `cargo xtask check` for the Rust and Web gates, including dependency isolation and release desktop Clippy. Use `--rust-only` or `--web-only` to select a suite. Run `cargo xtask update-ts` to regenerate protocol bindings.
- Rust workspace (lints and test-only `unwrap` rules are enforced via `Cargo.toml` and `clippy.toml`; regenerate TS bindings with `HARN_UPDATE_TS=1 cargo test -p harn-protocol` when protocol types change):
  ```bash
  cargo fmt --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo doc --workspace --no-deps
  cargo test --workspace
  ```
- Web frontend (`apps/web`):
  ```bash
  (cd apps/web && npm run typecheck && npm test && npm run build)
  ```
- For fast iteration, prefer targeted checks (`cargo test -p <crate>`).

## Rust Design Taste

Only conventions that `rustfmt`/`clippy` cannot enforce belong here:
- Prefer semantic newtypes (`WorkspaceId`, `ThreadId`, `EventSeq`) over raw `String`/`i64` for domain identifiers.
- Avoid `bool` parameters in public or cross-crate signatures; use descriptive enums (`RemoveMode::Safe | Force`).
- Model domain state with data-carrying enums so invalid states are unrepresentable; mark cross-crate enums `#[non_exhaustive]`.
- Library crates return typed `thiserror` errors (`Error + Send + Sync + 'static`), never `anyhow::Error`; reserve `anyhow` for binaries.
- Every `.expect("reason")` must state the violated invariant, not restate the condition.
- Keep `Drop` non-blocking and infallible; expose explicit async `close()` for graceful teardown.

## Architecture & Module Boundaries

- **Encapsulation drives placement**: start with the narrowest visibility (`private` → `pub(super)` → `pub(crate)` → `pub`); keep implementation details inside their owning module and place shared abstractions at the lowest common ancestor.
- **Organize by domain with one canonical path**: group crates, modules, and UI features by domain capability rather than catch-all buckets (`utils`, `helpers`, `common`); keep internal submodules private and re-export explicitly without duplicate public paths.
- **Evolve boundaries with growth**: keep peer modules flat until a domain develops private subcomponents (nest a submodule) or needs an enforced compile/dependency boundary (split a crate); when introducing a new boundary, pull its private helpers inside it immediately.

## Comments & Documentation

- Start every module with a single-line `//!` responsibility summary, and document every `pub` item/field with a concise third-person `///` summary sentence (no "This function..." padding) that adds information beyond its name or type.
- Use intra-doc links (`` [`Type`] ``) and canonical Rustdoc sections (`# Examples` with `?`, `# Errors`, `# Panics`, `# Safety`), kept warning-free under `cargo doc --workspace --no-deps`; document **Cancel safety** on async methods intended for `tokio::select!`.
- Encode invariants in types first; use brief `//` inline comments strictly for **why** and invariants the compiler cannot check (state/ordering invariants, empirical protocol/vendor quirks, concurrency/backpressure choices). Describe the current end state—never change diaries or design essays—and leave self-explanatory code uncommented.
- Require `// SAFETY:` on every `unsafe` block/impl, and prefer `#[expect(clippy::..., reason = "...")]` over `#[allow(...)]` (outside generated code) so stale suppressions warn automatically.
- Extract protocol/wire magic values and tuning limits into named `const`s with a one-line doc comment stating their origin and impact.
