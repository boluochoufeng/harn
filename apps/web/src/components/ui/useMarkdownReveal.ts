import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { advanceReveal, type Arrival } from "./markdownReveal";
import { cancelReveal, queueReveal, type RevealRow } from "./markdownRevealScheduler";
import {
  observeSelection, recordFade, selectedFadingWords, WORD_FADE_MS, type FadeHold,
} from "./markdownWordFade";

interface Progress {
  content: string;
  snapshotGen: number;
  shown: number;
  arrivals: Arrival[];
}

/** Limit retained replies across thread switches and collapsed commentary. */
const REMEMBERED_REPLIES = 64;
const drawn = new Map<string, Progress | null>();

interface RevealOptions {
  content: string;
  streaming: boolean;
  pace: boolean;
  snapshotGen: number;
  flush: boolean;
  revealFromStart: boolean;
  revealKey?: string;
}

export function useMarkdownReveal({
  content, streaming, pace, snapshotGen, flush, revealFromStart, revealKey,
}: RevealOptions) {
  const root = useRef<HTMLDivElement>(null);
  const enabled = streaming && pace;
  const [progress] = useState(() => {
    const saved = revealKey ? drawn.get(revealKey) : undefined;
    const resume = saved?.content === content && saved.snapshotGen === snapshotGen;
    const fresh = saved === undefined && enabled && revealFromStart;
    const shown = resume ? saved.shown : fresh ? 0 : content.length;
    return {
      content, snapshotGen, shown, enabled,
      arrivals: resume && shown < content.length ? saved.arrivals.slice() : [] as Arrival[],
      target: content.slice(0, shown),
      fence: { offset: 0, open: null as string | null },
      samples: [{ at: -Infinity, length: shown }],
      keepBlocks: streaming || shown < content.length,
    };
  });
  const [view, setView] = useState({ shown: progress.shown, from: progress.shown, linger: false });
  const [armed, setArmed] = useState(view.shown === 0);
  const [hold, setHold] = useState<FadeHold>();
  const [row] = useState<RevealRow>(() => ({
    costs: [],
    steppedAt: -Infinity,
    step(now) {
      const { target, arrivals } = progress;
      let shown = advanceReveal(target, progress.shown, arrivals, now, progress.fence);
      // An unfinished fence header can sleep until another delivery or settlement.
      if (!arrivals.length && !progress.enabled) shown = target.length;
      if (shown === target.length || !arrivals.length) {
        cancelReveal(row);
        arrivals.length = 0;
      }
      if (shown === progress.shown) return;
      progress.shown = shown;
      const from = recordFade(progress.samples, shown, now);
      return () => setView({ shown, from, linger: true });
    },
  }));

  const active = enabled || view.shown < content.length || view.linger;
  const motion = useMemo(
    () => active ? globalThis.matchMedia?.("(prefers-reduced-motion: reduce)") : undefined,
    [active],
  );
  // Durable messages carry generation zero even when the live turn began with a snapshot.
  const snapshot = snapshotGen !== progress.snapshotGen && (streaming || snapshotGen !== 0);
  const changed = content !== progress.content;
  const plain = flush || motion?.matches || snapshot || (changed &&
    (!content.startsWith(progress.content) || (!enabled && progress.shown === progress.content.length)));
  const revealing = !plain && view.shown < content.length;
  const fading = !plain && (revealing || view.linger);
  useLayoutEffect(() => {
    if (armed || (!enabled && !revealing) || plain) return;
    const frame = requestAnimationFrame(() => setArmed(true));
    return () => cancelAnimationFrame(frame);
  }, [armed, enabled, revealing, plain]);

  useLayoutEffect(() => {
    if (!fading) return;
    return observeSelection(() => {
      const next = selectedFadingWords(root.current);
      setHold(prev => prev?.from === next?.from && prev?.to === next?.to ? prev : next);
    });
  }, [fading]);

  useLayoutEffect(() => {
    if (revealing || !view.linger || hold) return;
    const elapsed = performance.now() - progress.samples.at(-1)!.at;
    const timer = window.setTimeout(() => {
      if (!selectedFadingWords(root.current)) setView({ ...view, from: view.shown, linger: false });
    }, Math.max(0, WORD_FADE_MS - elapsed));
    return () => clearTimeout(timer);
  }, [revealing, view, hold, progress]);

  const finish = useCallback(() => {
    cancelReveal(row);
    const shown = progress.content.length;
    progress.target = progress.content;
    progress.shown = shown;
    progress.arrivals.length = 0;
    progress.fence = { offset: 0, open: null };
    progress.samples = [{ at: -Infinity, length: shown }];
    setView({ shown, from: shown, linger: false });
    setHold(undefined);
  }, [progress, row]);

  useLayoutEffect(() => {
    progress.content = content;
    progress.snapshotGen = snapshotGen;
    progress.enabled = enabled;
    progress.keepBlocks ||= streaming;
    if (plain) return finish();
    if (progress.shown >= content.length) return;
    // Carry a split surrogate pair or CRLF across deliveries.
    const target = enabled ? content.replace(/[\uD800-\uDBFF\r]$/, "") : content;
    const from = progress.arrivals.at(-1)?.to ?? progress.target.length;
    if (target.length > from) progress.arrivals.push({ from, to: target.length, at: performance.now() });
    progress.target = target;
    if (progress.shown < target.length) queueReveal(row);
  }, [content, enabled, streaming, snapshotGen, plain, finish, progress, row]);

  useLayoutEffect(() => {
    if (!fading) return;
    const reduce = () => {
      if (motion?.matches) finish();
    };
    const resume = () => {
      if (revealing && document.visibilityState === "visible") finish();
    };
    motion?.addEventListener("change", reduce);
    document.addEventListener("visibilitychange", resume);
    return () => {
      motion?.removeEventListener("change", reduce);
      document.removeEventListener("visibilitychange", resume);
    };
  }, [revealing, fading, motion, finish]);

  useLayoutEffect(() => () => {
    cancelReveal(row);
    if (!revealKey || !progress.keepBlocks) return;
    drawn.delete(revealKey);
    const { content, shown, snapshotGen, arrivals } = progress;
    drawn.set(revealKey, shown === content.length ? null : { content, shown, snapshotGen, arrivals });
    if (drawn.size > REMEMBERED_REPLIES) drawn.delete(drawn.keys().next().value!);
  }, [progress, row, revealKey]);

  return {
    root, revealing, keepBlocks: streaming || progress.keepBlocks,
    visible: plain ? content : content.slice(0, view.shown),
    fade: fading && armed, fadeFrom: fading ? view.from : undefined, hold,
  };
}
