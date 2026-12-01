import { expect, it, vi } from "vitest";
import { createCatalogCache } from "../src/model-catalog/cache.js";

it("coalesces concurrent reads, expires at TTL, refreshes explicitly and replaces the earlier catalog", async () => {
  let now = 10;
  const adapter = { type: "test", listModels: vi.fn(async () => [String(now)]) };
  const read = createCatalogCache(() => now, 60);
  const first = read(adapter);
  expect(read(adapter)).toBe(first);
  expect(await first).toMatchObject({ observedAtMs: 10, models: [{id:"10"}] });
  now = 69;
  expect(await read(adapter)).toBe(await first);
  now = 70;
  expect((await read(adapter)).models).toEqual([{id:"70"}]);
  now++;
  expect((await read(adapter, true)).models).toEqual([{id:"71"}]);
  expect(adapter.listModels).toHaveBeenCalledTimes(3);
});

it("aborts a hung harness and preserves independent config and failure results", async () => {
  vi.useFakeTimers();
  try {
    const read = createCatalogCache(() => 12, 60, 25);
    let signal: AbortSignal | undefined;
    const slow = read({type:"hung", readModelCatalog: s => { signal = s; return new Promise(() => {}); }});
    expect(await read({type:"ready", readModelCatalog: async () => ({source:"config", models:[{id:"chosen"}]})}))
      .toMatchObject({source:"config", observedAtMs:12});
    expect(await read({type:"failed", listModels: async () => {throw new Error("private stderr");}}))
      .toMatchObject({source:"unavailable", models:[], error:"No current model catalog available"});
    await vi.advanceTimersByTimeAsync(25);
    expect(await slow).toMatchObject({source:"unavailable", models:[], error:"Model catalog timed out"});
    expect(signal?.aborted).toBe(true);
  } finally { vi.useRealTimers(); }
});
