import {
  createContext,
  isValidElement,
  memo,
  useContext,
  useMemo,
  useEffect,
  useState,
  type ReactNode,
} from "react";
import Markdown, { type Components } from "react-markdown";
import remend from "remend";
import remarkCjkFriendly from "remark-cjk-friendly";
import remarkGfm from "remark-gfm";
import { parseCodeFenceInfo } from "./syntaxHighlight";
import { CodeBlock } from "./CodeBlock";
import { fenceAfterLine, unclosedFence } from "./markdownReveal";
import { rehypeWordFade, WordGroup, type FadeHold } from "./markdownWordFade";
import { useMarkdownReveal } from "./useMarkdownReveal";

/** Matches the quiet notice in LiveStatusBar without ticking the Markdown tree. */
const QUIET_CARET_HIDE_MS = 10_000;
const REMARK_PLUGINS = [remarkGfm, remarkCjkFriendly];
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
/** Limit the mutable tail of lists with long review comments to about 1 KiB of text. */
const LIST_BATCH_CHARS = 1024;

function simpleListCuts(lines: string[]): number[] {
  const cuts: number[] = [];
  const first = /^([*+-]|(\d{1,9})([.)])) /.exec(lines[0]!);
  if (!first) return [];
  const start = Number(first[2]);
  const marker = first[3] ?? first[1]!;
  let offset = 0;
  let batchStart = 0;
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
    if (i - batchStart >= LIST_BATCH_SIZE || offset - (cuts.at(-1) ?? 0) >= LIST_BATCH_CHARS) {
      cuts.push(offset);
      batchStart = i;
    }
    offset += line.length + 1;
  }
  return cuts;
}

function createBlockSplitter() {
  let previous = "";
  let mode = false;
  let chunks: MarkdownChunk[] = [];
  return (source: string, streaming: boolean) => {
    const tail = chunks.at(-1);
    const append = tail && streaming === mode && source.startsWith(previous) && !source.includes("\r");
    const offset = append ? tail.offset : 0;
    const suffix = source.slice(offset);
    if (hasReferenceDefinitions(suffix)) {
      previous = "";
      chunks = [];
      return [{ offset: 0, text: source, isUnclosedFence: !!unclosedFence(source) }];
    }
    previous = source;
    mode = streaming;
    chunks = append ? chunks.slice(0, -1) : [];
    scanBlocks(suffix, offset, streaming, chunks);
    return chunks;
  };
}

const splitBlocks = createBlockSplitter();

/** Splits Markdown into offset-anchored chunks, reusing closed blocks on append. */
export function splitStreamingMarkdownBlocks(source: string, streaming = true): MarkdownChunk[] {
  return splitBlocks(source, streaming);
}

function scanBlocks(source: string, offset: number, streaming: boolean, chunks: MarkdownChunk[]) {
  const lines = source.split("\n");
  let chunkStartOffset = offset;
  let chunkLines: string[] = [];
  let cursorOffset = offset;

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
  span: WordGroup,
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

interface BlockProps {
  text: string;
  streamingFence: boolean;
  listContinues?: boolean;
  fadeBase: number;
  fadeFrom?: number;
  fadeHold?: FadeHold;
  fadeSettled: boolean;
}

const MemoMarkdownBlock = memo(function MemoMarkdownBlock({
  text, streamingFence, listContinues, fadeBase, fadeFrom, fadeHold,
}: BlockProps) {
  return (
    <StreamingFenceContext.Provider value={streamingFence}>
      <Markdown
        remarkPlugins={REMARK_PLUGINS}
        rehypePlugins={fadeFrom === undefined ? [] : [
          [rehypeWordFade, { base: fadeBase, from: fadeFrom, hold: fadeHold }],
        ]}
        urlTransform={sanitizeMarkdownUrl}
        components={listContinues ? LIST_BATCH_COMPONENTS : MARKDOWN_COMPONENTS}
      >
        {text}
      </Markdown>
    </StreamingFenceContext.Provider>
  );
}, (prev, next) =>
  prev.text === next.text && prev.streamingFence === next.streamingFence &&
  prev.listContinues === next.listContinues && prev.fadeBase === next.fadeBase &&
  prev.fadeHold === next.fadeHold &&
  (prev.fadeFrom === next.fadeFrom ||
    (next.fadeSettled && prev.fadeFrom !== undefined && next.fadeFrom !== undefined)),
);

export interface MarkdownContentProps {
  content: string;
  /** Identifies a reply across viewport remounts. */
  revealKey?: string;
  /** Starts newly arrived replies at the beginning of the first burst. */
  revealFromStart?: boolean;
  /** Exposes plain text immediately for thread search. */
  flush?: boolean;
  /** True while tokens are actively appending to this message. */
  streaming?: boolean;
  /** Allows the active writing item to reveal new text over successive frames. */
  pace?: boolean;
  /** Forces an immediate replacement even when a fresh snapshot extends the live prefix. */
  snapshotGen?: number;
  /** Compact muted styling for intermediate `commentary` updates. */
  variant?: "final" | "commentary";
}

export const MarkdownContent = memo(function MarkdownContent(props: MarkdownContentProps) {
  return <MarkdownReply key={props.revealKey} {...props} />;
});

function MarkdownReply({
  content,
  streaming = false,
  variant = "final",
  pace = true,
  snapshotGen = 0,
  revealKey,
  revealFromStart = false,
  flush = false,
}: MarkdownContentProps) {
  const { root, visible, revealing, keepBlocks, fade, fadeFrom, hold } = useMarkdownReveal({
    content, streaming, pace, snapshotGen, revealKey, revealFromStart, flush,
  });
  const live = streaming || revealing;
  const split = useMemo(createBlockSplitter, []);
  const chunks = useMemo(() => split(visible, keepBlocks), [split, visible, keepBlocks]);
  const rootClass = variant === "commentary" ? "harn-md harn-md-commentary" : "harn-md";
  const tailChunk = chunks.at(-1);
  const repairTail = live && !tailChunk?.isUnclosedFence;
  const [caretQuiet, setCaretQuiet] = useState(false);
  useEffect(() => {
    setCaretQuiet(false);
    if (!repairTail || revealing) return;
    const timer = window.setTimeout(() => setCaretQuiet(true), QUIET_CARET_HIDE_MS);
    return () => window.clearTimeout(timer);
  }, [repairTail, revealing, content]);
  const tailText = useMemo(() => {
    if (!tailChunk || !repairTail) return tailChunk?.text;
    return remend(tailChunk.text, { linkMode: "text-only" });
  }, [tailChunk, repairTail]);

  return (
    <div
      ref={root}
      className={rootClass}
      data-word-fade={fade ? "" : undefined}
      data-block-fade={fade ? "" : undefined}
    >
      {chunks.map((chunk) => {
        const isTail = chunk === tailChunk;
        const end = chunk.offset + chunk.text.length;
        const fadeHold = hold && chunk.offset < hold.to && end > hold.from ? hold : undefined;
        return (
          <MemoMarkdownBlock
            key={`md_${chunk.offset}`}
            text={isTail ? tailText! : chunk.text}
            listContinues={chunk.listContinues}
            streamingFence={live && isTail && chunk.isUnclosedFence}
            fadeBase={chunk.offset}
            fadeFrom={fadeFrom !== undefined && (end > fadeFrom || fadeHold) ? fadeFrom : undefined}
            fadeHold={fadeHold}
            fadeSettled={!isTail}
          />
        );
      })}
      {repairTail && !caretQuiet && <span className="harn-stream-caret" aria-hidden="true" />}
    </div>
  );
}
