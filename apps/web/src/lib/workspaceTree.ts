import type { Thread, Workspace, WorkspaceId } from "@/generated/protocol";

/**
 * Collects all recursive descendants of `rootId` in breadth-first (parent-before-child) order,
 * guarding against cyclic parent pointers.
 */
export function collectDescendantWorkspaces(
  rootId: WorkspaceId,
  workspaces: readonly Workspace[],
): Workspace[] {
  const childrenByParent = new Map<WorkspaceId, Workspace[]>();
  for (const ws of workspaces) {
    if (!ws.parent_workspace_id || ws.parent_workspace_id === ws.id) continue;
    const list = childrenByParent.get(ws.parent_workspace_id);
    if (list) {
      list.push(ws);
    } else {
      childrenByParent.set(ws.parent_workspace_id, [ws]);
    }
  }

  const descendants: Workspace[] = [];
  const visited = new Set<WorkspaceId>([rootId]);
  const queue: WorkspaceId[] = [rootId];

  while (queue.length > 0) {
    const current = queue.shift()!;
    for (const child of childrenByParent.get(current) ?? []) {
      if (visited.has(child.id)) continue;
      visited.add(child.id);
      descendants.push(child);
      queue.push(child.id);
    }
  }

  return descendants;
}

export interface OrderedWorkspace {
  ws: Workspace;
  depth: number;
}

export function orderProjectWorkspaces(projectWorkspaces: Workspace[]): OrderedWorkspace[] {
  const sorted = [...projectWorkspaces].sort(
    (a, b) =>
      a.sort_order - b.sort_order ||
      a.created_at_ms - b.created_at_ms ||
      a.id.localeCompare(b.id),
  );
  const byId = new Set(sorted.map((w) => w.id));
  const childrenMap = new Map<string, Workspace[]>();
  const roots: Workspace[] = [];

  for (const ws of sorted) {
    const parentId = ws.parent_workspace_id;
    if (parentId && parentId !== ws.id && byId.has(parentId)) {
      const list = childrenMap.get(parentId) ?? [];
      list.push(ws);
      childrenMap.set(parentId, list);
    } else {
      roots.push(ws);
    }
  }

  const result: OrderedWorkspace[] = [];
  const visited = new Set<string>();

  const visit = (ws: Workspace, depth: number) => {
    if (visited.has(ws.id)) return;
    visited.add(ws.id);
    result.push({ ws, depth });
    for (const child of childrenMap.get(ws.id) ?? []) {
      visit(child, depth + 1);
    }
  };

  for (const root of roots) {
    visit(root, 0);
  }

  // Fallback for cyclic parent references so no workspace is ever dropped from the sidebar.
  for (const ws of sorted) {
    if (!visited.has(ws.id)) {
      visit(ws, 0);
    }
  }

  return result;
}

export function getWorkspaceDisplayTitle(
  ws: Workspace,
  isRoot: boolean,
  wsThreads: readonly Thread[],
): string {
  const trimmedName = ws.name.trim();
  if (!isRoot && trimmedName.length > 0 && trimmedName !== ws.branch_or_change) {
    return trimmedName;
  }
  let firstUserThread: Thread | null = null;
  for (const thread of wsThreads) {
    if (thread.role.kind !== "user") continue;
    if (
      firstUserThread === null ||
      thread.created_at_ms < firstUserThread.created_at_ms ||
      (thread.created_at_ms === firstUserThread.created_at_ms &&
        thread.id.localeCompare(firstUserThread.id) < 0)
    ) {
      firstUserThread = thread;
    }
  }
  const threadTitle = firstUserThread?.title.trim();
  if (threadTitle) return threadTitle;
  return trimmedName || ws.branch_or_change;
}

export function sameWorkspaceIds(a: readonly WorkspaceId[], b: readonly WorkspaceId[]): boolean {
  const left = new Set(a);
  const right = new Set(b);
  return left.size === right.size && [...left].every((id) => right.has(id));
}
