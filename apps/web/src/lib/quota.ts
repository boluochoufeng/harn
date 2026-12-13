import type { QuotaBucket, QuotaSnapshot } from "@/generated/protocol";

function bucketHasSpendableCredits(bucket: QuotaBucket): boolean {
  return Boolean(bucket.credits && (bucket.credits.unlimited || bucket.credits.has_credits));
}

function isBucketRateLimited(bucket: QuotaBucket, nowMs: number): boolean {
  const windows = [bucket.primary, bucket.secondary].filter(
    (w): w is NonNullable<typeof w> => Boolean(w),
  );
  let anyExhaustedWindow = false;
  let anyActiveExhaustedWindow = false;
  const knownResets: number[] = [];

  for (const w of windows) {
    if (w.resets_at_ms != null) {
      knownResets.push(w.resets_at_ms);
    }
    if (w.used_percent >= 100) {
      anyExhaustedWindow = true;
      if (w.resets_at_ms == null || nowMs < w.resets_at_ms) {
        anyActiveExhaustedWindow = true;
      }
    }
  }

  const anyFutureReset = knownResets.some((reset) => nowMs < reset);

  if (bucket.spend_control_reached === true) {
    return true;
  }

  if (bucket.rate_limit_reached_type != null) {
    if (anyExhaustedWindow) {
      return anyActiveExhaustedWindow;
    }
    return knownResets.length === 0 || anyFutureReset;
  }

  return anyActiveExhaustedWindow && !bucketHasSpendableCredits(bucket);
}

/**
 * Mirrors `crates/harn-ledger/src/quota.rs` (`evaluate_snapshot_limits`) so UI status pills agree
 * with daemon availability across all buckets, primary/secondary windows, reset times, and credits.
 */
export function isQuotaSnapshotRateLimited(
  snapshot: QuotaSnapshot | null | undefined,
  nowMs = Date.now(),
): boolean {
  if (!snapshot) return false;
  if (snapshot.buckets.some((bucket) => isBucketRateLimited(bucket, nowMs))) {
    return true;
  }
  const anySpendableCredits = snapshot.buckets.some(bucketHasSpendableCredits);
  if (snapshot.ordinary_usage_allowed === false && !anySpendableCredits) {
    const allResets = snapshot.buckets
      .flatMap((b) => [b.primary?.resets_at_ms, b.secondary?.resets_at_ms])
      .filter((r): r is number => r != null);
    if (allResets.length === 0 || allResets.some((reset) => nowMs < reset)) {
      return true;
    }
  }
  return false;
}
