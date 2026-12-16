import { useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { ChevronDown, ChevronUp, Search, X } from "lucide-react";
import { ESCAPE_LAYER_SEARCH, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { parsePromptAttachments } from "@/lib/promptAttachments";
import { describeCommandAction, formatToolArguments, summarizeToolStep } from "@/lib/toolSummary";
import type { ProjectedTimeline, ProjectedTurn, TimelineItem } from "@/state/timelineProjection";
import { cleanOutput } from "./workTrace";

function findMatches(projection: ProjectedTimeline, override: ProjectedTurn | null, query: string) {
  let turnKey: string | undefined;
  const hits: { turnKey?: string; seq: number; occurrence: number; promptPart?: number | "body" }[] = [];
  const needle = query.toLowerCase();
  if (!needle) return hits;
  const add = (seq: number, text: string, promptPart?: number | "body") => {
    const lower = text.toLowerCase();
    let occurrence = 0;
    for (let i = lower.indexOf(needle); i !== -1; i = lower.indexOf(needle, i + needle.length)) {
      hits.push({ turnKey, seq, occurrence: occurrence++, promptPart });
    }
  };
  const visit = (item: TimelineItem) => {
    switch (item.kind) {
      case "user": {
        const { attachments, bodyText } = parsePromptAttachments(item.text, item.context);
        attachments.forEach((attachment, index) => {
          const { label, payload } = attachment;
          const filePath = "file_path" in attachment ? attachment.file_path : undefined;
          const excerpt = attachment.kind === "diff_note"
            ? attachment.diff_note.anchor?.target_lines?.join("\n")
            : undefined;
          const parts = [label, filePath, excerpt, payload].filter(
            (part): part is string => Boolean(part && part.length > 0),
          );
          add(item.seq, [...new Set(parts)].join("\n"), index);
        });
        add(item.seq, bodyText, "body");
        break;
      }
      case "assistant":
        add(item.seq, item.text);
        break;
      case "worker_dispatched":
        add(item.seq, item.runs.flatMap((r) => [r.provider.label, r.brief_preview]).join("\n"));
        break;
      case "worker_brief":
        add(item.seq, [item.brief, ...item.paths].join("\n"));
        break;
      case "worker_wake":
        add(item.seq, item.runs.map((r) => r.summary).join("\n"));
        break;
      case "handoff_in":
        add(item.seq, [item.sourceThreadTitle, item.summary, item.snapshotPath].join("\n"));
        break;
      case "error":
        add(item.seq, [item.code, item.message, item.additionalDetails].join("\n"));
        break;
      case "non_blocking_question":
        add(item.seq, item.questions.map((q) => q.question).join("\n"));
        break;
      case "work_rail":
        for (const step of item.steps) {
          if (step.kind === "tool") {
            const { action, target, fullCommand } = summarizeToolStep(step);
            const parts = new Set([
              action,
              target,
              ...(step.fileChanges ?? []).map((c) => c.path),
              ...(step.actions ?? []).map((a) => describeCommandAction(a).target),
              step.cwd,
              fullCommand,
              formatToolArguments(step) ?? undefined,
              cleanOutput(step.output),
            ]);
            add(step.seq, [...parts].filter(Boolean).join("\n"));
          } else if (step.kind === "activity") {
            const text =
              step.activity.kind === "context_compaction"
                ? step.activity.phase === "active"
                  ? "Compacting context"
                  : step.activity.phase === "interrupted"
                    ? "Compaction interrupted"
                    : "Context compacted"
                : [
                    "Sub-agent",
                    step.activity.agent_path,
                    step.activity.activity,
                    step.activity.model,
                    step.activity.reasoning_effort,
                  ]
                    .filter(Boolean)
                    .join(" ");
            add(step.seq, text);
          } else {
            add(step.seq, step.kind === "reasoning" ? step.text : [step.label, step.detail].join(" "));
          }
        }
        break;
    }
  };
  projection.preambleItems.forEach(visit);
  for (const base of projection.turns) {
    const turn = override?.turnKey === base.turnKey ? override : base;
    turnKey = turn.turnKey;
    if (turn.userItem) visit(turn.userItem);
    if (turn.plan) {
      add(turn.plan.seq, [turn.plan.explanation, ...turn.plan.steps.map((entry) => entry.step)].join("\n"));
    }
    turn.items.forEach(visit);
    const decision = turn.activeDecision;
    if (decision?.kind === "question") {
      add(decision.seq, decision.questions.map((q) => q.question).join("\n"));
    } else if (decision) {
      const action = decision.action;
      switch (action.kind) {
        case "command_execution":
          add(decision.seq, [action.command, action.cwd, action.reason].join("\n"));
          break;
        case "file_change":
          add(decision.seq, action.changes.map((c) => [c.path, c.diff].join("\n")).join("\n"));
          break;
        case "permissions":
          add(decision.seq, action.reason ?? JSON.stringify(action.requested));
          break;
        case "tool_call":
          add(decision.seq, action.title);
      }
    }
  }
  return hits;
}

function highlightHit(node: HTMLElement, query: string, occurrence: number) {
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
  const needle = query.toLowerCase();
  while (walker.nextNode()) {
    const text = walker.currentNode.textContent!.toLowerCase();
    for (
      let index = text.indexOf(needle);
      index >= 0;
      index = text.indexOf(needle, index + needle.length)
    ) {
      if (occurrence-- > 0) continue;
      const range = document.createRange();
      range.setStart(walker.currentNode, index);
      range.setEnd(walker.currentNode, index + needle.length);
      const parent = walker.currentNode.parentElement!;
      parent.scrollIntoView?.({ block: "center", inline: "nearest" });
      const rect = range.getBoundingClientRect?.();
      if (rect) {
        const scroller = parent.closest<HTMLElement>(".harn-scroll");
        if (scroller) {
          const bounds = scroller.getBoundingClientRect();
          if (rect.top < bounds.top || rect.bottom > bounds.bottom)
            scroller.scrollTop += rect.top - bounds.top - bounds.height / 2;
        }
      }
      if (typeof Highlight !== "undefined") CSS.highlights.set("thread-hit", new Highlight(range));
      else node.dataset.threadHit = "";
      return;
    }
  }
  node.dataset.threadHit = "";
  node.scrollIntoView?.({ block: "center" });
}

export interface ThreadSearchOrigin {
  threadId: string;
  top: number;
  following: boolean;
  focus: Element | null;
}

export function useThreadSearch(
  threadId: string | null,
  projection: ProjectedTimeline,
  override: ProjectedTurn | null,
  scroll: RefObject<HTMLDivElement | null>,
  following: RefObject<boolean>,
  origin: RefObject<ThreadSearchOrigin | null>,
  restoreScroll: (el: HTMLDivElement, top: number) => void,
) {
  const [query, setQuery] = useState<string | null>(null);
  const [index, setIndex] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const matches = useMemo(() => findMatches(projection, override, query ?? ""), [projection, override, query]);
  const current = Math.min(index, Math.max(matches.length - 1, 0));
  const match = matches[current];
  const move = (delta: number) => {
    if (matches.length) setIndex((current + delta + matches.length) % matches.length);
  };

  useEffect(() => {
    setQuery(null);
  }, [threadId]);
  useEscapeLayer(query !== null, ESCAPE_LAYER_SEARCH, () => {
    setQuery(null);
  });

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!threadId || !scroll.current) return;
      if (
        (event.metaKey || event.ctrlKey) &&
        event.key.toLowerCase() === "f" &&
        !event.shiftKey &&
        !event.altKey
      ) {
        event.preventDefault();
        if (origin.current) {
          input.current?.select();
          return;
        }
        origin.current = {
          threadId,
          top: scroll.current.scrollTop,
          following: following.current,
          focus: document.activeElement,
        };
        following.current = false;
        setQuery("");
        setIndex(0);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [threadId, scroll, origin, following]);

  const turnKey = match?.turnKey;
  const seq = match?.seq;
  const occurrence = match?.occurrence;
  const promptPart = match?.promptPart;
  useLayoutEffect(() => {
    const saved = origin.current;
    if (!saved) return;
    if (query === null || saved.threadId !== threadId) {
      origin.current = null;
      if (scroll.current && (saved.threadId === threadId || threadId === null)) {
        restoreScroll(scroll.current, saved.top);
        following.current = saved.following;
        if (saved.focus instanceof HTMLElement) saved.focus.focus({ preventScroll: true });
      }
      return;
    }
    if (seq === undefined || occurrence === undefined) return;
    const node = scroll.current?.querySelector<HTMLElement>(`[data-trace-seq="${seq}"]`);
    if (!node) return;
    const target = node.querySelector<HTMLElement>("[data-search-prompt]") ?? node;
    highlightHit(target, query, occurrence);
    return () => {
      delete target.dataset.threadHit;
      if (typeof Highlight !== "undefined") CSS.highlights.delete("thread-hit");
    };
  }, [threadId, scroll, origin, following, restoreScroll, query, turnKey, seq, occurrence, promptPart]);

  const bar = query !== null && (
    <div
      role="search"
      className="z-30 flex shrink-0 items-center justify-end gap-2 border-b border-[var(--harn-border)] bg-[var(--harn-elevated)] px-4 py-2 text-[12px]"
    >
      <Search size={14} />
      <input
        autoFocus
        ref={input}
        aria-label="Find in thread"
        placeholder="Find in thread"
        className="min-w-0 max-w-sm flex-1 bg-transparent outline-none"
        value={query}
        onChange={(e) => {
          setQuery(e.target.value);
          setIndex(0);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.nativeEvent.isComposing) {
            e.preventDefault();
            e.stopPropagation();
            move(e.shiftKey ? -1 : 1);
          }
        }}
      />
      <span aria-live="polite">
        {matches.length ? current + 1 : 0} / {matches.length}
      </span>
      <button
        type="button"
        aria-label="Previous match"
        disabled={!matches.length}
        onClick={() => move(-1)}
      >
        <ChevronUp size={15} />
      </button>
      <button type="button" aria-label="Next match" disabled={!matches.length} onClick={() => move(1)}>
        <ChevronDown size={15} />
      </button>
      <button type="button" aria-label="Close search" onClick={() => setQuery(null)}>
        <X size={15} />
      </button>
    </div>
  );
  return { bar, turnKey, seq, promptPart };
}
