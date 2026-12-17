/** Tracks the opening marker so a shorter or differently tagged run stays in the code body. */
export function fenceAfterLine(line: string, open: string | null): string | null {
  const trimmed = line.trimStart();
  if (!open) return /^(?:(?:[-+*]|\d+[.)])\s+)?(`{3,}|~{3,})/.exec(trimmed)?.[1] ?? null;
  if (!trimmed.startsWith(open)) return open;
  return /^(?:`+|~+)\s*$/.test(trimmed) ? null : open;
}

export function unclosedFence(source: string, open: string | null = null): string | null {
  if (!source.includes("```") && !source.includes("~~~")) return open;
  for (const line of source.split("\n")) open = fenceAfterLine(line, open);
  return open;
}

const graphemes = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" })
  : null;

/** Bridges typical provider burst gaps while bounding the latency of each delivery. */
const REVEAL_WINDOW_MS = 350;
/** Covers scripts that commonly omit spaces between words. */
export const SPACELESS_SCRIPT_RANGES = String.raw`\u2e80-\ud7ff\uf900-\uffef`;
const wordEnd = new RegExp(`[\\s${SPACELESS_SCRIPT_RANGES}]`, "u");
/** Keeps segmentation local even in a single long code line. */
const GRAPHEME_CONTEXT = 64;

export function graphemeEnd(text: string, cut: number): number {
  if (cut === 0 || cut >= text.length) return cut;
  if (text[cut - 1] === "\r" && text[cut] === "\n") return cut + 1;
  if (text.charCodeAt(cut - 1) < 128 && text.charCodeAt(cut) < 128) return cut;
  const start = Math.max(0, cut - GRAPHEME_CONTEXT);
  const cluster = graphemes?.segment(text.slice(start, cut + GRAPHEME_CONTEXT)).containing(cut - start - 1);
  if (cluster) return start + cluster.index + cluster.segment.length;
  return /[\uDC00-\uDFFF]/.test(text[cut]!) ? cut + 1 : cut;
}

/** Only complete lines are stable across append-only deliveries. */
interface FenceCursor {
  offset: number;
  open: string | null;
}

/** Chooses a grapheme-safe prefix without exposing partial fence metadata. */
export function revealOffset(
  text: string, shown: number, candidate: number, due: number, fence: FenceCursor = { offset: 0, open: null },
): number {
  if (candidate <= shown) return shown;
  const start = text.lastIndexOf("\n", candidate - 1) + 1;
  if (start === candidate) return candidate;
  const newline = text.indexOf("\n", start);
  const line = text.slice(start, newline < 0 ? undefined : newline);
  const open = unclosedFence(text.slice(fence.offset, start), fence.open);
  fence.offset = start;
  fence.open = open;
  const next = fenceAfterLine(line, open);
  let offset = candidate;
  if (open !== next) {
    // A marker alone mounts a neutral shell until the full info line arrives.
    offset = newline >= 0 ? newline + 1 : next ? start + line.indexOf(next) + next.length : text.length;
  } else if (
    newline < 0 && /^(?:(?:[-+*]|\d+[.)])\s+)?(?:`+|~+)$/.test(line.trimStart()) &&
    (!open || line.trimStart().startsWith(open[0]!)) &&
    due <= start + line.search(/[`~]/)
  ) {
    offset = start;
  } else if (!open && !wordEnd.test(text[candidate - 1]!)) {
    while (offset < text.length && !wordEnd.test(text[offset]!)) offset++;
    // Skip received destinations in one step. Until closure, only the label is visible.
    const destination = line.lastIndexOf("](", offset - start);
    const inLink = destination >= 0 && !/\s|\)[^)]/.test(line.slice(destination + 2, candidate - start));
    if (inLink) {
      if (line.indexOf(")", destination + 2) < 0) offset = Math.max(due, start + destination + 2);
    } else if (offset === text.length) {
      offset = candidate;
      while (offset > Math.max(due, shown) && !wordEnd.test(text[offset - 1]!)) offset--;
    }
  }
  return Math.max(shown, graphemeEnd(text, offset));
}

export interface Arrival {
  from: number;
  to: number;
  at: number;
}

/** Superposes independent ramps so later arrivals can only advance earlier text. */
export function advanceReveal(text: string, shown: number, arrivals: Arrival[], now: number, fence?: FenceCursor) {
  while (arrivals.length && now - arrivals[0]!.at >= REVEAL_WINDOW_MS) arrivals.shift();
  const due = arrivals[0]?.from ?? text.length;
  let ideal = due;
  for (const { from, to, at } of arrivals) {
    ideal += (to - from) * Math.max(0, now - at) / REVEAL_WINDOW_MS;
  }
  const candidate = Math.min(text.length, Math.max(Math.ceil(ideal), due === shown ? shown + 1 : shown));
  return revealOffset(text, shown, candidate, due, fence);
}
