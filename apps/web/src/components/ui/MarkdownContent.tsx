import {
  createContext,
  isValidElement,
  memo,
  useContext,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import Markdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { parseCodeFenceInfo } from "./syntaxHighlight";
import { CodeBlock } from "./CodeBlock";
import { fenceAfterLine, revealOffset, unclosedFence } from "./markdownReveal";

const REMARK_PLUGINS = [remarkGfm];
const StreamingFenceContext = createContext(false);

/**
 * Allows only safe link protocols (`https:`, `http:`, `mailto:`, `#fragment`) and
 * rejects `javascript:`, `vbscript:`, `data:`, `file:`, and protocol-relative URLs.
 */
export function sanitizeMarkdownUrl(url: string): string {
  const trimmed = url.trim();
  if (!trimmed) return "";
  if (trimmed.startsWith("#")) return trimmed;
  if (trimmed.startsWith("//")) return "";
  try {
    const parsed = new URL(trimmed);
    if (
      parsed.protocol === "https:" ||
      parsed.protocol === "http:" ||
      parsed.protocol === "mailto:"
    ) {
      return trimmed;
    }
    return "";
  } catch {
    // Reject non-URL strings with a scheme-like prefix (`javascript:...`, `data:...`).
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) {
      return "";
    }
    return trimmed;
  }
}

interface MarkdownChunk {
  offset: number;
  text: string;
  isUnclosedFence: boolean;
  listContinues?: boolean;
}

function hasReferenceDefinitions(source: string): boolean {
  return /^ {0,3}\[[^\]]+\]:\s*\S/m.test(source);
}

/** Bound repeated GFM work while leaving the newest siblings in the mutable tail. */
const LIST_BATCH_SIZE = 10;

function simpleListCuts(lines: string[]): number[] {
  if (lines.length <= LIST_BATCH_SIZE) return [];
  const cuts: number[] = [];
  const first = /^([*+-]|(\d{1,9})([.)])) /.exec(lines[0]!);
  if (!first) return [];
  const start = Number(first[2]);
  const marker = first[3] ?? first[1]!;
  let offset = 0;
  for (const [i, line] of lines.entries()) {
    const expected = first[2] ? `${start + i}${marker}` : marker;
    // A partially typed marker cannot confirm a new group yet.
    if (i === lines.length - 1 && expected.startsWith(line.trimEnd())) break;
    if (!line.startsWith(expected + " ")) return [];
    const body = line.slice(expected.length + 1);
    if (
      !body || /^\s/.test(body) ||
      /^(?:\[[ xX]\]|(?:[*+-]|\d+[.)])(?:\s|$))/.test(body) ||
      /^(?:(?:\*\s*){3,}|(?:-\s*){3,})$/.test(line) ||
      /`{3,}|~{3,}/.test(body)
    ) return [];
    if (i && i % LIST_BATCH_SIZE === 0) cuts.push(offset);
    offset += line.length + 1;
  }
  return cuts;
}

/**
 * Splits streaming Markdown into offset-anchored top-level chunks so previously closed
 * paragraphs, lists, tables, and code blocks remain memoized while the tail streams.
 */
export function splitStreamingMarkdownBlocks(source: string, streaming = true): MarkdownChunk[] {
  if (!source) return [];
  if (hasReferenceDefinitions(source)) {
    return [{ offset: 0, text: source, isUnclosedFence: !!unclosedFence(source) }];
  }

  const lines = source.split("\n");
  const chunks: MarkdownChunk[] = [];
  let chunkStartOffset = 0;
  let chunkLines: string[] = [];
  let cursorOffset = 0;

  let activeFence: string | null = null;

  const flushChunk = (unclosedFence: boolean) => {
    const text = chunkLines.join("\n");
    if (text.trim().length > 0) {
      let start = 0;
      if (streaming && !unclosedFence) {
        for (const cut of simpleListCuts(chunkLines)) {
          chunks.push({
            offset: chunkStartOffset + start,
            text: text.slice(start, cut),
            isUnclosedFence: false,
            listContinues: true,
          });
          start = cut;
        }
      }
      chunks.push({ offset: chunkStartOffset + start, text: text.slice(start), isUnclosedFence: unclosedFence });
    }
    chunkLines = [];
  };

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]!;
    activeFence = fenceAfterLine(line, activeFence);

    if (activeFence === null && line.trim() === "") {
      const nextLine = lines[i + 1];
      const nextIsContinuation =
        nextLine !== undefined &&
        (/^(?: {2,}|\t)/.test(nextLine) ||
          (/^\s*(?:[-*+]|\d+[.)])\s/.test(nextLine) &&
            chunkLines.some((part) => /^\s*(?:[-*+]|\d+[.)])\s/.test(part))) ||
          /^\s*>/.test(nextLine));
      if (!nextIsContinuation && chunkLines.length > 0) {
        flushChunk(false);
        cursorOffset += line.length + 1;
        chunkStartOffset = cursorOffset;
        continue;
      }
    }

    if (chunkLines.length === 0) {
      chunkStartOffset = cursorOffset;
    }
    chunkLines.push(line);
    cursorOffset += line.length + 1;
  }

  if (chunkLines.length > 0) {
    flushChunk(activeFence !== null);
  }

  return chunks;
}

function extractTextContent(node: ReactNode): string {
  if (typeof node === "string") return node;
  if (typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(extractTextContent).join("");
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return extractTextContent(node.props.children);
  }
  return "";
}

function MarkdownPre({ children }: { children?: ReactNode }) {
  const streamingFence = useContext(StreamingFenceContext);
  if (isValidElement<{ className?: string; children?: ReactNode }>(children)) {
    const { language, filename, displayLabel } = parseCodeFenceInfo(children.props.className);
    const rawCode = extractTextContent(children.props.children).replace(/\n$/, "");
    return (
      <CodeBlock
        code={rawCode}
        language={language}
        filename={filename}
        displayLabel={displayLabel}
        streaming={streamingFence}
      />
    );
  }
  const fallback = extractTextContent(children).replace(/\n$/, "");
  return <CodeBlock code={fallback} language={null} streaming={streamingFence} />;
}

// Single stable component map so `<CodeBlock>` never unmounts when fences close or turns settle.
const MARKDOWN_COMPONENTS: Components = {
  pre: MarkdownPre,
  code({ children, className }) {
    return <code className={`harn-md-inline-code ${className ?? ""}`.trim()}>{children}</code>;
  },
  a({ href, children }) {
    const safeHref = href ? sanitizeMarkdownUrl(href) : "";
    if (!safeHref) {
      return <span>{children}</span>;
    }
    const isExternal = /^https?:|^mailto:/i.test(safeHref);
    return (
      <a
        href={safeHref}
        target={isExternal ? "_blank" : undefined}
        rel={isExternal ? "noopener noreferrer" : undefined}
      >
        {children}
      </a>
    );
  },
  // Block auto-loaded external media (spec §4.4); render safe inline text/link reference instead.
  img({ src, alt }) {
    const safeSrc = src ? sanitizeMarkdownUrl(src) : "";
    const label = alt?.trim() || "External image";
    if (safeSrc && /^https?:/i.test(safeSrc)) {
      return (
        <a
          href={safeSrc}
          target="_blank"
          rel="noopener noreferrer"
          className="harn-md-inline-code"
        >
          [Image: {label}]
        </a>
      );
    }
    return <span className="harn-md-inline-code">[Image: {label}]</span>;
  },
  table({ children }) {
    return (
      <div className="harn-md-table-wrap harn-scroll">
        <table>{children}</table>
      </div>
    );
  },
  input({ type, checked }) {
    if (type === "checkbox") {
      return (
        <input
          type="checkbox"
          checked={Boolean(checked)}
          disabled
          readOnly
          tabIndex={-1}
          aria-label={checked ? "Completed task" : "Incomplete task"}
        />
      );
    }
    return null;
  },
};

const LIST_BATCH_COMPONENTS: Components = {
  ...MARKDOWN_COMPONENTS,
  ol: ({ node, ...props }) => <ol {...props} data-list-continues="" />,
  ul: ({ node, ...props }) => <ul {...props} data-list-continues="" />,
};

const MemoMarkdownBlock = memo(function MemoMarkdownBlock({
  text,
  streamingFence,
  listContinues,
}: {
  text: string;
  streamingFence: boolean;
  listContinues?: boolean;
}) {
  return (
    <StreamingFenceContext.Provider value={streamingFence}>
      <Markdown
        remarkPlugins={REMARK_PLUGINS}
        urlTransform={sanitizeMarkdownUrl}
        components={listContinues ? LIST_BATCH_COMPONENTS : MARKDOWN_COMPONENTS}
      >
        {text}
      </Markdown>
    </StreamingFenceContext.Provider>
  );
});

/** Limit expensive unsplittable blocks to roughly eleven parses per second. */
const HEAVY_TAIL_LENGTH = 4096;
const HEAVY_TAIL_INTERVAL_MS = 90;
/** Spreads a typical Codex burst across the gap to the next one, bounding visual latency. */
const REVEAL_WINDOW_MS = 180;

function useMarkdownReveal(content: string, enabled: boolean, snapshotGen: number) {
  const root = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(content);
  const append = useRef<((next: string, reset: boolean) => void) | null>(null);
  const previous = useRef({ content, enabled, snapshotGen });
  const motion = useMemo(
    () => enabled ? globalThis.matchMedia?.("(prefers-reduced-motion: reduce)") : undefined,
    [enabled],
  );
  const replaced = content !== previous.current.content && !content.startsWith(previous.current.content);
  const reset = !enabled || motion?.matches || !previous.current.enabled ||
    snapshotGen !== previous.current.snapshotGen || replaced;

  // One clock per live answer, independent of Markdown chunk boundaries and fence state.
  useLayoutEffect(() => {
    if (!enabled) return;
    let target = content;
    let shown = target.length;
    let baseOffset = shown;
    const arrivals: { added: number; receivedAt: number }[] = [];
    const mountedAt = performance.now();
    let lastReveal = -Infinity;
    let frame: number | null = null;
    let timer: number | null = null;
    let held = false;
    setVisible(target);

    const cancel = () => {
      if (frame !== null) cancelAnimationFrame(frame);
      if (timer !== null) window.clearTimeout(timer);
      frame = timer = null;
    };
    const flush = () => {
      cancel();
      arrivals.length = 0;
      shown = baseOffset = target.length;
      lastReveal = performance.now();
      setVisible(target);
    };
    const selectionChanged = () => {
      const selection = window.getSelection();
      if (root.current && selection && !selection.isCollapsed &&
          selection.rangeCount && selection.getRangeAt(0).intersectsNode(root.current)) {
        held = true;
        cancel();
      } else if (held) {
        held = false;
        flush();
      }
    };
    const reveal = (now: number) => {
      frame = null;
      selectionChanged();
      if (held) return;
      while (arrivals.length && now - arrivals[0]!.receivedAt >= REVEAL_WINDOW_MS) {
        baseOffset += arrivals.shift()!.added;
      }
      let ideal = baseOffset;
      for (const { added, receivedAt } of arrivals) {
        ideal += added * Math.max(0, now - receivedAt) / REVEAL_WINDOW_MS;
      }
      // The first frame timestamp may predate the store commit.
      const minimum = shown === baseOffset ? shown + 1 : shown;
      const candidate = Math.min(target.length, Math.max(Math.ceil(ideal), minimum));
      const offset = revealOffset(target, shown, candidate, baseOffset);
      if (offset > shown) {
        shown = offset;
        lastReveal = now;
        setVisible(target.slice(0, shown));
      }
      if (shown < target.length) {
        frame = requestAnimationFrame(reveal);
      } else {
        arrivals.length = 0;
        baseOffset = shown;
      }
    };
    append.current = (next, immediate) => {
      if (immediate) {
        target = next;
        flush();
        return;
      }
      // Keep an incomplete UTF-16 pair or CRLF for the following delivery.
      const complete = next.replace(/[\uD800-\uDBFF\r]$/, "");
      if (complete === target) return;
      const added = complete.length - target.length;
      target = complete;
      selectionChanged();
      if (held || shown === target.length) return;
      const now = performance.now();
      arrivals.push({ added, receivedAt: now });
      if (target.length > HEAVY_TAIL_LENGTH &&
          (splitStreamingMarkdownBlocks(target).at(-1)?.text.length ?? 0) > HEAVY_TAIL_LENGTH) {
        if (timer !== null) return;
        cancel();
        const delay = HEAVY_TAIL_INTERVAL_MS - (now - Math.max(mountedAt, lastReveal));
        if (delay <= 0) flush();
        else timer = window.setTimeout(flush, delay);
        return;
      }
      if (timer !== null) cancel();
      if (frame === null) frame = requestAnimationFrame(reveal);
    };
    const resume = () => {
      if (document.visibilityState === "visible") flush();
    };
    motion?.addEventListener("change", flush);
    document.addEventListener("visibilitychange", resume);
    document.addEventListener("selectionchange", selectionChanged);
    return () => {
      cancel();
      append.current = null;
      motion?.removeEventListener("change", flush);
      document.removeEventListener("visibilitychange", resume);
      document.removeEventListener("selectionchange", selectionChanged);
    };
  }, [enabled, motion, snapshotGen]);

  useLayoutEffect(() => {
    if (content !== previous.current.content) append.current?.(content, reset);
    previous.current = { content, enabled, snapshotGen };
  }, [content, enabled, reset, snapshotGen]);
  return { root, visible: reset ? content : visible };
}

export interface MarkdownContentProps {
  content: string;
  /** True while tokens are actively appending to this message. */
  streaming?: boolean;
  /** Allows the active writing item to reveal new text over successive frames. */
  pace?: boolean;
  /** Forces an immediate replacement even when a fresh snapshot extends the live prefix. */
  snapshotGen?: number;
  /** Compact muted styling for intermediate `commentary` updates. */
  variant?: "final" | "commentary";
}

export const MarkdownContent = memo(function MarkdownContent({
  content,
  streaming = false,
  variant = "final",
  pace = true,
  snapshotGen = 0,
}: MarkdownContentProps) {
  const { root, visible } = useMarkdownReveal(content, streaming && pace && variant === "final", snapshotGen);
  const chunks = useMemo(() => splitStreamingMarkdownBlocks(visible, streaming), [visible, streaming]);
  const rootClass = variant === "commentary" ? "harn-md harn-md-commentary" : "harn-md";
  const tailChunk = chunks[chunks.length - 1];
  const showProseCaret = streaming && (!tailChunk || !tailChunk.isUnclosedFence);

  return (
    <div ref={root} className={rootClass}>
      {chunks.map((chunk, idx) => {
        const isTail = idx === chunks.length - 1;
        return (
          <MemoMarkdownBlock
            key={`md_${chunk.offset}`}
            text={chunk.text}
            listContinues={chunk.listContinues}
            streamingFence={streaming && isTail && chunk.isUnclosedFence}
          />
        );
      })}
      {showProseCaret && <span className="harn-stream-caret" aria-hidden="true" />}
    </div>
  );
});
