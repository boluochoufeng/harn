/** Tracks the opening marker so a shorter or differently tagged run stays in the code body. */
export function fenceAfterLine(line: string, open: string | null): string | null {
  const trimmed = line.trimStart();
  if (!open) return /^(?:(?:[-+*]|\d+[.)])\s+)?(`{3,}|~{3,})/.exec(trimmed)?.[1] ?? null;
  if (!trimmed.startsWith(open)) return open;
  return /^(?:`+|~+)\s*$/.test(trimmed) ? null : open;
}

export function unclosedFence(source: string): string | null {
  if (!source.includes("```") && !source.includes("~~~")) return null;
  let open: string | null = null;
  for (const line of source.split("\n")) open = fenceAfterLine(line, open);
  return open;
}

const graphemes = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" })
  : null;

function graphemeEnd(text: string, cut: number): number {
  if (cut === 0 || cut >= text.length) return cut;
  if (text[cut - 1] === "\r" && text[cut] === "\n") return cut + 1;
  if (text.charCodeAt(cut - 1) < 128 && text.charCodeAt(cut) < 128) return cut;
  const cluster = graphemes?.segment(text).containing(cut - 1);
  if (cluster) return cluster.index + cluster.segment.length;
  return /[\uDC00-\uDFFF]/.test(text[cut]!) ? cut + 1 : cut;
}

// Group common complete spans. Unresolved suffixes may wait only until their opener is due.
function inlineBoundary(line: string, cut: number, due: number): number {
  const markers = /`+|\*\*|__|~~|\[|\*$/g;
  for (let match; (match = markers.exec(line)) && match.index < cut;) {
    const marker = match[0];
    const start = match.index;
    let end: number;
    if (marker === "[") {
      const label = line.indexOf("]", markers.lastIndex);
      if (label < 0 || label + 1 === line.length) end = -1;
      else if (line[label + 1] === "(") {
        let depth = 1;
        end = label + 2;
        while (end < line.length) {
          if (line[end] === "(") depth++;
          if (line[end] === ")" && --depth === 0) break;
          end++;
        }
        if (depth) end = -1;
      } else end = label;
    } else {
      end = line.indexOf(marker, markers.lastIndex);
    }
    if (end < 0) return due > start ? cut : start;
    markers.lastIndex = end + marker.length;
    if (cut < markers.lastIndex) return markers.lastIndex;
  }
  return cut;
}

/** Chooses a real prefix of the received source, including any syntax already spanning the cut. */
export function revealOffset(text: string, shown: number, candidate: number, baseOffset: number): number {
  if (candidate <= shown) return shown;
  const start = text.lastIndexOf("\n", candidate - 1) + 1;
  if (start === candidate) return candidate;
  const newline = text.indexOf("\n", start);
  const end = newline < 0 ? text.length : newline;
  const line = text.slice(start, end);
  const cut = candidate - start;
  const open = unclosedFence(text.slice(0, start));
  const next = fenceAfterLine(line, open);
  let offset = candidate;
  if (open !== next) {
    // A marker alone mounts a neutral shell. Wait for the complete language/filename.
    const markerEnd = next && start + line.indexOf(next) + next.length;
    if (newline >= 0) offset = newline + 1;
    else if (markerEnd && baseOffset <= markerEnd) offset = markerEnd;
    else offset = end;
  } else if (
    newline < 0 && /^(?:(?:[-+*]|\d+[.)])\s+)?(?:`+|~+)$/.test(line.trimStart()) &&
    (!open || line.trimStart().startsWith(open[0]!)) &&
    baseOffset <= start + line.search(/[`~]/)
  ) {
    offset = start;
  } else if (open) {
    // Prefer finishing a token or line within two units of the linear budget.
    const nearby = text.slice(candidate, Math.min(candidate + 2, end + 1)).search(/[\s,;(){}]/);
    if (nearby >= 0) offset += nearby + 1;
  } else if (line.includes("|") && (/^[\s|:-]+$/.test(line) || line.trimStart().startsWith("|"))) {
    // Keep received table rows together, including their alignment delimiters.
    const complete = newline >= 0 || (line.trimEnd().endsWith("|") && line.trim().length > 1);
    offset = !complete && baseOffset <= start ? start : end;
  } else {
    offset = start + inlineBoundary(line, cut, newline < 0 ? baseOffset - start : line.length);
  }
  return offset <= shown ? shown : graphemeEnd(text, offset);
}
