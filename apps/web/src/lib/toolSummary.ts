import type { FileChangeEntry } from "@/generated/protocol";
import type { CommandAction, ToolCallKind } from "@/rpc/eventPayloads";

export type ToolIconKind =
  | "read"
  | "list"
  | "search"
  | "edit"
  | "fetch"
  | "think"
  | "sub_agent"
  | "image_generation"
  | "shell"
  | "tool";

export interface ToolStepSummary {
  icon: ToolIconKind;
  /** Protocol-derived step kind label (e.g. "Read", "Search", "List", "Edit", "Shell", "Tool"). */
  action: string;
  /** Concise target reported directly by the provider (file path, query, description, or command). */
  target: string;
  /** Number of additional structured protocol actions/files beyond the displayed summary. */
  extraCount: number;
  /** Unwrapped raw command string for on-demand expansion / copy, if command_execution. */
  fullCommand: string | null;
}

/**
 * Strips outer shell launcher wrappers (`/usr/bin/zsh -lc '...'`, `/bin/bash -lc "..."`)
 * ONLY when doing so is syntactically lossless (no inner quotes or double-quote escapes),
 * preserving a directly runnable command otherwise.
 */
export function stripShellWrapper(raw: string): string {
  const trimmed = raw.trim();
  const match =
    /^(?:\/[\w./-]+\/)?(?:zsh|bash|sh|fish)\s+-(?:lc|c)\s+([\s\S]+)$/.exec(trimmed);
  if (!match) return trimmed;
  const inner = match[1]!.trim();
  if (inner.length < 2) return trimmed;
  if (inner.startsWith("'") && inner.endsWith("'")) {
    const body = inner.slice(1, -1);
    return body.includes("'") ? trimmed : body.trim();
  }
  if (inner.startsWith('"') && inner.endsWith('"')) {
    const body = inner.slice(1, -1);
    return body.includes('"') || body.includes("\\") ? trimmed : body.trim();
  }
  return trimmed;
}

function shortPath(rawPath: string): string {
  const cleaned = rawPath.replace(/[/\\]+$/, "");
  if (!cleaned || cleaned === ".") return ".";
  const parts = cleaned.split(/[/\\]/).filter(Boolean);
  if (parts.length <= 1) return cleaned;
  const base = parts[parts.length - 1]!;
  const parent = parts[parts.length - 2]!;
  if (
    /^(?:lib|mod|main|index)\.[a-z0-9]+$/i.test(base) ||
    base === "Cargo.toml" ||
    base === "package.json" ||
    base === "README.md"
  ) {
    return `${parent}/${base}`;
  }
  return base;
}

export function describeCommandAction(action: CommandAction): {
  icon: ToolIconKind;
  action: string;
  target: string;
} {
  switch (action.kind) {
    case "read":
      return {
        icon: "read",
        action: "Read",
        target: action.name?.trim() || shortPath(action.path),
      };
    case "list_files":
      return {
        icon: "list",
        action: "List",
        target: action.path ? shortPath(action.path) : ".",
      };
    case "search": {
      const parts = [
        action.query?.trim(),
        action.path ? shortPath(action.path) : undefined,
      ].filter((v): v is string => Boolean(v));
      return {
        icon: "search",
        action: "Search",
        target: parts.join(" · ") || "workspace",
      };
    }
    case "run":
      return {
        icon: "shell",
        action: "Shell",
        target: action.command.replace(/\s+/g, " ").trim(),
      };
  }
}

/**
 * Formats a tool step strictly from protocol-provided metadata (`toolKind`, `fileChanges`,
 * agent `description`, and provider `commandActions`), falling back honestly to `Shell`
 * or `Tool` without enumerating shell commands.
 */
export function summarizeToolStep(input: {
  toolKind: ToolCallKind;
  title: string;
  command?: string;
  description?: string;
  actions?: readonly CommandAction[];
  fileChanges?: readonly FileChangeEntry[];
}): ToolStepSummary {
  if (input.toolKind === "file_change") {
    const paths = input.fileChanges?.map((c) => shortPath(c.path)).filter(Boolean) ?? [];
    const shown = paths.slice(0, 2).join(", ");
    return {
      icon: "edit",
      action: "Edit",
      target: shown || input.title.replace(/^Edited\s+/i, "") || "files",
      extraCount: Math.max(0, paths.length - 2),
      fullCommand: null,
    };
  }

  if (input.toolKind === "read") {
    const cleaned = input.title.replace(/^(?:Read|File)\s+/i, "").trim() || input.title;
    const isPath =
      /^(?:\/|~\/|\.\.?\/|[A-Za-z]:[/\\])/.test(cleaned) ||
      (!/\s/.test(cleaned) && /[/\\]/.test(cleaned));
    return {
      icon: "read",
      action: "Read",
      target: isPath ? shortPath(cleaned) : cleaned,
      extraCount: 0,
      fullCommand: null,
    };
  }

  if (input.toolKind === "search") {
    return {
      icon: "search",
      action: "Search",
      target: input.title.replace(/^Search\s+/i, "").trim() || input.title,
      extraCount: 0,
      fullCommand: null,
    };
  }

  if (input.toolKind === "fetch") {
    return {
      icon: "fetch",
      action: "Fetch",
      target: input.title.replace(/^Fetch\s+/i, "").trim() || input.title,
      extraCount: 0,
      fullCommand: null,
    };
  }

  if (input.toolKind === "think") {
    return {
      icon: "think",
      action: "Think",
      target: input.title,
      extraCount: 0,
      fullCommand: null,
    };
  }

  if (input.toolKind === "sub_agent") {
    return {
      icon: "sub_agent",
      action: "Sub-agent",
      target: input.title.trim() || "delegate",
      extraCount: 0,
      fullCommand: null,
    };
  }

  if (input.toolKind === "image_generation") {
    const cleaned = input.title.trim();
    const isPath =
      /^(?:\/|~\/|\.\.?\/|[A-Za-z]:[/\\])/.test(cleaned) ||
      (!/\s/.test(cleaned) && /[/\\]/.test(cleaned));
    return {
      icon: "image_generation",
      action: "Generate image",
      target:
        !cleaned || /^image generation$/i.test(cleaned)
          ? ""
          : isPath
            ? shortPath(cleaned)
            : cleaned,
      extraCount: 0,
      fullCommand: null,
    };
  }

  if (input.toolKind === "command_execution") {
    const rawCmd = input.command ?? input.title.replace(/^\$\s*/, "");
    const unwrapped = stripShellWrapper(rawCmd);

    // 1. Prioritize explicit human description reported by the agent (ACP / Claude Code pattern).
    const desc = input.description?.trim();
    if (desc) {
      return {
        icon: "shell",
        action: "Shell",
        target: desc,
        extraCount: 0,
        fullCommand: unwrapped,
      };
    }

    // 2. Use provider-classified structured `commandActions[]` (Codex pattern).
    if (input.actions && input.actions.length > 0) {
      const described = input.actions.map(describeCommandAction);
      const first = described[0]!;
      const sameActionTargets: string[] = [];
      const seen = new Set<string>();
      let sameCount = 0;
      for (const item of described) {
        if (item.action === first.action) {
          sameCount += 1;
          if (!seen.has(item.target)) {
            seen.add(item.target);
            sameActionTargets.push(item.target);
          }
        }
      }
      const shownTargets = sameActionTargets.slice(0, 2);
      const omittedSame = Math.max(0, sameActionTargets.length - shownTargets.length);
      const otherActions = described.length - sameCount;
      const singleActionCommand =
        input.actions.length === 1 ? input.actions[0]!.command?.trim() : undefined;

      return {
        icon: first.icon,
        action: first.action,
        target: shownTargets.join(", "),
        extraCount: omittedSame + otherActions,
        fullCommand: singleActionCommand || unwrapped,
      };
    }

    // 3. Honest fallback: display as Shell with unwrapped command (zero command guessing).
    return {
      icon: "shell",
      action: "Shell",
      target: unwrapped.replace(/\s+/g, " ").trim() || "command",
      extraCount: 0,
      fullCommand: unwrapped,
    };
  }

  return {
    icon: "tool",
    action: "Tool",
    target: input.title,
    extraCount: 0,
    fullCommand: null,
  };
}

/**
 * Formats tool call arguments identically for `WorkRail` display and `ThreadSearch` indexing,
 * returning `null` when arguments are empty or redundant with the row title (e.g. `read` `{ path }`).
 */
export function formatToolArguments(input: {
  toolKind: ToolCallKind;
  arguments?: unknown;
}): string | null {
  const args = input.arguments;
  if (args === undefined || args === null) return null;
  if (Array.isArray(args)) {
    return args.length > 0 ? JSON.stringify(args, null, 2) : null;
  }
  if (typeof args === "object") {
    const keys = Object.keys(args);
    if (keys.length === 0) return null;
    if (input.toolKind === "read" && keys.length === 1 && keys[0] === "path") {
      return null;
    }
    return JSON.stringify(args, null, 2);
  }
  return String(args);
}
