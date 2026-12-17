import { flushSync } from "react-dom";

/** CSS interpolates between DOM updates at about 17 Hz. */
const ARRIVAL_STEP_MS = 60;
/** Leave three quarters of the main thread for interaction, layout and paint. */
const REVEAL_BUSY_SHARE = 1 / 4;
/** Reject isolated expensive renders when budgeting the next step. */
const COST_SAMPLES = 3;
/** Recent consecutive frame gaps exclude parked time and stale refresh rates. */
const FRAME_SAMPLES = 16;
const DEFAULT_PERIOD = 1000 / 60;
const MIN_PERIOD = 1000 / 240;
const MAX_PERIOD = 1000 / 30;
/** Wake two frames early to absorb timer jitter. */
const PARK_FRAMES = 2;
/** Background documents may never get a frame. */
const HIDDEN_STEP_MS = 100;

export interface RevealRow {
  costs: number[];
  steppedAt: number;
  step: (now: number) => (() => void) | undefined;
}

const waiting = new Set<RevealRow>();
const gaps: number[] = [];
let previousFrame: number | undefined;
let frame: number | undefined;
let timer: number | undefined;

function cancel() {
  if (frame !== undefined) cancelAnimationFrame(frame);
  if (timer !== undefined) clearTimeout(timer);
  frame = timer = previousFrame = undefined;
}

function schedule() {
  if (!waiting.size || frame !== undefined || timer !== undefined) return;
  if (document.hidden) {
    previousFrame = undefined;
    timer = window.setTimeout(() => run(), HIDDEN_STEP_MS);
  } else {
    frame = requestAnimationFrame(run);
  }
}

function run(timestamp?: number) {
  frame = timer = undefined;
  if (timestamp !== undefined && previousFrame !== undefined && timestamp > previousFrame) {
    gaps.push(timestamp - previousFrame);
    if (gaps.length > FRAME_SAMPLES) gaps.shift();
  }
  previousFrame = timestamp;
  let oldest: RevealRow | undefined;
  let cost = 0;
  for (const row of waiting) {
    if (!oldest || row.steppedAt < oldest.steppedAt) oldest = row;
    const sorted = [...row.costs].sort((a, b) => a - b);
    cost += sorted.length === 2 ? (sorted[0]! + sorted[1]!) / 2 : sorted[1] ?? sorted[0] ?? 0;
  }
  if (!oldest) return;
  const now = performance.now();
  const spacing = Math.max(ARRIVAL_STEP_MS, cost / REVEAL_BUSY_SHARE);
  const wait = oldest.steppedAt + spacing - now;
  const period = Math.min(MAX_PERIOD, Math.max(MIN_PERIOD,
    [...gaps].sort((a, b) => a - b)[Math.floor(gaps.length / 4)] ?? DEFAULT_PERIOD));
  if (!document.hidden && wait > (PARK_FRAMES + 1) * period) {
    previousFrame = undefined;
    timer = window.setTimeout(() => {
      timer = undefined;
      schedule();
    }, wait - PARK_FRAMES * period);
    return;
  }
  const { scheduling } = navigator as Navigator & { scheduling?: { isInputPending?: () => boolean } };
  if (wait <= 0 && !scheduling?.isInputPending?.()) {
    oldest.steppedAt = now;
    const commit = oldest.step(now);
    if (commit) {
      const startedAt = performance.now();
      flushSync(commit);
      oldest.costs.push(performance.now() - startedAt);
      if (oldest.costs.length > COST_SAMPLES) oldest.costs.shift();
    }
  }
  schedule();
}

function visibilityChanged() {
  cancel();
  schedule();
}

export function queueReveal(row: RevealRow) {
  if (waiting.has(row)) return;
  if (!waiting.size) document.addEventListener("visibilitychange", visibilityChanged);
  waiting.add(row);
  if (timer !== undefined && !document.hidden) cancel();
  schedule();
}

export function cancelReveal(row: RevealRow) {
  if (!waiting.delete(row)) return;
  if (!waiting.size) {
    cancel();
    gaps.length = 0;
    document.removeEventListener("visibilitychange", visibilityChanged);
  }
}
