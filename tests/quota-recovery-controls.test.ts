import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  LatestQuotaStatusRequest,
  quotaRecoveryMode,
  quotaRecoveryModeFlags,
  quotaWaitStateLabel,
  quotaWaitStatusPath,
  readQuotaWaitStatus,
  statusLine,
  readWaitForQuota,
  writeWaitForQuota,
  type QuotaRecoverySession,
} from "../src/web-ui/quota-recovery-controls.js";

const session: QuotaRecoverySession = { harness: "opencode", id: "native:session id", cwd: "/workspace with spaces" };

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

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

  it("keeps exact session identity in the status query and returns only reported fields", async () => {
    const fetch = vi.fn(async () => jsonResponse({ wait: {
      state: "waiting", reason: "Сброс квоты ожидается", resetAt: "2026-10-21T02:00:00.000Z",
      currentModel: "omniroute/test-provider/current", selectedModel: "omniroute/test-provider/next",
      unrelated: "must not be surfaced",
    } }));
    vi.stubGlobal("fetch", fetch);

    const path = quotaWaitStatusPath(session);
    const url = new URL(path, "http://local.test");
    expect(url.pathname).toBe("/api/quota-recovery/waits");
    expect(Object.fromEntries(url.searchParams)).toEqual({ harness: session.harness, sessionId: session.id, cwd: session.cwd });
    await expect(readQuotaWaitStatus(session)).resolves.toEqual({ kind: "reported", partial: false, wait: {
      state: "waiting",
      reason: "Сброс квоты ожидается",
      resetAt: "2026-10-21T02:00:00.000Z",
      currentModel: "omniroute/test-provider/current",
      selectedModel: "omniroute/test-provider/next",
    } });
  });


  it("renders the actual not_ported response as unavailable, not an empty wait", async () => {
    const fetch = vi.fn(async () => jsonResponse({ available: false, reason: "not_ported", wait: null, waits: [] }));
    vi.stubGlobal("fetch", fetch);
    const status = await readQuotaWaitStatus(session);
    const view = renderToStaticMarkup(statusLine(status));
    expect(view).toContain("Состояние ожидания недоступно");
    expect(view).not.toContain("Нет ожидающего восстановления");
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetch.mock.calls[0]?.[1]).toMatchObject({ cache: "no-store" });
  });

  it.each([
    { waits: [] },
    { available: true, waits: [], complete: false },
    { available: true, waits: [], partial: true },
    { available: true, wait: null },
    { available: true, waits: "invalid" },
    { available: true, reason: "not_ported", waits: [] },
    { available: true, waits: [], state: 7 },
    { available: true, waits: [], wait: null, state: {} },
    { available: true, waits: [], state: "waiting" },
    { available: true, waits: [], state: "" },
    { available: true, waits: [{ state: "waiting" }], state: "accepted" },
    { available: true, waits: [null], state: "waiting" },
    { available: true, wait: { state: "waiting" }, state: false },
    {},
  ])("incomplete or malformed evidence never renders confirmed empty (%j)", async body => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse(body)));
    const status = await readQuotaWaitStatus(session);
    const view = renderToStaticMarkup(statusLine(status));
    expect(view).toContain("Состояние ожидания не подтверждено");
    expect(view).not.toContain("Нет ожидающего восстановления");
  });

  it("still renders a valid flat legacy positive wait", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ state: "waiting", reason: "Legacy fixture" })));
    const markup = renderToStaticMarkup(statusLine(await readQuotaWaitStatus(session)));
    expect(markup).toContain("Ожидает проверки квоты");
    expect(markup).toContain("Legacy fixture");
    expect(markup).not.toContain("Нет ожидающего восстановления");
  });

  it("renders confirmed empty only for available true and an explicit empty list", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ available: true, wait: null, waits: [] })));
    expect(renderToStaticMarkup(statusLine(await readQuotaWaitStatus(session)))).toContain("Нет ожидающего восстановления");
  });
  it("renders loading and partial positive evidence without claiming an empty wait", async () => {
    const loading = renderToStaticMarkup(statusLine({ kind: "loading" }));
    expect(loading).toContain("Загружаем состояние ожидания");
    expect(loading).not.toContain("Нет ожидающего восстановления");
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ available: true, partial: true, waits: [] })));
    const partialEmpty = renderToStaticMarkup(statusLine(await readQuotaWaitStatus(session)));
    expect(partialEmpty).toContain("Состояние ожидания не подтверждено");
    expect(partialEmpty).toContain("Получены неполные сведения");
    expect(partialEmpty).not.toContain("Нет ожидающего восстановления");
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ available: true, partial: true, waits: [{ state: "waiting", reason: "Synthetic evidence" }] })));
    const markup = renderToStaticMarkup(statusLine(await readQuotaWaitStatus(session)));
    expect(markup).toContain("Ожидает проверки квоты");
    expect(markup).toContain("Получены неполные сведения");
    expect(markup).not.toContain("Нет ожидающего восстановления");
  });

  it.each([
    { available: true, waits: [null] },
    { available: true, waits: [{ state: "" }] },
    { available: true, waits: [{ state: "waiting" }, { state: "accepted" }] },
    { available: true, wait: { state: "waiting" }, waits: [] },
    { available: true, wait: { state: "waiting" }, waits: [{ state: "accepted" }] },
    { available: "true", waits: [] },
    null,
  ])("inconsistent evidence is unknown (%j)", async body => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse(body)));
    await expect(readQuotaWaitStatus(session)).resolves.toEqual({ kind: "unknown" });
  });

  it("returns empty only for an explicit available empty queue response", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ available: true, waits: [] })));
    await expect(readQuotaWaitStatus(session)).resolves.toEqual({ kind: "empty" });
  });

  it("aborts session A and ignores its late response after switching to session B", async () => {
    const sessionA = { ...session, id: "session-a" };
    const sessionB = { ...session, id: "session-b" };
    const delayedA = deferred<Response>();
    let signalA: AbortSignal | undefined;
    const fetch = vi.fn((path: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(path), "http://local.test");
      if (url.searchParams.get("sessionId") === sessionA.id) {
        signalA = init?.signal ?? undefined;
        // Deliberately resolve despite abort to model a transport that settles late.
        return delayedA.promise;
      }
      return Promise.resolve(jsonResponse({ wait: { state: "accepted" } }));
    });
    vi.stubGlobal("fetch", fetch);

    const gate = new LatestQuotaStatusRequest();
    let visibleState: string | undefined;
    const load = async (selected: QuotaRecoverySession) => {
      const request = gate.begin();
      const status = await readQuotaWaitStatus(selected, request.signal);
      if (request.isCurrent()) visibleState = status.kind === "reported" ? status.wait.state : status.kind;
    };

    const requestA = load(sessionA);
    const requestB = load(sessionB);
    await requestB;
    expect(signalA?.aborted).toBe(true);
    delayedA.resolve(jsonResponse({ wait: { state: "held" } }));
    await requestA;

    expect(visibleState).toBe("accepted");
  });

  it("shows user-facing Russian labels for all terminal dispatch states", () => {
    expect(quotaWaitStateLabel("dispatching")).toBe("Продолжение отправляется");
    expect(quotaWaitStateLabel("accepted")).toBe("Продолжение принято агентом");
    expect(quotaWaitStateLabel("exhausted")).toBe("Запасные модели исчерпаны");
    expect(quotaWaitStateLabel("constructor")).toBeUndefined();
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

it("preserves the scheduled next attempt separately from the provider reset hint", async () => {
 vi.stubGlobal("fetch",vi.fn(async()=>jsonResponse({wait:{state:"waiting",resetAt:"2026-10-24T18:00:00Z",nextAttemptAt:"2026-10-23T01:00:00Z",reason:"Доступность квоты не подтверждена"}})));
 await expect(readQuotaWaitStatus(session)).resolves.toMatchObject({kind:"reported",wait:{resetAt:"2026-10-24T18:00:00Z",nextAttemptAt:"2026-10-23T01:00:00Z"}});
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
