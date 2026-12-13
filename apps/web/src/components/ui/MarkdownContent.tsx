import {
  createContext,
  isValidElement,
  memo,
  useContext,
  useDeferredValue,
  useMemo,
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
}

function hasReferenceDefinitions(source: string): boolean {
  return /^ {0,3}\[[^\]]+\]:\s*\S/m.test(source);
}

/**
 * Splits streaming Markdown into offset-anchored top-level chunks so previously closed
 * paragraphs, lists, tables, and code blocks remain memoized while the tail streams.
 */
export function splitStreamingMarkdownBlocks(source: string): MarkdownChunk[] {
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
      chunks.push({ offset: chunkStartOffset, text, isUnclosedFence: unclosedFence });
    }
    chunkLines = [];
  };

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]!;
    const trimmedStart = line.trimStart();

    if (activeFenceChar === null) {
      const openMatch = /^(`{3,}|~{3,})/.exec(trimmedStart);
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
          /^\s*[-*+]\s|^\s*\d+[.)]\s/.test(nextLine) ||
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
      const m = /^(`{3,}|~{3,})/.exec(trimmed);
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

const MemoMarkdownBlock = memo(function MemoMarkdownBlock({
  text,
  streamingFence,
}: {
  text: string;
  streamingFence: boolean;
}) {
  return (
    <StreamingFenceContext.Provider value={streamingFence}>
      <Markdown
        remarkPlugins={REMARK_PLUGINS}
        urlTransform={sanitizeMarkdownUrl}
        components={MARKDOWN_COMPONENTS}
      >
        {text}
      </Markdown>
    </StreamingFenceContext.Provider>
  );
});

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
  // Defer rapid streaming Markdown re-parses so scrolling, clicks, and typing stay responsive.
  const deferredContent = useDeferredValue(content);
  const effectiveContent = streaming ? deferredContent : content;
  const chunks = useMemo(() => splitStreamingMarkdownBlocks(effectiveContent), [effectiveContent]);
  const rootClass = variant === "commentary" ? "harn-md harn-md-commentary" : "harn-md";
  const tailChunk = chunks[chunks.length - 1];
  const showProseCaret = streaming && (!tailChunk || !tailChunk.isUnclosedFence);

  return (
    <div className={rootClass}>
      {chunks.map((chunk, idx) => {
        const isTail = idx === chunks.length - 1;
        return (
          <MemoMarkdownBlock
            key={`md_${chunk.offset}`}
            text={chunk.text}
            streamingFence={streaming && isTail && chunk.isUnclosedFence}
          />
        );
      })}
      {showProseCaret && <span className="harn-stream-caret" aria-hidden="true" />}
    </div>
  );
});
