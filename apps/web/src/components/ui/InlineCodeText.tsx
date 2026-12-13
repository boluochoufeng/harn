import { Fragment } from "react";

/**
 * Renders inline Markdown backtick code spans without introducing a heavy parser.
 */
export function InlineCodeText({
  text,
  compact = false,
}: {
  text: string;
  compact?: boolean;
}) {
  const parts = text.split(/(`[^`]+`)/g);
  return (
    <>
      {parts.map((part, idx) =>
        part.startsWith("`") && part.endsWith("`") && part.length > 2 ? (
          <code
            key={idx}
            className={
              compact
                ? "harn-mono rounded-[3px] px-1 py-0.5 text-[11.5px]"
                : "harn-mono rounded-[4px] px-1.5 py-0.5 text-[12.5px]"
            }
            style={{ background: "var(--harn-elevated-2)" }}
          >
            {part.slice(1, -1)}
          </code>
        ) : (
          <Fragment key={idx}>{part}</Fragment>
        ),
      )}
    </>
  );
}
