import { memo, useEffect, useMemo, useState } from "react";
import { Check, Copy, WrapText } from "lucide-react";
import { useCopyFeedback } from "@/hooks/useCopyFeedback";
import {
  getLoadedHighlighter,
  highlightCodeSync,
  loadHighlighter,
} from "@/lib/syntaxHighlight";

export interface CodeBlockProps {
  code: string;
  language: string | null;
  filename?: string | null;
  displayLabel?: string;
  /** True while this code block is still receiving streamed lines inside an open fence. */
  streaming?: boolean;
}

export const CodeBlock = memo(function CodeBlock({
  code,
  language,
  filename,
  displayLabel,
  streaming = false,
}: CodeBlockProps) {
  const [wrapped, setWrapped] = useState(false);
  const { copiedKey, copy } = useCopyFeedback();
  const copied = copiedKey !== null;
  const [highlighter, setHighlighter] = useState(() => getLoadedHighlighter());

  // Warm the lazy highlighter as soon as a fenced block appears (even while still streaming).
  useEffect(() => {
    if (highlighter || !language) return;
    let alive = true;
    void loadHighlighter().then((inst) => {
      if (alive) setHighlighter(inst);
    });
    return () => {
      alive = false;
    };
  }, [highlighter, language]);

  // Stream plain text inside the mounted shell while the fence is open, then highlight on close.
  const highlighted = useMemo(
    () => (streaming ? null : highlightCodeSync(highlighter, code, language)),
    [highlighter, code, language, streaming],
  );

  const handleCopy = () => {
    copy(code.endsWith("\n") ? code.slice(0, -1) : code);
  };

  const label = filename
    ? `${displayLabel ?? language ?? "text"} · ${filename}`
    : (displayLabel ?? language ?? "text");

  return (
    <div
      className="my-2.5 w-full overflow-hidden rounded-[8px]"
      style={{
        background: "var(--harn-code-bg)",
        border: "1px solid var(--harn-border)",
      }}
    >
      <div
        className="flex h-[28px] items-center justify-between gap-2 px-3 select-none"
        style={{
          borderBottom: "1px solid var(--harn-border-subtle)",
          color: "var(--harn-fg-muted)",
        }}
      >
        <span className="harn-mono truncate text-[11.5px]">{label}</span>
        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            onClick={() => setWrapped((v) => !v)}
            aria-pressed={wrapped}
            aria-label={wrapped ? "Disable line wrap" : "Wrap lines"}
            title={wrapped ? "Disable line wrap" : "Wrap lines"}
            className="inline-flex h-[22px] cursor-pointer items-center gap-1 rounded-[5px] px-1.5 text-[11px] transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)]"
            style={{
              background: wrapped ? "var(--harn-active)" : "transparent",
              color: wrapped ? "var(--harn-fg)" : "var(--harn-fg-muted)",
            }}
          >
            <WrapText size={11.5} />
            <span>Wrap</span>
          </button>
          <button
            type="button"
            onClick={handleCopy}
            aria-label={copied ? "Copied code" : "Copy code"}
            title="Copy code"
            className="inline-flex h-[22px] cursor-pointer items-center gap-1 rounded-[5px] px-1.5 text-[11px] transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)]"
            style={{
              color: copied ? "var(--harn-ready-fg)" : "var(--harn-fg-muted)",
            }}
          >
            {copied ? <Check size={11.5} strokeWidth={2.4} /> : <Copy size={11.5} />}
            <span>{copied ? "Copied" : "Copy"}</span>
          </button>
        </div>
      </div>

      <pre
        className={`harn-code-surface harn-scroll m-0 overflow-x-auto px-3.5 py-2.5 ${
          wrapped ? "whitespace-pre-wrap break-words" : "whitespace-pre"
        }`}
      >
        <code>{highlighted ?? code}</code>
      </pre>
    </div>
  );
});
