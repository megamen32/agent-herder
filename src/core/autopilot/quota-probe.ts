export function quotaBackoffMs(attempts: number): number {
  return Math.min(5 * 60_000, 30_000 * (2 ** Math.max(0, Math.min(3, attempts - 1))));
}

export function nextQuotaProbeMs(input: {
  readonly hasNextCandidate: boolean;
  readonly nowMs: number;
  readonly resetMs: number;
  readonly attempts: number;
}): number {
  const { hasNextCandidate, nowMs, resetMs, attempts } = input;
  // A skipped model's reset cannot delay an independent next candidate.
  if (hasNextCandidate) return nowMs;
  if (Number.isFinite(resetMs) && resetMs > nowMs) return Math.min(resetMs, nowMs + 15 * 60_000);
  return nowMs + quotaBackoffMs(attempts + 1);
}
