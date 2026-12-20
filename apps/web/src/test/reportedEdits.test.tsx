import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ReportedEdits } from "@/components/stage/ReportedEdits";
import type { FileChangeEntry } from "@/generated/protocol";

const ROOT = "/workspace/harn";

describe("ReportedEdits", () => {
  it("renders a foldable Edited N file(s) header with aggregate stats and Review jump", () => {
    const onJumpToDiff = vi.fn();
    const singleChange: FileChangeEntry[] = [
      {
        path: `${ROOT}/src/auth.rs`,
        change: { kind: "update" },
        diff: "@@ -1,2 +1,3 @@\n fn auth() {\n-old();\n+new_one();\n+new_two();\n }",
      },
    ];

    const { rerender, container } = render(
      <ReportedEdits
        changes={singleChange}
        root={ROOT}
        turnKey="turn_1"
        turnIndex={1}
        onJumpToDiff={onJumpToDiff}
      />,
    );

    const cardHeader = screen.getByRole("button", { name: /Edited 1 file/i });
    expect(cardHeader).toHaveAttribute("aria-expanded", "true");
    expect(cardHeader).toHaveTextContent("+2");
    expect(cardHeader).toHaveTextContent("−1");
    expect(container.querySelectorAll("[data-file-status]")).toHaveLength(0);
    expect(screen.getByTitle("src/auth.rs")).toBeInTheDocument();

    // Header toggles the entire file list body.
    fireEvent.click(cardHeader);
    expect(cardHeader).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTitle("src/auth.rs")).toBeNull();
    fireEvent.click(cardHeader);
    expect(cardHeader).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByTitle("src/auth.rs")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(onJumpToDiff).toHaveBeenCalledWith({
      paths: ["src/auth.rs"],
      turnKey: "turn_1",
      turnIndex: 1,
      sourceLabel: "Edited 1 file",
    });

    const multiChanges: FileChangeEntry[] = [
      ...singleChange,
      {
        path: `${ROOT}/src/new_helper.rs`,
        change: { kind: "create" },
        diff: "@@ -0,0 +1,3 @@\n+pub fn a() {}\n+pub fn b() {}\n+pub fn c() {}",
      },
    ];

    rerender(
      <ReportedEdits
        changes={multiChanges}
        root={ROOT}
        turnKey="turn_1"
        turnIndex={1}
        onJumpToDiff={onJumpToDiff}
      />,
    );

    const multiHeader = screen.getByRole("button", { name: /Edited 2 files/i });
    expect(multiHeader).toHaveTextContent("+5");
    expect(multiHeader).toHaveTextContent("−1");
  });

  it("splits nested and renamed paths cleanly and opens Diff via the sibling arrow button without toggling expansion", () => {
    const onJumpToDiff = vi.fn();
    const changes: FileChangeEntry[] = [
      {
        path: `${ROOT}/apps/web/src/components/stage/ReportedEdits.tsx`,
        change: { kind: "update" },
        diff: "@@ -1 +1,2 @@\n-a\n+b\n+c",
      },
      {
        path: `${ROOT}/src/old_guard.rs`,
        change: { kind: "update", move_path: `${ROOT}/src/new_guard.rs` },
        diff: "@@ -1 +1 @@\n-old\n+new",
      },
      {
        path: `${ROOT}/pkg/a/guard.rs`,
        change: { kind: "update", move_path: `${ROOT}/pkg/b/guard.rs` },
        diff: "",
      },
      {
        path: `${ROOT}/pkg/a/old.rs`,
        change: { kind: "update", move_path: `${ROOT}/pkg/b/new.rs` },
        diff: "@@ -1 +0,0 @@\n-removed",
      },
    ];

    render(
      <ReportedEdits
        changes={changes}
        root={ROOT}
        turnKey="turn_2"
        turnIndex={2}
        onJumpToDiff={onJumpToDiff}
      />,
    );

    const nestedRow = screen.getByTitle("apps/web/src/components/stage/ReportedEdits.tsx");
    expect(nestedRow).toHaveAttribute("aria-expanded", "false");
    expect(within(nestedRow).getByText("M")).toBeInTheDocument();
    expect(within(nestedRow).getByText("ReportedEdits.tsx")).toBeInTheDocument();
    expect(within(nestedRow).getByText("apps/web/src/components/stage")).toBeInTheDocument();

    const sameDirRename = screen.getByTitle("src/old_guard.rs → src/new_guard.rs");
    expect(within(sameDirRename).getByText("R")).toBeInTheDocument();
    expect(within(sameDirRename).getByText("old_guard.rs → new_guard.rs")).toBeInTheDocument();
    expect(within(sameDirRename).getByText("src")).toBeInTheDocument();

    const pureMove = screen.getByTitle("pkg/a/guard.rs → pkg/b/guard.rs");
    expect(within(pureMove).getByText("R")).toBeInTheDocument();
    expect(within(pureMove).getByText("guard.rs")).toBeInTheDocument();
    expect(within(pureMove).getByText("pkg/a → pkg/b")).toBeInTheDocument();

    const moveRename = screen.getByTitle("pkg/a/old.rs → pkg/b/new.rs");
    expect(within(moveRename).getByText("R")).toBeInTheDocument();
    expect(within(moveRename).getByText("new.rs")).toBeInTheDocument();
    expect(within(moveRename).getByText("pkg/b ← pkg/a/old.rs")).toBeInTheDocument();

    const expectedPaths = [
      "apps/web/src/components/stage/ReportedEdits.tsx",
      "src/old_guard.rs",
      "src/new_guard.rs",
      "pkg/a/guard.rs",
      "pkg/b/guard.rs",
      "pkg/a/old.rs",
      "pkg/b/new.rs",
    ];

    fireEvent.click(
      screen.getByRole("button", {
        name: "Open apps/web/src/components/stage/ReportedEdits.tsx in Diff",
      }),
    );
    expect(nestedRow).toHaveAttribute("aria-expanded", "false");
    expect(onJumpToDiff).toHaveBeenLastCalledWith({
      target: "apps/web/src/components/stage/ReportedEdits.tsx",
      paths: expectedPaths,
      turnKey: "turn_2",
      turnIndex: 2,
      sourceLabel: "apps/web/src/components/stage/ReportedEdits.tsx",
    });

    fireEvent.click(
      screen.getByRole("button", {
        name: "Open src/old_guard.rs → src/new_guard.rs in Diff",
      }),
    );
    expect(sameDirRename).toHaveAttribute("aria-expanded", "false");
    expect(onJumpToDiff).toHaveBeenLastCalledWith({
      target: "src/new_guard.rs",
      paths: expectedPaths,
      turnKey: "turn_2",
      turnIndex: 2,
      sourceLabel: "src/old_guard.rs → src/new_guard.rs",
    });
  });

  it("caps visible file rows at 5 and toggles overflow expansion with aria-expanded", () => {
    const changes: FileChangeEntry[] = Array.from({ length: 7 }, (_, i) => ({
      path: `${ROOT}/src/file_${i + 1}.rs`,
      change: { kind: i === 6 ? "delete" : "update" },
      diff: `@@ -1 +1 @@\n-old_${i + 1}\n+new_${i + 1}`,
    }));

    render(<ReportedEdits changes={changes} root={ROOT} onJumpToDiff={vi.fn()} />);

    expect(screen.getByTitle("src/file_1.rs")).toBeInTheDocument();
    expect(screen.getByTitle("src/file_5.rs")).toBeInTheDocument();
    expect(screen.queryByTitle("src/file_6.rs")).toBeNull();
    expect(screen.queryByTitle("src/file_7.rs")).toBeNull();

    const overflowToggle = screen.getByRole("button", { name: "Show 2 more files" });
    expect(overflowToggle).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(overflowToggle);
    expect(screen.getByTitle("src/file_6.rs")).toBeInTheDocument();
    expect(screen.getByTitle("src/file_7.rs")).toBeInTheDocument();

    const collapseToggle = screen.getByRole("button", { name: "Show fewer files" });
    expect(collapseToggle).toHaveAttribute("aria-expanded", "true");

    fireEvent.click(collapseToggle);
    expect(screen.queryByTitle("src/file_6.rs")).toBeNull();
    expect(screen.getByRole("button", { name: "Show 2 more files" })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
  });

  it("expands each file's inline diff independently with hunk/line jumps, tinted coordinate-less fallback, and empty state", () => {
    const onJumpToDiff = vi.fn();
    const changes: FileChangeEntry[] = [
      {
        path: `${ROOT}/src/mod_1.rs`,
        change: { kind: "update" },
        diff: "@@ -10,1 +10,1 @@ fn work_1\n-    old_1();\n+    new_1();",
      },
      {
        path: `${ROOT}/src/mod_2.rs`,
        change: { kind: "update" },
        diff: "-removed raw line\n+added raw line\ncontext raw line",
      },
      {
        path: `${ROOT}/src/empty.rs`,
        change: { kind: "update" },
        diff: "",
      },
    ];

    render(
      <ReportedEdits
        changes={changes}
        root={ROOT}
        turnKey="turn_patch"
        turnIndex={3}
        onJumpToDiff={onJumpToDiff}
      />,
    );

    expect(screen.queryByText("Captured patch")).toBeNull();
    expect(screen.queryByText(/old_1/)).toBeNull();
    expect(screen.queryByText(/added raw line/)).toBeNull();

    // Expanding file 1 reveals ONLY file 1's diff.
    const row1 = screen.getByTitle("src/mod_1.rs");
    fireEvent.click(row1);
    expect(row1).toHaveAttribute("aria-expanded", "true");
    expect(
      screen.getByRole("button", { name: "Jump to src/mod_1.rs hunk @@ -10,1 +10,1 @@ fn work_1" }),
    ).toBeInTheDocument();
    expect(screen.queryByText("+added raw line")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Jump to src/mod_1.rs new line 10" }));
    expect(onJumpToDiff).toHaveBeenLastCalledWith(
      expect.objectContaining({
        lineTarget: expect.objectContaining({
          filePath: "src/mod_1.rs",
          side: "new",
          startLine: 10,
          endLine: 10,
        }),
        turnKey: "turn_patch",
        turnIndex: 3,
      }),
    );

    // Expanding file 2 keeps file 1 open and renders honest tinted raw lines without line-number buttons.
    const row2 = screen.getByTitle("src/mod_2.rs");
    fireEvent.click(row2);
    expect(row1).toHaveAttribute("aria-expanded", "true");
    expect(row2).toHaveAttribute("aria-expanded", "true");
    const addedRaw = screen.getByText("+added raw line");
    const deletedRaw = screen.getByText("-removed raw line");
    expect(addedRaw).toHaveStyle({
      background: "var(--harn-diff-add-bg)",
      color: "var(--harn-diff-add-fg)",
    });
    expect(deletedRaw).toHaveStyle({
      background: "var(--harn-diff-del-bg)",
      color: "var(--harn-diff-del-fg)",
    });
    expect(screen.queryByRole("button", { name: /Jump to src\/mod_2\.rs/i })).toBeNull();

    // Expanding file 3 with empty diff shows an honest placeholder.
    fireEvent.click(screen.getByTitle("src/empty.rs"));
    expect(screen.getByText("No textual diff reported.")).toBeInTheDocument();

    // Collapsing file 1 hides only file 1's diff.
    fireEvent.click(row1);
    expect(row1).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: /Jump to src\/mod_1\.rs/i })).toBeNull();
    expect(screen.getByText("+added raw line")).toBeInTheDocument();
  });
});
