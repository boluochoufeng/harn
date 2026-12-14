import { describe, expect, it } from "vitest";
import type { FileDiff, WorkspaceDiffResult } from "@/generated/protocol";
import { parseCapturedPatch } from "@/lib/capturedPatch";
import { resolveDiffTarget, type DiffLineTarget } from "@/lib/diffTarget";

function makeDiffResult(
  files: FileDiff[],
  overrides?: Partial<WorkspaceDiffResult>,
): WorkspaceDiffResult {
  return {
    workspace_id: "ws_1",
    scope: "working_tree",
    detail: "full",
    base_ref: "main",
    files,
    total_additions: files.reduce((sum, f) => sum + f.additions, 0),
    total_deletions: files.reduce((sum, f) => sum + f.deletions, 0),
    is_truncated: false,
    ...overrides,
  };
}

describe("parseCapturedPatch", () => {
  it("parses multi-hunk patches, pure adds/deletes, no-newline markers, CRLF, and renames independently", () => {
    const raw = [
      "--- a/src/old_name.rs",
      "+++ b/src/new_name.rs",
      "@@ -10,4 +10,3 @@ fn first",
      " fn first() {",
      "-    old_a();",
      "-    old_b();",
      "+    new_a();",
      " }",
      "@@ -40,2 +39,3 @@ fn second",
      " fn second() {",
      "+    extra_call();",
      " }",
      "\\ No newline at end of file",
    ].join("\r\n");

    const parsed = parseCapturedPatch(raw, {
      oldPath: "src/old_name.rs",
      newPath: "src/new_name.rs",
    });

    expect(parsed.hasReliableCoords).toBe(true);
    expect(parsed.hunks).toHaveLength(2);

    const h1 = parsed.hunks[0]!;
    expect(h1.oldStart).toBe(10);
    expect(h1.newStart).toBe(10);
    // Deleted lines point to oldPath/old side with consecutive old line numbers
    const delLines = h1.lines.filter((l) => l.kind === "deleted");
    expect(delLines.map((l) => l.oldLine)).toEqual([11, 12]);
    expect(delLines[0]?.target.filePath).toBe("src/old_name.rs");
    expect(delLines[0]?.target.alternateFilePath).toBe("src/new_name.rs");
    expect(delLines[0]?.target.side).toBe("old");
    expect(delLines[0]?.target.startLine).toBe(11);
    expect(delLines[0]?.target.evidence.targetLines).toEqual(["    old_a();"]);
    expect(delLines[0]?.target.evidence.beforeContext).toEqual(["fn first() {"]);

    // Added line points to newPath/new side
    const addLine = h1.lines.find((l) => l.kind === "added");
    expect(addLine?.newLine).toBe(11);
    expect(addLine?.target.filePath).toBe("src/new_name.rs");
    expect(addLine?.target.side).toBe("new");

    // Second hunk handles `\ No newline at end of file` without advancing line counters
    const h2 = parsed.hunks[1]!;
    expect(h2.lines.some((l) => l.kind === "no_newline" && l.raw.includes("No newline"))).toBe(true);
    expect(h2.primaryTarget?.side).toBe("new");
    expect(h2.primaryTarget?.startLine).toBe(40);
    expect(h2.primaryTarget?.endLine).toBe(40);
    expect(h2.primaryTarget?.evidence.targetLines).toEqual(["    extra_call();"]);
  });

  it("handles pure-add and pure-delete patches and degrades cleanly on coordinate-less fragments", () => {
    const pureAdd = parseCapturedPatch("@@ -0,0 +1,2 @@\n+line one\n+line two", {
      oldPath: "new.rs",
      newPath: "new.rs",
    });
    expect(pureAdd.hasReliableCoords).toBe(true);
    expect(pureAdd.hunks[0]?.primaryTarget).toMatchObject({
      filePath: "new.rs",
      side: "new",
      startLine: 1,
      endLine: 2,
    });

    const pureDelete = parseCapturedPatch("@@ -1,2 +0,0 @@\n-gone one\n-gone two", {
      oldPath: "gone.rs",
      newPath: "gone.rs",
    });
    expect(pureDelete.hasReliableCoords).toBe(true);
    expect(pureDelete.hunks[0]?.primaryTarget).toMatchObject({
      filePath: "gone.rs",
      side: "old",
      startLine: 1,
      endLine: 2,
    });

    const fragment = parseCapturedPatch("+only fragment without hunk header", {
      oldPath: "frag.rs",
      newPath: "frag.rs",
    });
    expect(fragment.hasReliableCoords).toBe(false);
    expect(fragment.hunks).toHaveLength(0);

    const missing = parseCapturedPatch(undefined, { oldPath: "a.rs", newPath: "a.rs" });
    expect(missing.hasReliableCoords).toBe(false);
  });
});

describe("resolveDiffTarget", () => {
  const renamedFile: FileDiff = {
    status: "renamed",
    old_path: "src/legacy.rs",
    new_path: "src/modern.rs",
    additions: 1,
    deletions: 2,
    is_binary: false,
    is_truncated: false,
    hunks: [
      {
        header: "@@ -10,4 +15,3 @@ fn run",
        old_start: 10,
        old_count: 4,
        new_start: 15,
        new_count: 3,
        hunk_fingerprint: "v1:ren-1",
        lines: [
          { kind: "context", old_line: 10, new_line: 15, content: "fn run() {" },
          { kind: "deleted", old_line: 11, new_line: null, content: "    legacy_check();" },
          { kind: "deleted", old_line: 12, new_line: null, content: "    legacy_cleanup();" },
          { kind: "added", old_line: null, new_line: 16, content: "    modern_step();" },
          { kind: "context", old_line: 13, new_line: 17, content: "}" },
        ],
      },
    ],
  };

  it("matches Old side via old_path/old_line and New side via new_path/new_line on renames", () => {
    const diff = makeDiffResult([renamedFile]);

    const oldRes = resolveDiffTarget(diff, {
      workspaceId: "ws_1",
      scope: "working_tree",
      filePath: "src/legacy.rs",
      alternateFilePath: "src/modern.rs",
      side: "old",
      startLine: 11,
      endLine: 12,
      evidence: {
        targetLines: ["    legacy_check();", "    legacy_cleanup();"],
        beforeContext: ["fn run() {"],
        afterContext: ["}"],
      },
    });
    expect(oldRes.status).toBe("resolved");
    if (oldRes.status === "resolved") {
      expect(oldRes.filePath).toBe("src/legacy.rs");
      expect(oldRes.side).toBe("old");
      expect(oldRes.startLine).toBe(11);
      expect(oldRes.endLine).toBe(12);
      expect(oldRes.relocated).toBe(false);
      expect(oldRes.matchedLineKeys.size).toBe(2);
    }

    const newRes = resolveDiffTarget(diff, {
      workspaceId: "ws_1",
      scope: "working_tree",
      filePath: "src/modern.rs",
      side: "new",
      startLine: 16,
      endLine: 16,
      evidence: {
        targetLines: ["    modern_step();"],
        beforeContext: ["fn run() {"],
        afterContext: ["}"],
      },
    });
    expect(newRes.status).toBe("resolved");
    if (newRes.status === "resolved") {
      expect(newRes.filePath).toBe("src/modern.rs");
      expect(newRes.startLine).toBe(16);
      expect(newRes.relocated).toBe(false);
    }
  });

  it("relocates unique shifted lines and rejects rewritten or ambiguous duplicate snippets", () => {
    const shiftedDiff = makeDiffResult([
      {
        status: "modified",
        old_path: "src/app.rs",
        new_path: "src/app.rs",
        additions: 4,
        deletions: 0,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -1,3 +1,7 @@",
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 7,
            hunk_fingerprint: "v1:shift",
            lines: [
              { kind: "added", old_line: null, new_line: 1, content: "// inserted 1" },
              { kind: "added", old_line: null, new_line: 2, content: "// inserted 2" },
              { kind: "added", old_line: null, new_line: 3, content: "// inserted 3" },
              { kind: "context", old_line: 1, new_line: 4, content: "fn guard() {" },
              { kind: "added", old_line: null, new_line: 5, content: "    validate_token_strict();" },
              { kind: "context", old_line: 2, new_line: 6, content: "    commit_state();" },
              { kind: "context", old_line: 3, new_line: 7, content: "}" },
            ],
          },
        ],
      },
    ]);

    const baseTarget: DiffLineTarget = {
      workspaceId: "ws_1",
      scope: "working_tree",
      filePath: "src/app.rs",
      side: "new",
      startLine: 2,
      endLine: 2,
      hunkFingerprint: "v1:old-fp",
      evidence: {
        targetLines: ["    validate_token_strict();"],
        beforeContext: ["fn guard() {"],
        afterContext: ["    commit_state();"],
      },
    };

    const relocated = resolveDiffTarget(shiftedDiff, baseTarget);
    expect(relocated.status).toBe("resolved");
    if (relocated.status === "resolved") {
      expect(relocated.relocated).toBe(true);
      expect(relocated.startLine).toBe(5);
      expect(relocated.endLine).toBe(5);
    }

    // Ambiguous duplicate shifted snippets with identical context must be rejected.
    const ambiguousDiff = makeDiffResult([
      {
        status: "modified",
        old_path: "src/app.rs",
        new_path: "src/app.rs",
        additions: 8,
        deletions: 0,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -1,0 +1,8 @@",
            old_start: 1,
            old_count: 0,
            new_start: 1,
            new_count: 8,
            hunk_fingerprint: "v1:ambig",
            lines: [
              { kind: "added", old_line: null, new_line: 1, content: "// header" },
              { kind: "added", old_line: null, new_line: 2, content: "fn guard() {" },
              { kind: "added", old_line: null, new_line: 3, content: "    validate_token_strict();" },
              { kind: "added", old_line: null, new_line: 4, content: "    commit_state();" },
              { kind: "added", old_line: null, new_line: 5, content: "}" },
              { kind: "added", old_line: null, new_line: 6, content: "fn guard() {" },
              { kind: "added", old_line: null, new_line: 7, content: "    validate_token_strict();" },
              { kind: "added", old_line: null, new_line: 8, content: "    commit_state();" },
            ],
          },
        ],
      },
    ]);

    const ambiguous = resolveDiffTarget(ambiguousDiff, baseTarget);
    expect(ambiguous.status).toBe("unresolved");
    if (ambiguous.status === "unresolved") {
      expect(ambiguous.reason).toBe("ambiguous");
      expect(ambiguous.fallbackFileKey).toBeTruthy();
    }

    // Rewritten target content must never falsely highlight original line number.
    const rewrittenDiff = makeDiffResult([
      {
        status: "modified",
        old_path: "src/app.rs",
        new_path: "src/app.rs",
        additions: 1,
        deletions: 0,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -1,3 +1,3 @@",
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 3,
            hunk_fingerprint: "v1:old-fp",
            lines: [
              { kind: "context", old_line: 1, new_line: 1, content: "fn guard() {" },
              { kind: "added", old_line: null, new_line: 2, content: "    completely_different_logic();" },
              { kind: "context", old_line: 3, new_line: 3, content: "    commit_state();" },
            ],
          },
        ],
      },
    ]);
    const rewritten = resolveDiffTarget(rewrittenDiff, baseTarget);
    expect(rewritten.status).toBe("unresolved");
    if (rewritten.status === "unresolved") {
      expect(rewritten.reason).toBe("content_changed");
      expect(rewritten.fallbackFileKey).toBeTruthy();
    }

    // Reducing a 3-line function to just the captured call at L1 (zero comparable context lines)
    // must be rejected to stay aligned with daemon `-32012` reconciliation.
    const strippedContextDiff = makeDiffResult([
      {
        status: "modified",
        old_path: "src/app.rs",
        new_path: "src/app.rs",
        additions: 1,
        deletions: 2,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -1,3 +1,1 @@",
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 1,
            hunk_fingerprint: "v1:stripped",
            lines: [
              { kind: "added", old_line: null, new_line: 1, content: "    validate_token_strict();" },
            ],
          },
        ],
      },
    ]);
    const stripped = resolveDiffTarget(strippedContextDiff, baseTarget);
    expect(stripped).toMatchObject({ status: "unresolved", reason: "content_changed" });

    // On Old side, an identical hunk fingerprint preserves shifted match even if context lines fell
    // outside a minimal hunk, while a non-matching fingerprint with zero context matches rejects.
    const oldShiftedSameFp = makeDiffResult([
      {
        status: "modified",
        old_path: "src/app.rs",
        new_path: "src/app.rs",
        additions: 0,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: [
          {
            header: "@@ -1,1 +0,0 @@",
            old_start: 1,
            old_count: 1,
            new_start: 0,
            new_count: 0,
            hunk_fingerprint: "v1:old-fp",
            lines: [
              { kind: "deleted", old_line: 1, new_line: null, content: "    validate_token_strict();" },
            ],
          },
        ],
      },
    ]);
    const oldTarget: DiffLineTarget = { ...baseTarget, side: "old" };
    expect(resolveDiffTarget(oldShiftedSameFp, oldTarget)).toMatchObject({
      status: "resolved",
      startLine: 1,
      relocated: true,
    });
    const oldShiftedDiffFp = makeDiffResult([
      {
        ...oldShiftedSameFp.files[0]!,
        hunks: [{ ...oldShiftedSameFp.files[0]!.hunks[0]!, hunk_fingerprint: "v1:other-fp" }],
      },
    ]);
    expect(resolveDiffTarget(oldShiftedDiffFp, oldTarget)).toMatchObject({
      status: "unresolved",
      reason: "content_changed",
    });
  });

  it("reports scope_mismatch, file_missing, binary, and truncated honestly", () => {
    const scopeMismatch = resolveDiffTarget(makeDiffResult([renamedFile], { scope: "against_base" }), {
      workspaceId: "ws_1",
      scope: "working_tree",
      filePath: "src/modern.rs",
      side: "new",
      startLine: 16,
      endLine: 16,
    });
    expect(scopeMismatch).toMatchObject({
      status: "unresolved",
      reason: "scope_mismatch",
      expectedScope: "working_tree",
    });

    const missing = resolveDiffTarget(makeDiffResult([]), {
      workspaceId: "ws_1",
      scope: "working_tree",
      filePath: "src/gone.rs",
      side: "new",
      startLine: 1,
      endLine: 1,
    });
    expect(missing).toMatchObject({ status: "unresolved", reason: "file_missing", fallbackFileKey: null });

    const binary = resolveDiffTarget(
      makeDiffResult([
        {
          status: "modified",
          old_path: "assets/logo.png",
          new_path: "assets/logo.png",
          additions: 0,
          deletions: 0,
          is_binary: true,
          is_truncated: false,
          hunks: [],
        },
      ]),
      {
        workspaceId: "ws_1",
        scope: "working_tree",
        filePath: "assets/logo.png",
        side: "new",
        startLine: 1,
        endLine: 1,
      },
    );
    expect(binary).toMatchObject({ status: "unresolved", reason: "binary" });

    const truncated = resolveDiffTarget(
      makeDiffResult([
        {
          status: "modified",
          old_path: "big.rs",
          new_path: "big.rs",
          additions: 5000,
          deletions: 0,
          is_binary: false,
          is_truncated: true,
          hunks: [],
        },
      ]),
      {
        workspaceId: "ws_1",
        scope: "working_tree",
        filePath: "big.rs",
        side: "new",
        startLine: 10,
        endLine: 10,
      },
    );
    expect(truncated).toMatchObject({ status: "unresolved", reason: "truncated" });
  });
});
