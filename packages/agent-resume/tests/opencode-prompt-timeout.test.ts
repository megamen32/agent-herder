import {afterEach, expect, it, vi} from "vitest";
import {OpenCodeClient} from "../src/harness/opencode/client.js";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("interrupts a native session when a prompt request is cancelled before admission", async () => {
  vi.useFakeTimers();
  const calls: string[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push(url);
    if (url.endsWith("/interrupt?resume=false")) return Response.json({interrupted: true});
    if (!url.endsWith("/prompt")) return new Response("unexpected", {status: 404});
    return await new Promise<Response>((_, reject) => {
      init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), {once: true});
    });
  }));

  const client = new OpenCodeClient({baseUrl: "http://opencode.test", protocol: "v2"});
  const resultPromise = client.send("ses_stuck", {message: "continue", delivery: "steer"});
  await vi.advanceTimersByTimeAsync(15_000);

  await expect(resultPromise).resolves.toMatchObject({
    ok: false,
    admissionUnknown: true,
    error: "OpenCode prompt timed out; native session was interrupted for reconciliation",
  });
  expect(calls).toEqual([
    "http://opencode.test/api/session/ses_stuck/prompt",
    "http://opencode.test/api/session/ses_stuck/interrupt?resume=false",
  ]);
});
