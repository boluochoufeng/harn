import type { Workspace, WorkspaceId } from "@/generated/protocol";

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
