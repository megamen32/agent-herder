import { describe, expect, it, vi } from "vitest";
import type { NativeTranscriptEvent } from "../src/web-ui/fleet/RemoteSessionView.js";
import { fallbackSessionAttribution, fetchIntegratorTranscriptPage, firstEventIndexForTurn, integratorEventDisplay, TranscriptRequestOwner, transcriptForAddress, type TranscriptView } from "../src/web-ui/fleet/RemoteSessionView.js";

const address = { hostId: "roomhacker-server-100", harness: "codex", nativeSessionId: "thread/1" } as const;

describe("RemoteSessionView native transcript integration", () => {
  it("keeps native user-role authors unknown instead of labeling them as the current viewer", () => {
    const event: NativeTranscriptEvent = {
      sequence: 0, eventId: "native-user-1", kind: "message",
      author: { kind: "unknown", sourceRole: "user" }, text: "Please inspect this task",
    };
    expect(integratorEventDisplay(event)).toMatchObject({
      attribution: "Пользователь",
      visualRole: "user",
      message: { id: "native-user-1", role: "user", text: "Please inspect this task" },
    });
    expect(fallbackSessionAttribution("user")).toBe("Неизвестный автор · user");
    expect(fallbackSessionAttribution("tool")).toBe("Инструмент");
    expect(fallbackSessionAttribution("system")).toBe("Система");
  });

  it("renders an image-only user entry from a Codex rollout page", () => {
    const url = "data:image/png;base64,YQ==";
    const event = { kind: "message", author: { kind: "unknown", sourceRole: "user" }, eventId: "image",
      payload: { content: [{ type: "input_image", image_url: url }] } } as const;
    expect(integratorEventDisplay(event).message.parts).toEqual([{ type: "image", imageUrl: url, fileName: "Изображение" }]);
  });

  it("retains native tool name, call identity and payload for display", () => {
    const event: NativeTranscriptEvent = {
      sequence: 1, eventId: "call-event", kind: "tool_call",
      author: { kind: "assistant", sourceRole: "assistant" }, toolName: "read_file",
      toolCallId: "call-7", payload: { path: "README.md" },
    };
    expect(integratorEventDisplay(event)).toMatchObject({
      attribution: "Вызов инструмента · read_file",
      message: { role: "assistant", parts: [{ type: "tool_call", name: "read_file", input: { callId: "call-7", arguments: { path: "README.md" } } }] },
    });
  });

  it("fetches a bounded continuation from the exact host-local transcript route and checks its scope", async () => {
    const fetcher = vi.fn(async () => new Response(JSON.stringify({
      session: { id: address.nativeSessionId, harness: address.harness, status: "running", lastActivity: "2026-10-20T20:00:00Z" },
      transcript: { scope: address, events: [], totalEvents: 1, nextCursor: null, complete: true, source: "native-complete-export" },
      steerEndpoint: "/api/sessions/codex/thread%2F1/message",
    }), { status: 200, headers: { "content-type": "application/json" } }));
    const page = await fetchIntegratorTranscriptPage({ address, expectedHostId: address.hostId, cursor: "cursor /next", fetcher: fetcher as unknown as typeof fetch });
    expect(fetcher).toHaveBeenCalledWith(
      "/api/sessions/codex/thread%2F1/transcript?limit=50&cursor=cursor+%2Fnext",
      { credentials: "same-origin", cache: "no-store" },
    );
    expect(page.transcript.scope).toEqual(address);
  });

  it.each([false, true])("opens the Codex chat tail and forwards its opaque older cursor (remote=%s)", async remote => {
    const fetcher = vi.fn(async (path: RequestInfo | URL) => {
      const older = new URL(String(path), "http://herder.test").searchParams.has("cursor");
      return new Response(JSON.stringify({
        session: { id: address.nativeSessionId, harness: "codex" },
        transcript: {
          scope: address, order: "latest", source: "codex-app-server",
          items: (older ? [100] : [102, 101]).map(id => ({
            turnId: "turn", item: { id: String(id), type: "agentMessage", text: String(id) },
          })),
          nextCursor: older ? null : "older /+", complete: older,
        },
      }));
    });
    const page = await fetchIntegratorTranscriptPage({ address, expectedHostId: address.hostId, latest: true, remote, fetcher });
    const url = new URL(String(fetcher.mock.calls[0]?.[0]), "http://herder.test");
    expect(url.pathname).toBe(remote ? "/api/fleet/control" : "/api/sessions/codex/thread%2F1/transcript");
    expect(url.searchParams.get("limit")).toBe("100");
    if (remote) expect(Object.fromEntries(url.searchParams)).toMatchObject({hostId: address.hostId, sessionId: address.nativeSessionId, operation: "transcript"});
    else expect(url.searchParams.get("order")).toBe("latest");
    expect(page.transcript.events.map(e => integratorEventDisplay(e).message.text)).toEqual(["101", "102"]);
    await fetchIntegratorTranscriptPage({address, expectedHostId: address.hostId, latest: true, remote, cursor: page.transcript.nextCursor!, fetcher});
    expect(new URL(String(fetcher.mock.calls[1]?.[0]), "http://herder.test").searchParams.get("cursor")).toBe("older /+");
  });

  it.each([true, false])("retries a busy Codex transcript without showing its code (recovers=%s)", async recovers => {
    const busy = () => Response.json({ error: "node_busy" }, { status: 409 });
    const fetcher = vi.fn<typeof fetch>(async () => busy()).mockImplementationOnce(async () => busy());
    if (recovers) fetcher.mockImplementationOnce(async () => Response.json({
      session: { id: address.nativeSessionId, harness: address.harness },
      transcript: { scope: address, order: "latest", source: "codex-rollout", events: [], nextCursor: null, complete: true },
    }));
    const wait = vi.fn(async (_ms: number) => {});
    const result = fetchIntegratorTranscriptPage({ address, expectedHostId: address.hostId, latest: true, fetcher, wait });
    if (recovers) await expect(result).resolves.toMatchObject({ transcript: { scope: address } });
    else await expect(result).rejects.toThrow(/^Сервер занят\. Попробуйте обновить историю\.$/);
    const delays = recovers ? [500] : [500, 1000, 2000];
    expect(wait.mock.calls.flat()).toEqual(delays);
    expect(fetcher.mock.calls.map(([path]) => path)).toEqual(
      Array(delays.length + 1).fill("/api/sessions/codex/thread%2F1/transcript?limit=100&order=latest"),
    );
  });

  it("renders transcript state only for the exact captured host, harness and session", () => {
    const transcript: TranscriptView = {
      scope: address, events: [], totalEvents: 0, nextCursor: null, complete: true, source: "native-complete-export",
    };
    expect(transcriptForAddress(transcript, address)).toBe(transcript);
    expect(transcriptForAddress(transcript, { ...address, hostId: "other-host" })).toBeUndefined();
    expect(transcriptForAddress(transcript, { ...address, harness: "opencode" })).toBeUndefined();
    expect(transcriptForAddress(transcript, { ...address, nativeSessionId: "thread/2" })).toBeUndefined();
  });

  it("locates only an exact turn and never falls back to another event", () => {
    const events: NativeTranscriptEvent[] = [
      {sequence:0,eventId:"e1",kind:"message",author:{kind:"unknown",sourceRole:"user"},turnId:"turn-a"},
      {sequence:1,eventId:"e2",kind:"message",author:{kind:"assistant"},turnId:"turn-b"},
    ];
    expect(firstEventIndexForTurn(events,"turn-b")).toBe(1);
    expect(firstEventIndexForTurn(events,"turn-missing")).toBeUndefined();
    expect(firstEventIndexForTurn(events,undefined)).toBeUndefined();
  });

  it("ignores delayed session A completion without releasing session B's request owner", async () => {
    let resolveA!: (value: string) => void;
    let resolveB!: (value: string) => void;
    const pageA = new Promise<string>(resolve => { resolveA = resolve; });
    const pageB = new Promise<string>(resolve => { resolveB = resolve; });
    const owner = new TranscriptRequestOwner("A");
    const tokenA = owner.begin("A")!;
    let displayed = "";

    owner.setSession("B");
    const tokenB = owner.begin("B")!;
    expect(owner.begin("B")).toBeNull();

    const finishA = async () => {
      const value = await pageA;
      if (owner.isCurrent(tokenA)) displayed = value;
      owner.finish(tokenA);
    };
    const finishB = async () => {
      const value = await pageB;
      if (owner.isCurrent(tokenB)) displayed = value;
      owner.finish(tokenB);
    };
    const pendingA = finishA();
    const pendingB = finishB();
    resolveA("session-A-events");
    await pendingA;
    expect(displayed).toBe("");
    expect(owner.isCurrent(tokenB)).toBe(true);
    expect(owner.begin("B")).toBeNull();

    resolveB("session-B-events");
    await pendingB;
    expect(displayed).toBe("session-B-events");
    expect(owner.begin("B")).not.toBeNull();
  });

  it("does not let a late A page overwrite B after B has already completed", async () => {
    let resolveA!: (value: string) => void;
    let resolveB!: (value: string) => void;
    const pageA = new Promise<string>(resolve => { resolveA = resolve; });
    const pageB = new Promise<string>(resolve => { resolveB = resolve; });
    const owner = new TranscriptRequestOwner("A");
    const tokenA = owner.begin("A")!;
    let displayed = "";
    const finish = async (promise: Promise<string>, token: ReturnType<TranscriptRequestOwner["begin"]>, ) => {
      if (!token) return;
      const value = await promise;
      if (owner.isCurrent(token)) displayed = value;
      owner.finish(token);
    };
    const pendingA = finish(pageA, tokenA);
    owner.setSession("B");
    const tokenB = owner.begin("B")!;
    const pendingB = finish(pageB, tokenB);

    resolveB("session-B-events");
    await pendingB;
    expect(displayed).toBe("session-B-events");
    resolveA("session-A-events");
    await pendingA;
    expect(displayed).toBe("session-B-events");
  });

  it("keeps a valid page update relevant after finish, but invalidates queued updates on a newer request", () => {
    const owner = new TranscriptRequestOwner("A");
    const tokenA = owner.begin("A")!;
    let queuedA: ((current: string) => string) | undefined;
    if (owner.isCurrent(tokenA)) queuedA = current => owner.isCurrent(tokenA) ? "page-A" : current;
    expect(owner.finish(tokenA)).toBe(true);

    // React may invoke the state updater after the async request's finally ran.
    let displayed = queuedA!("");
    expect(displayed).toBe("page-A");

    const tokenB = owner.begin("A")!;
    let queuedB: ((current: string) => string) | undefined;
    if (owner.isCurrent(tokenB)) queuedB = current => owner.isCurrent(tokenB) ? "page-B" : current;
    expect(owner.finish(tokenB)).toBe(true);
    const tokenC = owner.begin("A")!;

    displayed = queuedB!(displayed);
    expect(displayed).toBe("page-A");
    expect(owner.isCurrent(tokenC)).toBe(true);
  });
});
