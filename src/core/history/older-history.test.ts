import { describe, expect, it } from "vitest";
import { historyPageRange, prependHistory, shouldLoadOlder } from "./older-history.js";

describe("loading older history", () => {
  it.each([
    [0, "opaque", false, true],
    [64, "opaque", false, true],
    [65, "opaque", false, false],
    [0, null, false, false],
    [0, "opaque", true, false],
    [0, "  ", false, false],
    [0, 42, false, false],
    [0, "bad\nvalue", false, false],
    [0, "x".repeat(4097), false, false],
  ] as const)("applies the scroll threshold, cursor and in-flight guard (case %#)", (top, cursor, loading, expected) => {
    expect(shouldLoadOlder(top, cursor, loading)).toBe(expected);
  });

  it.each([
    [0, undefined, 0, 0, false],
    [201, undefined, 101, 201, true],
    [201, 101, 1, 101, true],
    [201, 1, 0, 1, false],
    [100, undefined, 0, 100, false],
  ] as const)("reads a chronological slice before the exclusive boundary", (total, boundary, start, end, hasMore) => {
    expect(historyPageRange(total, 100, boundary, true)).toEqual({start, end, next: start, hasMore});
  });

  it.each([
    [[], ["b", "c"]],
    [["a", "b", "a"], ["a", "b", "c"]],
  ])("prepends a page once", (incoming, expected) => {
    const events = (ids: string[]) => ids.map(eventId => ({eventId}));
    expect(prependHistory(events(["b", "c"]), events(incoming))).toEqual(events(expected));
  });
});
