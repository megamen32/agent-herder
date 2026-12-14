import { describe, expect, it } from "vitest";
import { filterLogs, formatLogTime, levelClass, normalizeLogs } from "../src/web-ui/logs-console.js";

const row = { time: "2026-12-13T12:34:56Z", last_time: "2026-12-13T12:35:00Z", level: "warn" as const, priority: 4, pid: 12, target: "server::http", message: "Request failed", count: 3 };

describe("logs model", () => {
  it("prefers structured rows, including an empty array, and falls back only when absent", () => {
    expect(normalizeLogs({ lines: ["old"], rows: [row] })).toEqual({ rows: [row], lines: [] });
    expect(normalizeLogs({ lines: ["old"], rows: [] })).toEqual({ rows: [], lines: [] });
    expect(normalizeLogs({ lines: ["old"] })).toEqual({ rows: null, lines: ["old"] });
    expect(normalizeLogs({})).toEqual({ rows: null, lines: [] });
  });
  it("filters message and target case-insensitively and preserves legacy search", () => {
    expect(filterLogs({ rows: [row], lines: [] }, " HTTP ").rows).toEqual([row]);
    expect(filterLogs({ rows: [row], lines: [] }, "FAILED").rows).toEqual([row]);
    expect(filterLogs({ rows: [row], lines: [] }, "missing").rows).toEqual([]);
    const multiline = { ...row, unit: "agent-herder.service", message: "Request failed\nRetry scheduled" };
    expect(filterLogs({ rows: [multiline], lines: [] }, "AGENT-HERDER.service").rows).toEqual([multiline]);
    expect(filterLogs({ rows: [multiline], lines: [] }, "retry scheduled").rows).toEqual([multiline]);
    expect(filterLogs({ rows: null, lines: ["One", "TWO"] }, "two").lines).toEqual(["TWO"]);
  });
  it("formats time without changing its timezone and handles missing values", () => {
    expect(formatLogTime(row.time)).toBe("12:34:56");
    expect(formatLogTime("2026-12-13 03:04:05.123+03:00")).toBe("03:04:05");
    expect(formatLogTime("")).toBe("—");
  });
  it("maps only known levels to CSS classes", () => {
    for (const level of ["error", "warn", "info", "debug"]) expect(levelClass(level)).toBe(`log-level log-level-${level}`);
    expect(levelClass("other")).toBe("log-level");
  });
});
