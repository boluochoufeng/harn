# Harn Documentation Index

## Core Design Baseline

- [Architecture Design Document](design/harn-architecture.md) — Meta-Harness philosophy, four orthogonal pillars, Turso storage invariants, Cargo workspace layout, and phased roadmap.
- [MVP Product & Interaction Spec](design/harn-mvp-spec.md) — Spatial sidebar, Focus Bar, `1:N` thread stage, diff annotations, deterministic Tab Hand Off, Design Mode preview, and exception-state contracts.
- [Conversation UX & Stage Spec](design/harn-conversation-ux-spec.md) — Finalized v2 conversation stage interaction & visual design: left-aligned Turn document flow, single-slot inline-to-sticky live status, interleaved WorkRail, GFM/syntax rendering, daemon-owned `Queue next`, and 3-phase rollout.
- [Agy ACP Iteration Plan](design/harn-agy-acp-plan.md) — Model-specific reasoning effort, subscription and quota reporting, session instructions, and approval metadata, with live verification criteria.
- [Cross-Agent Worker Dispatch Design](design/harn-worker-dispatch-design.md) — First-class worker threads, `TurnInput` / unified wakeup arbitration, `harnd mcp-worker-bridge` 4-tool contract, best-effort review defaults, and Slice 1/2 rollout aligned to catalog sync.
- [Product-Wide Domain Refactor Plan](design/harn-domain-refactor-plan.md) — Crate boundary consensus, Tier 1 pre-Worker foundation batches (R1 ✅ typed `EventPayload` & shared framing, R2 ✅ `DaemonRuntime` decomposition & store write hardening, R3 ✅ vendor capability SSOT + 5 bug fixes + subprocess/MCP hardening, R3.5 ✅ first-class `DriverKind` agents, R4 ✅ `workspace/` domain module consolidation), Tier 2 full-stack domain & Web slimming (T2.1–T2.4 ✅), and Tier 3 anti-bloat boundaries.
- [Protocol, Turso DDL & Rust Trait Baseline](design/harn-protocol-and-schema.md) — `0001_init.sql` schema, deterministic `ThreadStatus` state machine, wire RPC framing, and Rust 2024 trait skeletons (starting baseline prior to `crates/harn-protocol` SSOT).
- [Vertical Slice Roadmap](design/harn-roadmap-and-agents-guide.md) — Completed pre-coding Spikes 1–3 and Phase 0 dual-track sub-slices (`0.1`–`0.3`, Track A/B, `C1`).

## Pre-Coding Technical Spikes

All pre-coding spikes passed empirical verification against live host CLIs:

- [Spike 1: `codex app-server` Protocol & `CODEX_HOME` Isolation](spikes/spike1-codex-app-server.md)
- [Spike 2: `agent-client-protocol` (`5.6.1`) Multi-Agent Verification](spikes/spike2-acp-agents.md)
- [Spike 3: Embedded `turso` (`0.8.4`) Async Storage & Linkage](spikes/spike3-turso-storage.md)
- [Spike 4: Cross-Agent Worker Dispatch (`stdio` MCP, Approvals, Modes & Write Protection)](spikes/spike4-worker-dispatch.md)
- [Scrubbed Offline Replay Fixtures](../crates/harn-agent/tests/fixtures/) — 11 PII-audited, schema/type-validated NDJSON fixtures (7 Codex + 4 ACP) located under `crates/harn-agent/tests/fixtures/`.
