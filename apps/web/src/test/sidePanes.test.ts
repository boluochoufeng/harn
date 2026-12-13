import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useSidePanes } from "@/state/useSidePanes";

describe("useSidePanes persistent multi-pane state machine", () => {
  it("starts closed with zero panes and preserves existing panes when adding via launcher", () => {
    const { result } = renderHook(() => useSidePanes());

    expect(result.current.inspectorOpen).toBe(false);
    expect(result.current.sidePanes).toHaveLength(0);

    act(() => result.current.openNewLauncherPane());
    expect(result.current.inspectorOpen).toBe(true);
    expect(result.current.sidePanes).toHaveLength(1);
    const firstId = result.current.sidePanes[0]!.id;

    act(() => result.current.assignPaneKind(firstId, "terminal"));
    expect(result.current.inspectorTab).toBe("terminal");

    // Clicking "+" again keeps Terminal alive and appends a second launcher pane
    act(() => result.current.openNewLauncherPane());
    expect(result.current.sidePanes).toHaveLength(2);
    expect(result.current.sidePanes[0]).toEqual({ id: firstId, kind: "terminal" });
    const secondId = result.current.sidePanes[1]!.id;

    // Can spawn a second independent terminal instance
    act(() => result.current.assignPaneKind(secondId, "terminal"));
    expect(result.current.sidePanes.map((p) => p.kind)).toEqual(["terminal", "terminal"]);

    // Appending a diff pane keeps both terminals intact
    act(() => result.current.toggleInspector("diff"));
    expect(result.current.sidePanes.map((p) => p.kind)).toEqual(["terminal", "terminal", "diff"]);

    // Assigning "diff" from a new launcher focuses the existing diff instead of duplicating
    act(() => result.current.openNewLauncherPane());
    const launcherId = result.current.activePaneId!;
    act(() => result.current.assignPaneKind(launcherId, "diff"));
    expect(result.current.sidePanes.map((p) => p.kind)).toEqual(["terminal", "terminal", "diff"]);
    expect(result.current.inspectorTab).toBe("diff");
  });

  it("hides panel without destroying panes and closes panes cleanly down to empty", () => {
    const { result } = renderHook(() => useSidePanes());

    act(() => result.current.toggleInspector("diff"));
    act(() => result.current.toggleInspector("preview"));
    expect(result.current.sidePanes).toHaveLength(2);

    // Toggling the active kind collapses visibility without destroying either pane
    act(() => result.current.toggleInspector("preview"));
    expect(result.current.inspectorOpen).toBe(false);
    expect(result.current.sidePanes).toHaveLength(2);

    // Closing both panes resets panel to closed & empty
    const [p1, p2] = result.current.sidePanes;
    act(() => result.current.closeSidePane(p2!.id));
    expect(result.current.sidePanes).toHaveLength(1);
    act(() => result.current.closeSidePane(p1!.id));
    expect(result.current.sidePanes).toHaveLength(0);
    expect(result.current.inspectorOpen).toBe(false);
  });
});
