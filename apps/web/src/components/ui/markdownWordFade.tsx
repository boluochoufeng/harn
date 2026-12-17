import type { Element, Root } from "hast";
import type { ReactNode } from "react";
import { graphemeEnd, SPACELESS_SCRIPT_RANGES } from "./markdownReveal";

/** Matches the reading surface's CSS color transition. */
export const WORD_FADE_MS = 300;
/** Bound temporary DOM nodes even after a large burst. */
const FADE_MAX_CHARS = 1500;
const UNSPLIT_TAGS = new Set(["a", "code", "pre", "kbd", "svg", "math"]);
const words = new RegExp(`[${SPACELESS_SCRIPT_RANGES}]\\p{M}*|[^\\s${SPACELESS_SCRIPT_RANGES}]+|\\s+`, "gu");

export interface FadeHold {
  from: number;
  to: number;
}

export function recordFade(history: { at: number; length: number }[], length: number, now: number) {
  history.push({ at: now, length });
  while (history.length > 1 && history[1]!.at <= now - WORD_FADE_MS) history.shift();
  return Math.max(Math.min(history[0]!.length, length), length - FADE_MAX_CHARS);
}

export function rehypeWordFade(options: { base: number; from: number; hold?: FadeHold }) {
  return (tree: Root) => {
    // Repairs can synthesize nodes without positions. Keep their offsets local to the authored chunk.
    let cursor = options.base;
    function visit(parent: Element | Root) {
      for (const [i, child] of parent.children.entries()) {
        const start = child.position?.start.offset;
        if (start !== undefined) cursor = options.base + start;
        if (child.type === "element") {
          if (!UNSPLIT_TAGS.has(child.tagName)) visit(child);
          const end = child.position?.end.offset;
          if (end !== undefined) cursor = options.base + end;
        } else if (child.type === "text") {
          const at = cursor;
          cursor += child.value.length;
          if (!child.value.trim()) continue;
          const { hold, from } = options;
          const boundary = hold && at < hold.to && cursor > hold.from ? Math.min(hold.from, from) : from;
          const cut = graphemeEnd(child.value, Math.min(child.value.length, Math.max(0, boundary - at)));
          parent.children[i] = {
            type: "element",
            tagName: "span",
            properties: {
              "data-word-group": "",
              "data-fade-start": at + cut,
              "data-fade-end": cursor,
            },
            children: [child],
          };
        }
      }
    }
    visit(tree);
  };
}

export function WordGroup({ node, children }: { node?: Element; children?: ReactNode }) {
  const props = node?.properties;
  if (!props || props["data-word-group"] === undefined || typeof children !== "string") {
    return <span>{children}</span>;
  }
  const first = Number(props["data-fade-start"]);
  const end = Number(props["data-fade-end"]);
  const start = end - children.length;
  const from = first - start;
  const parts: ReactNode[] = [children.slice(0, from)];
  for (const match of children.slice(from).matchAll(words)) {
    const value = match[0];
    parts.push(value.trim() ? <span key={first + match.index} data-word="">{value}</span> : value);
  }
  return <span data-word-group="" data-fade-start={first} data-fade-end={end}>{parts}</span>;
}

const observers = new Set<() => void>();
let range: Range | undefined;

function selectionChanged() {
  const selection = window.getSelection();
  range = selection && !selection.isCollapsed && selection.rangeCount ? selection.getRangeAt(0) : undefined;
  for (const notify of observers) notify();
}

export function observeSelection(notify: () => void) {
  if (!observers.size) {
    document.addEventListener("selectionchange", selectionChanged);
    selectionChanged();
  }
  observers.add(notify);
  notify();
  return () => {
    observers.delete(notify);
    if (!observers.size) {
      document.removeEventListener("selectionchange", selectionChanged);
      range = undefined;
    }
  };
}

export function selectedFadingWords(root: HTMLElement | null): FadeHold | undefined {
  if (!root || !range?.intersectsNode(root)) return;
  let hold: FadeHold | undefined;
  for (const group of root.querySelectorAll<HTMLElement>("[data-word-group]")) {
    if (!range.intersectsNode(group)) continue;
    const from = Number(group.dataset.fadeStart);
    const to = Number(group.dataset.fadeEnd);
    if (!hold) hold = { from, to };
    else hold.to = to;
  }
  return hold;
}
