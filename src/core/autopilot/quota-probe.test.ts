import { describe, expect, it } from "vitest";
import { nextQuotaProbeMs, quotaBackoffMs } from "./quota-probe.js";

describe("quotaBackoffMs", () => {
  it.each([[-3, 30_000], [0, 30_000], [1, 30_000], [2, 60_000], [3, 120_000],
    [4, 240_000], [100, 240_000], [NaN, NaN]])("%s attempts gives %s ms", (attempts, expected) => {
    expect(quotaBackoffMs(attempts)).toBe(expected);
  });
});

describe("nextQuotaProbeMs", () => {
  const nowMs = Date.UTC(2026, 0, 1);
  it.each([
    { reason: "another candidate", hasNextCandidate: true, resetMs: nowMs + 99_000, delay: 0 },
    { reason: "another candidate with invalid reset", hasNextCandidate: true, resetMs: NaN, delay: 0 },
    { reason: "near reset", hasNextCandidate: false, resetMs: nowMs + 1, delay: 1 },
    { reason: "far reset", hasNextCandidate: false, resetMs: nowMs + 900_001, delay: 900_000 },
    { reason: "reset exactly now", hasNextCandidate: false, resetMs: nowMs, delay: 60_000 },
    { reason: "past reset", hasNextCandidate: false, resetMs: nowMs - 1, delay: 60_000 },
    { reason: "unparseable reset", hasNextCandidate: false, resetMs: NaN, delay: 60_000 },
    { reason: "nonfinite reset", hasNextCandidate: false, resetMs: Infinity, delay: 60_000 },
  ])("$reason", ({ hasNextCandidate, resetMs, delay }) => {
    expect(nextQuotaProbeMs({ hasNextCandidate, nowMs, resetMs, attempts: 1 })).toBe(nowMs + delay);
  });
});
