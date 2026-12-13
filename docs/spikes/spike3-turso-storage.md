# Harn Spike 3 Findings Report: Embedded `turso` (`0.8.4`) Async Storage & Linkage

- **Date**: 2026-12-03
- **Verified Stack**: `turso 0.8.4`, `tokio 1.54.1`, `rustc 1.100.0` (Edition 2024) on Linux `x86_64` (`7.0.0-44-generic`)
- **Schema Tested**: Verbatim `0001_init.sql` from [harn-protocol-and-schema.md](../design/harn-protocol-and-schema.md) (10 `STRICT` tables, 7 indexes including partial index `idx_threads_focus` and `DESC` index `idx_checkpoints_ws`).

---

## 1. Critical Build Finding (Saved Slice 0 Immediately)

> [!WARNING]
> **`turso = "0.8.4"` with default features (`["mimalloc", "fts"]`) FAILS TO COMPILE on `rustc 1.100.0`!**
> `turso_core-0.8.4/index_method/fts/directory.rs:345` hits `E0308: mismatched types` (`DynVec::new_in` expects `Global`, found `DynAllocator`), and default `fts` also drags in ~150 extra crates (`tantivy`, `zstd-sys`, `icu_*`) plus `libmimalloc-sys`.

**Verified Fix for `[workspace.dependencies]` in Slice 0**:
```toml
turso = { version = "0.8.4", default-features = false, features = ["pure-rust-crypto"] }
```
- Compiles cleanly with **0 errors and 0 warnings** under `cargo clippy --all-targets -- -D warnings`.
- Drops `fts` (Tantivy), `zstd-sys`, and `libmimalloc-sys` completely.
- **Build-time toolchain note for Slice 5 CI**: Even with `default-features = false, features = ["pure-rust-crypto"]`, `turso_core 0.8.4` still builds `aegis`, `simsimd`, and `bindgen` (`clang-sys`) at compile time — so CI build containers need `clang`/`libclang-dev` installed (strictly build-time only; zero runtime dependency).

---

## 2. Verbatim `0001_init.sql` & Constraint Verification

All schema features in `harn-protocol-and-schema.md` executed **100% verbatim without a single SQL modification**:

| Check | Empirical Result |
| :--- | :--- |
| `PRAGMA journal_mode = WAL;` | **PASS** — returned `"wal"` |
| `PRAGMA foreign_keys = ON;` | **PASS** — enforced on inserts & deletes |
| `PRAGMA busy_timeout = 5000;` | **PASS** |
| `0001_init.sql` verbatim batch execution (10 `STRICT` tables + 7 indexes) | **PASS** — completed in **2.53 ms** |
| `STRICT` type enforcement | **PASS** — rejected `TEXT` in `INTEGER` column (`cannot store TEXT value in INTEGER column ... (19)`) |
| `CHECK` constraints | **PASS** — rejected invalid `driver_kind = 'claude'` (`CHECK constraint failed`) |
| `FOREIGN KEY ON DELETE RESTRICT` | **PASS** — blocked deleting referenced `provider_instances` row |
| `FOREIGN KEY ON DELETE SET NULL` | **PASS** — cleared `workspaces.parent_workspace_id` to `NULL` on parent delete |
| `FOREIGN KEY ON DELETE CASCADE` | **PASS** — deleted child `events` rows on `threads` delete |
| Partial index `idx_threads_focus` (`WHERE status IN (...)`) | **PASS** — `EXPLAIN QUERY PLAN` confirmed `SEARCH threads USING INDEX idx_threads_focus (status=?)` |
| Monotonic `events.seq` via `INSERT ... RETURNING seq` | **PASS** — strictly monotonic `1..=2000` |
| Non-UTF-8 `String::from_utf8_lossy` sanitization | **PASS** — round-tripped lossy replacement text cleanly in `events.payload_json` |
| File permissions `0600` on `state.db` | **PASS** — `0600` applied & preserved |

---

## 3. Async Concurrency, Durability & SQLite Format Compatibility

- **Single Writer Actor + 8 Concurrent Async Readers** (`tokio` multi-threaded runtime):
  - **2,000 sequential `INSERT INTO events ... RETURNING seq` writes** completed in **579.3 ms** (**3,453 writes/sec**) while 8 concurrent reader connections continuously executed `list_events_after` and `focus_counts` (`GROUP BY status`).
  - Total concurrent read queries completed during the write burst: **32,802 reads**, **0 `SQLITE_BUSY` / 0 errors**, final `seq = 2000`.
  - *(Note: direct 2-connection overlapping writes with `busy_timeout = 0` also recorded `0 + 0` errors in a 2×100 probe, likely due to fast per-statement completion; keeping the Single Writer Actor in `harn-store` remains essential to guarantee strictly serialized writes, deterministic `seq` ordering, and zero contention under heavier transactions.)*
- **Restart Durability**: Reopening `state.db` in a fresh `turso::Builder::new_local` instance verified all `2000` rows (`min_seq = 1`, `max_seq = 2000`).
- **Standard SQLite File Compatibility**: After closing Turso, Python's standard `sqlite3` module opened `state.db` cleanly:
  - `PRAGMA integrity_check;` → **`[('ok',)]`**
  - `SELECT COUNT(*) FROM events;` → **`[(2000,)]`**
  - All 10 tables intact — confirming Harn's architectural fallback guarantee (zero-migration escape hatch to standard SQLite if ever needed).

---

## 4. Single-Binary Dynamic Linkage Audit (`ldd`)

Compiled release binary (`spike3-turso`, unstripped `23 MiB`):
```text
linux-vdso.so.1
libgcc_s.so.1
libm.so.6
libc.so.6
/lib64/ld-linux-x86-64.so.2
```
- **Zero `libsqlite3.so`**, zero `libssl.so`, zero `libzstd.so` runtime dependencies.
- Highest required GLIBC symbol on this Ubuntu 26.04 host build: **`GLIBC_2.34`**, confirming Slice 5's plan to produce portable release binaries via a `glibc 2.28/2.31` container or `cargo-zigbuild` when shipping remote SSH `harnd` binaries to older Linux distros.
