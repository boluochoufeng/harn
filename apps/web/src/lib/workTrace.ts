import type { ProjectedTurn } from "@/state/timelineProjection";

/** Converts terminal progress lines to plain text, including CSI and OSC sequences. */
export function cleanOutput(raw: string): string {
  const text = raw
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\|$)|(?:\x1b\[|\x9b)[0-?]*[ -/]*(?:[@-~]|$)|\x1b[@-_]/g, "")
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, "")
    .replace(/\r\n/g, "\n");
  if (!text.includes("\r")) return text;
  return text
    .split("\n")
    .map((line) => {
      const value = line.replace(/\r+$/, "");
      return value.slice(value.lastIndexOf("\r") + 1);
    })
    .join("\n");
}

export function workWindow(turn: ProjectedTurn) {
  const completed: number[] = [];
  const running: number[] = [];
  const hidden = new Set<number>();
  let latestComment: number | undefined;
  let commandPrimary: number | undefined;
  let outputPrimary: number | undefined;
  let hasWorkRail = false;
  for (const item of turn.items) {
    if (item.kind === "work_rail") {
      hasWorkRail = true;
      if (turn.settled) break;
      for (const step of item.steps) {
        if (step.kind === "tool" && step.status === "running") {
          running.push(step.seq);
          if (step.toolKind === "command_execution") commandPrimary = step.seq;
          else if (step.output) outputPrimary = step.seq;
        } else if (
          (step.kind !== "reasoning" || !step.streaming) &&
          !(
            step.kind === "activity" &&
            step.activity.kind === "context_compaction" &&
            step.activity.phase === "active"
          )
        ) {
          completed.push(step.seq);
        }
      }
    } else if (!turn.settled && item.kind === "assistant" && item.phase === "commentary") {
      if (latestComment !== undefined) hidden.add(latestComment);
      latestComment = item.seq;
    }
  }
  const primary = commandPrimary ?? outputPrimary;
  // Keep the primary command and at most two other concurrent calls in first-seen order.
  const others = running.filter((seq) => seq !== primary);
  for (const seq of others.slice(0, primary === undefined ? -3 : -2)) hidden.add(seq);
  for (const seq of completed.slice(0, -3)) hidden.add(seq);
  return { hasWorkRail, primary, hidden };
}
