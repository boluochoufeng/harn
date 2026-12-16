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
import { parseCodeFenceInfo } from "@/lib/syntaxHighlight";
import { CodeBlock } from "./CodeBlock";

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
    return [{ offset: 0, text: source, isUnclosedFence: detectUnclosedFence(source) }];
  }

  const lines = source.split("\n");
  const chunks: MarkdownChunk[] = [];
  let chunkStartOffset = 0;
  let chunkLines: string[] = [];
  let cursorOffset = 0;

  let activeFenceChar: "`" | "~" | null = null;
  let activeFenceLen = 0;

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
    const trimmedStart = line.trimStart();

    if (activeFenceChar === null) {
      const openMatch = /^(?:(?:[-+*]|\d+[.)])\s+)?(`{3,}|~{3,})/.exec(trimmedStart);
      if (openMatch) {
        activeFenceChar = openMatch[1]![0] as "`" | "~";
        activeFenceLen = openMatch[1]!.length;
      }
    } else {
      const closePattern = new RegExp(`^${activeFenceChar}{${activeFenceLen},}\\s*$`);
      if (closePattern.test(trimmedStart)) {
        activeFenceChar = null;
        activeFenceLen = 0;
      }
    }

    if (activeFenceChar === null && line.trim() === "") {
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
    flushChunk(activeFenceChar !== null);
  }

  return chunks;
}

function detectUnclosedFence(source: string): boolean {
  let fenceChar: "`" | "~" | null = null;
  let fenceLen = 0;
  for (const line of source.split("\n")) {
    const trimmed = line.trimStart();
    if (fenceChar === null) {
      const m = /^(?:(?:[-+*]|\d+[.)])\s+)?(`{3,}|~{3,})/.exec(trimmed);
      if (m) {
        fenceChar = m[1]![0] as "`" | "~";
        fenceLen = m[1]!.length;
      }
    } else if (new RegExp(`^${fenceChar}{${fenceLen},}\\s*$`).test(trimmed)) {
      fenceChar = null;
      fenceLen = 0;
    }
  }
  return fenceChar !== null;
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
/** Exponential reveal time constant and maximum wait for each outstanding prefix. */
const REVEAL_TIME_MS = 65;
const MAX_LAG_MS = 150;
const FRAME_MS = 1000 / 60;

function useTailText(content: string, tail: MarkdownChunk | undefined, streaming: boolean) {
  const text = tail?.text ?? "";
  const heavy = text.length > HEAVY_TAIL_LENGTH;
  const mode = !streaming ? "instant"
    : heavy ? "throttle"
    : tail?.isUnclosedFence ? "instant" : "reveal";
  const offset = tail?.offset ?? 0;
  const [visible, setVisible] = useState(text);
  const append = useRef<((next: string) => void) | null>(null);
  const previous = useRef({ content, offset, mode });
  const lastReveal = useRef(-Infinity);
  // Hide only a newly split tail on its first render. Reconnect snapshots are already complete.
  const split = mode === "reveal" && previous.current.mode === mode &&
    offset > previous.current.offset && content.startsWith(previous.current.content) &&
    !window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

  // Keep one clock across appends. Restarting the frame on every delta can starve the reveal.
  useLayoutEffect(() => {
    if (mode === "instant") return;
    const motion = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    let target = split ? "" : text;
    let shown = target.length;
    let watermark = shown;
    let deadline = 0;
    let lastTick = performance.now();
    let frame: number | null = null;
    let timer: number | null = null;
    setVisible(target);

    const cancel = () => {
      if (frame !== null) cancelAnimationFrame(frame);
      if (timer !== null) window.clearTimeout(timer);
      frame = timer = null;
    };
    const flush = () => {
      cancel();
      lastTick = performance.now();
      shown = target.length;
      setVisible(target);
    };
    const reveal = (now: number) => {
      frame = null;
      // Frame timestamps can precede the commit clock. Rate-limit only actual reveals.
      if (now - lastReveal.current >= FRAME_MS - 1 || now >= deadline) {
        const dt = Math.max(1, now - lastTick);
        lastReveal.current = now;
        lastTick = now;
        shown += Math.ceil((target.length - shown) * (1 - Math.exp(-dt / REVEAL_TIME_MS)));
        if (now >= deadline) shown = Math.max(shown, watermark);
        // Offsets are UTF-16 code units. Finish a split code point or line ending.
        if (shown < target.length &&
            (/[\uDC00-\uDFFF]/.test(target[shown]!) ||
              (target[shown - 1] === "\r" && target[shown] === "\n"))) shown++;
        if (shown >= watermark) {
          watermark = target.length;
          deadline = now + MAX_LAG_MS;
        }
        setVisible(target.slice(0, shown));
      }
      if (shown < target.length) frame = requestAnimationFrame(reveal);
    };
    append.current = (next) => {
      if (next === target) return;
      const replaced = !next.startsWith(target);
      target = next;
      if (replaced || motion?.matches) {
        flush();
      } else if (mode === "throttle") {
        if (timer !== null) return;
        const delay = HEAVY_TAIL_INTERVAL_MS - (performance.now() - lastTick);
        if (delay <= 0) flush();
        else timer = window.setTimeout(flush, delay);
      } else if (frame === null) {
        lastTick = performance.now();
        deadline = lastTick + MAX_LAG_MS;
        watermark = target.length;
        frame = requestAnimationFrame(reveal);
      }
    };
    const resume = () => {
      if (document.visibilityState === "visible") flush();
    };
    motion?.addEventListener("change", flush);
    document.addEventListener("visibilitychange", resume);
    return () => {
      cancel();
      append.current = null;
      motion?.removeEventListener("change", flush);
      document.removeEventListener("visibilitychange", resume);
    };
  }, [mode, offset]);

  useLayoutEffect(() => {
    previous.current = { content, offset, mode };
    append.current?.(text);
  }, [content, offset, mode, text]);
  if (split) return "";
  return mode === "instant" || !text.startsWith(visible) ? text : visible;
}

export interface MarkdownContentProps {
  content: string;
  /** True while tokens are actively appending to this message. */
  streaming?: boolean;
  /** Compact muted styling for intermediate `commentary` updates. */
  variant?: "final" | "commentary";
}

export const MarkdownContent = memo(function MarkdownContent({
  content,
  streaming = false,
  variant = "final",
}: MarkdownContentProps) {
  const chunks = useMemo(() => splitStreamingMarkdownBlocks(content, streaming), [content, streaming]);
  const rootClass = variant === "commentary" ? "harn-md harn-md-commentary" : "harn-md";
  const tailChunk = chunks[chunks.length - 1];
  const tailText = useTailText(content, tailChunk, streaming);
  const showProseCaret = streaming && (!tailChunk || !tailChunk.isUnclosedFence);

  return (
    <div className={rootClass}>
      {chunks.map((chunk, idx) => {
        const isTail = idx === chunks.length - 1;
        return (
          <MemoMarkdownBlock
            key={`md_${chunk.offset}`}
            text={isTail ? tailText : chunk.text}
            listContinues={chunk.listContinues}
            streamingFence={streaming && isTail && chunk.isUnclosedFence}
          />
        );
      })}
      {showProseCaret && <span className="harn-stream-caret" aria-hidden="true" />}
    </div>
  );
});
