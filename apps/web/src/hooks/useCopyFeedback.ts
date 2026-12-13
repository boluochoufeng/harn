import { useCallback, useEffect, useRef, useState } from "react";

const DEFAULT_COPY_FEEDBACK_MS = 1200;

/** Writes text to the clipboard and confirms feedback only after the write succeeds. */
export function useCopyFeedback(durationMs = DEFAULT_COPY_FEEDBACK_MS): {
  copiedKey: string | null;
  copy: (text: string, key?: string) => Promise<boolean>;
} {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  const copy = useCallback(
    async (text: string, key = "default"): Promise<boolean> => {
      if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) {
        return false;
      }
      try {
        await navigator.clipboard.writeText(text);
      } catch {
        return false;
      }
      if (!mountedRef.current) return true;
      setCopiedKey(key);
      if (timerRef.current) clearTimeout(timerRef.current);
      timerRef.current = setTimeout(() => setCopiedKey(null), durationMs);
      return true;
    },
    [durationMs],
  );

  return { copiedKey, copy };
}
