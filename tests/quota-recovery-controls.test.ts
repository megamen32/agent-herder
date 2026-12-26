import { afterEach, describe, expect, it, vi } from "vitest";
import {
  quotaRecoveryMode,
  quotaRecoveryModeFlags,
  readWaitForQuota,
  writeWaitForQuota,
  type QuotaRecoverySession,
} from "../src/web-ui/quota-recovery-controls.js";

const session: QuotaRecoverySession = { harness: "opencode", id: "native:session id", cwd: "/workspace with spaces" };

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

afterEach(() => vi.unstubAllGlobals());

describe("quota recovery controls API client", () => {
  it("reads the independently inherited exact-session setting", async () => {
    const fetch = vi.fn(async () => jsonResponse({ waitForQuota: true, waitForQuotaSource: "harness", waitForQuotaOverride: null }));
    vi.stubGlobal("fetch", fetch);

    await expect(readWaitForQuota({ kind: "session", session })).resolves.toEqual({
      waitForQuota: true,
      waitForQuotaSource: "harness",
      waitForQuotaOverride: null,
    });
    const [path, init] = fetch.mock.calls[0]!;
    const url = new URL(String(path), "http://local.test");
    expect(url.pathname).toBe("/api/session-autostart/sessions/opencode/native%3Asession%20id");
    expect(url.searchParams.get("cwd")).toBe(session.cwd);
    expect(init).toMatchObject({ cache: "no-store" });
  });

  it("writes null only to clear the selected session override", async () => {
    const fetch = vi.fn(async () => jsonResponse({ waitForQuota: false, waitForQuotaSource: "global", waitForQuotaOverride: null }));
    vi.stubGlobal("fetch", fetch);

    await writeWaitForQuota({ kind: "session", session }, null);
    const [path, init] = fetch.mock.calls[0]!;
    expect(String(path)).toContain("/api/session-autostart/sessions/opencode/");
    expect(JSON.parse(String(init?.body))).toEqual({ waitForQuota: null, cwd: session.cwd });
  });

  it("rejects incomplete effective settings rather than defaulting to enabled or disabled", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ waitForQuota: true })));
    await expect(readWaitForQuota({ kind: "global" })).rejects.toThrow("Invalid waitForQuota settings response");
  });
});

it("keeps fallback authorization independent of a retained priority list and general autopilot", () => {
 expect(quotaRecoveryMode(false,false)).toBe("off");
 expect(quotaRecoveryMode(true,false)).toBe("wait");
 expect(quotaRecoveryMode(false,true)).toBe("fallback");
 expect(quotaRecoveryMode(true,true)).toBe("fallback-then-wait");
 expect(quotaRecoveryModeFlags("off")).toEqual({waitForQuota:false,fallbackForQuota:false});
});
it("writes both explicit mode flags without erasing unrelated options", async () => {
 const fetch=vi.fn(async()=>jsonResponse({waitForQuota:true,waitForQuotaSource:"session",fallbackForQuota:false,fallbackForQuotaSource:"session"}));
 vi.stubGlobal("fetch",fetch);
 const result=await writeWaitForQuota({kind:"session",session},true,false);
 expect(JSON.parse(String(fetch.mock.calls[0]![1]?.body))).toEqual({waitForQuota:true,fallbackForQuota:false,cwd:session.cwd});
 expect(result).toMatchObject({waitForQuota:true,fallbackForQuota:false});
});

it("shows a fresh scoped scanner observation independently of loaded history length", async () => {
  const { quotaStopText } = await import("../src/web-ui/quota-recovery-controls.js");
  const proof = {state:"waiting_for_quota", observedAtMs:1000};
  const older = new Date(999).toISOString(), newer = new Date(1001).toISOString();
  const label = "Лимит исчерпан. Автопродолжение ждёт обновления лимита.";
  for (const [value, timestamps, now, pending, expected] of [
    [proof,[older],1001,false,label],
    [proof,[],1001,false,label],
    [proof,[undefined,"unknown",older],1001,false,label],
    [proof,[older,newer],1001,false,undefined],
    [proof,[older],121000,false,undefined],
    [proof,[older],999,false,undefined],
    [proof,[older],1001,true,undefined],
    [{...proof,observedAtMs:"1000"}, [older],1001,false,undefined],
    [{...proof,state:"unknown"},[older],1001,false,undefined],
    [undefined,[older],1001,false,undefined],
  ] as const) expect(quotaStopText(value,timestamps,now,pending,false,"idle")).toBe(expected);
  for (const held of [true, undefined, null, "false", 0]) expect(quotaStopText(proof,[older],1001,false,held,"idle")).toBeUndefined();
  expect(quotaStopText(proof,[older],1001,false,false,"error")).toBe(label);
  expect(quotaStopText(proof,[older],1001,false,false,"running")).toBeUndefined();
  expect(quotaStopText(proof,[older],1001,false,false,undefined)).toBeUndefined();
});
