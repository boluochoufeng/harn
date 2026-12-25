# Harn Documentation Index

## Platform Guides

- [Harn on Linux](desktop-linux.md) — Ubuntu dependencies, source builds, headless operation, and outstanding desktop verification.

## Core Design Baseline

- [Architecture Design Document](design/harn-architecture.md) — Living v1.3 architecture covering daemon ownership, the four runtime pillars, Turso storage, the current workspace, and native GPUI desktop integration.
- [Client Architecture and State Ownership](design/harn-client-architecture.md) — Roles of GPUI Desktop, React Web, and the CLI, the shared Rust RPC library (`harn-client`), snapshot recovery, and cross-client acceptance scenarios.
- [GPUI Desktop Development Plan](design/harn-gpui-plan.md) — Track D tasks and acceptance checks from the first native window through shared RPC, conversation recovery, Diff review, and desktop packaging.
- [MVP Product & Interaction Spec](design/harn-mvp-spec.md) — Initial Phase 0 MVP baseline (with top superseded notes for evolved decisions), spatial sidebar, `1:N` thread stage, diff annotations, deterministic Tab Hand Off, Design Mode preview, and exception-state contracts.
- [Conversation UX & Stage Spec](design/harn-conversation-ux-spec.md) — Finalized v2.2 conversation stage interaction & visual design: Turn document flow, single-slot inline-to-sticky live status, interleaved WorkRail, `Edited N file(s)` card, bottom-docked `QuestionDock`, multi-instance side panes, GFM/syntax rendering, daemon-owned `Queue next`, and rollout status.
- [Agy ACP Iteration Plan](design/harn-agy-acp-plan.md) — Model-specific reasoning effort, subscription and quota reporting, session instructions, approval metadata, `AcpDialect` / drift diagnostics, `elicitation.form`, and restart-after-interrupt, with live verification criteria.
- [Cross-Agent Worker Dispatch Design](design/harn-worker-dispatch-design.md) — Rust domain model (`ThreadRole`, `WorkerTaskTarget`, `WorkerRunStatus`, `WorkerDeliveryState`), single-TX Turso `worker_batches`/`worker_runs` with `WorkerCommitEffect`, `TurnInput` / unified wakeup arbitration, pre-allocated `WorkerBridgeAuth` & `harnd mcp-worker-bridge` 4-tool contract, `projection.snapshot_end` bounded resync, delivered `W1.1`–`W1.5` Slice 1 (plus `thread.delete` contract notes), and delivered `W2` (`W2.1` isolated `new_child` dispatch & diff summaries, `W2.2` `harn worker` CLI).
- [Product-Wide Domain Refactor Plan](design/harn-domain-refactor-plan.md) — Crate boundary consensus, Tier 1 pre-Worker foundation batches (R1 ✅ typed `EventPayload` & shared framing, R2 ✅ `DaemonRuntime` decomposition & store write hardening, R3 ✅ vendor capability SSOT + 5 bug fixes + subprocess/MCP hardening, R3.5 ✅ first-class `DriverKind` agents, R4 ✅ `workspace/` domain module consolidation), Tier 2 full-stack domain & Web slimming (T2.1–T2.4 ✅), and Tier 3 anti-bloat boundaries.
- [Protocol, Turso DDL & Rust Trait Baseline](design/harn-protocol-and-schema.md) — `0001_init.sql` schema, deterministic `ThreadStatus` state machine, wire RPC framing, and Rust 2024 trait skeletons (starting baseline prior to `crates/harn-protocol` SSOT).
- [Vertical Slice Roadmap](design/harn-roadmap-and-agents-guide.md) — Delivery history (through Worker Dispatch W2), remaining runtime and Web work, and [Track D](design/harn-roadmap-and-agents-guide.md#track-d) for the native desktop app and shared Rust client.

## Pre-Coding Technical Spikes

All pre-coding spikes passed empirical verification against live host CLIs:

- [Spike 1: `codex app-server` Protocol & `CODEX_HOME` Isolation](spikes/spike1-codex-app-server.md)
- [Spike 2: `agent-client-protocol` (`5.6.1`) Multi-Agent Verification](spikes/spike2-acp-agents.md)
- [Spike 3: Embedded `turso` (`0.8.4`) Async Storage & Linkage](spikes/spike3-turso-storage.md)
- [Spike 4: Cross-Agent Worker Dispatch (`stdio` MCP, Approvals, Modes & Write Protection)](spikes/spike4-worker-dispatch.md)
- [Scrubbed Offline Replay Fixtures](../crates/harn-agent/tests/fixtures/) — 12 PII-audited, schema/type-validated NDJSON fixtures (7 Codex + 5 ACP) located under `crates/harn-agent/tests/fixtures/`.
