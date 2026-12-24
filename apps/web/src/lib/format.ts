export function formatCountdown(resetsAtMs?: number | null): string {
  if (!resetsAtMs) return "";
  const diffMin = Math.max(0, Math.round((resetsAtMs - Date.now()) / 60_000));
  if (diffMin < 60) return `${diffMin}m`;
  const hours = Math.floor(diffMin / 60);
  const mins = diffMin % 60;
  if (hours < 24) return mins > 0 ? `${hours}h${mins}m` : `${hours}h`;
  const days = Math.floor(hours / 24);
  return `${days}d`;
}

export function formatTokensCompact(count: number): string {
  if (count >= 999_500) return `${(count / 1_000_000).toFixed(1)}M`;
  if (count >= 99_950) return `${Math.round(count / 1000)}k`;
  if (count >= 1000) return `${(count / 1000).toFixed(1)}k`;
  return String(count);
}

export function formatMemoryMb(bytes?: number | null): string {
  if (bytes === undefined) return "—";
  if (bytes === null) return "Unavailable";
  return `${Math.round(bytes / (1024 * 1024))} MB`;
}

export function formatClock(ms: number): string {
  const date = new Date(ms);
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
}

/** Truncates `text` by Unicode scalar values so UTF-16 surrogate pairs are never split. */
export function truncateCodePoints(text: string, maxCodePoints: number, suffix = "…"): string {
  const chars = Array.from(text);
  if (chars.length <= maxCodePoints) return text;
  const keep = Math.max(1, maxCodePoints - Array.from(suffix).length);
  return `${chars.slice(0, keep).join("").trimEnd()}${suffix}`;
}
