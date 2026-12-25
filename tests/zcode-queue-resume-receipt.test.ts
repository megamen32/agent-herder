import { createServer, type IncomingMessage } from "node:http";
import { describe, expect, it } from "vitest";
import { attemptQueueProcessingResume, queueProcessingIntentStorageKey, type QueueProcessingState } from "../src/web-ui/composer-controls.js";
import { decodeQueueResumeJob, decodeQueueResumeSubmission, readSessionQueueProcessing, submitSessionQueueProcessing } from "../src/web-ui/fleet/RemoteSessionView.js";

const target = { hostId: "fixture-host", harness: "zcode", sessionId: "fixture-session" };
const native = (revision: number, autoDrain: boolean) => ({ autoDrain, baseRevision: revision, pendingCount: 2, oldestQueueItemId: "oldest", nativeState: "completedSuccess", loaded: true, capability: "setAutoDrain" });
const initial: QueueProcessingState = { ...target, scope: "session", loaded: true, canResume: true, capability: "setAutoDrain", revision: 7, autoDrain: false, pendingCount: 2 };
const path = "/api/sessions/zcode/fixture-session/queue-processing?hostId=fixture-host";
const accepted = { target, inputId: "resume-once", state: "accepted", outcome: "accepted", nativeState: native(8, true), nonRetryable: true };
function storage() {
  const map = new Map<string,string>();
  return { getItem: (key: string) => map.get(key) ?? null, setItem: (key: string, value: string) => { map.set(key, value); }, removeItem: (key: string) => { map.delete(key); } };
}

type Reply = { status: number; body: unknown };
type Call = { method: string; path: string; body?: unknown };
/** Real loopback HTTP; the fixture emits the same response contract as the actual Rust route test. */
async function fixture(postReply: Reply, run: (fetcher: typeof fetch, calls: Call[]) => Promise<void>, jobReply?: Reply) {
  const calls: Call[] = [];
  const server = createServer(async (req: IncomingMessage, res) => {
    const chunks: Buffer[] = [];
    for await (const chunk of req) chunks.push(Buffer.from(chunk));
    const call: Call = { method: req.method ?? "", path: req.url ?? "" };
    if (chunks.length) call.body = JSON.parse(Buffer.concat(chunks).toString());
    calls.push(call);
    const reply = call.method === "POST" ? postReply : call.path.startsWith("/api/jobs/") ? jobReply ?? { status: 404, body: {} } : { status: 200, body: { target, state: native(7, false), canResume: true, humanStopHeld: false } };
    res.writeHead(reply.status, { "content-type": "application/json" }).end(JSON.stringify(reply.body));
  });
  await new Promise<void>((resolve, reject) => { server.once("error", reject); server.listen(0, "127.0.0.1", resolve); });
  const address = server.address();
  if (!address || typeof address === "string") throw Error("fixture listener missing");
  const fetcher: typeof fetch = (input, init) => fetch(new URL(String(input), `http://127.0.0.1:${address.port}`), init);
  try { await run(fetcher, calls); }
  finally { server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve())); }
}

function attempt(fetcher: typeof fetch, saved = storage(), inputId = "resume-once") {
  return attemptQueueProcessingResume({ target, displayedState: initial, storage: saved, makeInputId: () => inputId,
    readState: t => readSessionQueueProcessing(t, fetcher), resume: (t, request) => submitSessionQueueProcessing(t, request, { fetcher, pause: async () => {}, maxWaitMs: 1000 }) });
}

describe("pure queue receipt decisions", () => {
  const request = { inputId: "resume-once", expectedRevision: 7 };
  it("does not infer an accepted command or a job from mismatched or ambiguous evidence", () => {
    for (const [status, value] of [[200, { ...accepted, outcome: "not-submitted" }], [200, { ...accepted, job: { id: "unexpected" } }], [202, accepted], [200, { ...accepted, nativeState: { ...native(8, true), pendingCount: -1 } }], [200, { target, inputId: request.inputId, state: "not_attempted", outcome: "accepted" }]] as const) {
      expect(decodeQueueResumeSubmission(status, value, target, request)).toMatchObject({ status: "unknown" });
    }
    expect(decodeQueueResumeSubmission(200, { target, inputId: request.inputId, state: "unknown", error: {} }, target, request)).toMatchObject({ status: "unknown", reason: expect.any(String) });
    expect(decodeQueueResumeJob({ ok:true, status:"accepted", inputId:request.inputId, target:{ ...target, hostId:"other" }, state:native(8,true) }, target, request)).toMatchObject({ status:"unknown" });
    expect(decodeQueueResumeJob({ ok:false, status:"accepted", inputId:request.inputId, state:native(8,true) }, target, request)).toMatchObject({ status:"unknown" });
  });
});

describe("synchronous ZCode queue receipt", () => {
  it("accepts the exact synchronous readback with one POST, no fake job and no claimed message start", async () => {
    await fixture({ status: 200, body: accepted }, async (fetcher, calls) => {
      const saved = storage();
      const result = await attempt(fetcher, saved);
      expect(result).toMatchObject({ kind: "accepted", inputId: "resume-once", state: { ...target, revision: 8, autoDrain: true } });
      expect(result.message).toContain("Запуск сообщения пока не подтверждён");
      expect((await attempt(fetcher, saved, "never")).kind).toBe("accepted");
      expect(calls).toEqual([{ method: "GET", path }, { method: "POST", path, body: { hostId: target.hostId, inputId: "resume-once", expectedRevision: 7 } }]);
      expect(saved.getItem(queueProcessingIntentStorageKey(target))).toContain('"status":"accepted"');
    });
  });

  it("preserves a stale no-write receipt and a definite refusal without polling a job", async () => {
    for (const [body, kind] of [
      [{ target, inputId: "resume-once", state: "not_attempted", outcome: "stale-no-write", nativeState: native(8, false), nonRetryable: false }, "stale"],
      [{ target, inputId: "resume-once", state: "not_attempted", outcome: "not-submitted", nonRetryable: false }, "unsupported"],
    ] as const) {
      await fixture({ status: 200, body }, async (fetcher, calls) => {
        const saved = storage();
        expect((await attempt(fetcher, saved)).kind).toBe(kind);
        expect(saved.getItem(queueProcessingIntentStorageKey(target))).toBeNull();
        expect(calls.map(call => call.method)).toEqual(["GET", "POST"]);
      });
    }
  });

  it("locks unknown or incoherent synchronous acknowledgements without replay", async () => {
    for (const body of [
      { target, inputId: "resume-once", state: "unknown", nonRetryable: true },
      { ...accepted, target: { ...target, sessionId: "other" } },
      { ...accepted, inputId: "other" },
      { ...accepted, nativeState: native(6, true) },
      { ...accepted, nativeState: native(8, false) },
      { ...accepted, nativeState: { ...native(8, true), baseRevision: "8" } },
      { ...accepted, nativeState: undefined },
      { ...accepted, target: undefined },
    ]) {
      await fixture({ status: 200, body }, async (fetcher, calls) => {
        const saved = storage();
        expect((await attempt(fetcher, saved)).kind).toBe("unknown");
        expect((await attempt(fetcher, saved, "never")).kind).toBe("unknown");
        expect(calls.map(call => call.method)).toEqual(["GET", "POST"]);
        expect(saved.getItem(queueProcessingIntentStorageKey(target))).toContain('"status":"unknown"');
      });
    }
  });

  it("never unlocks the stored input on malformed or contradictory no-write evidence", async () => {
    const refused = { target, inputId:"resume-once", state:"not_attempted", outcome:"not-submitted", nonRetryable:false };
    const queued = { target, inputId:"resume-once", state:"queued", nonRetryable:false, job:{ id:"fixture-job", state:"queued", resultRef:"herder://jobs/fixture-job" } };
    const old = { ok:false, status:"not-submitted", inputId:"resume-once", state:native(7,false), nonRetryable:false };
    const cases: { post: Reply; job?: Reply }[] = [
      { post:{ status:200, body:{ ...refused, nonRetryable:"true" } } },
      { post:{ status:200, body:{ ...refused, nonRetryable:undefined } } },
      { post:{ status:200, body:{ ...refused, status:"accepted" } } },
      { post:{ status:200, body:{ ...refused, ok:true } } },
      ...[{ ...old, nonRetryable:"true" }, { ...old, outcome:{} }, { ...old, ok:true }].map(result => ({ post:{ status:202, body:queued }, job:{ status:200, body:{ job:{ id:"fixture-job", state:"completed", result } } } })),
    ];
    for (const { post, job } of cases) {
      await fixture(post, async (fetcher, calls) => {
        const saved=storage();
        const first=await attempt(fetcher,saved),second=await attempt(fetcher,saved,"never-new-id");
        expect([first.kind,second.kind]).toEqual(["unknown","unknown"]);
        expect(calls.filter(call=>call.method==="POST").map(call=>call.body)).toEqual([{hostId:target.hostId,inputId:"resume-once",expectedRevision:7}]);
        expect(saved.getItem(queueProcessingIntentStorageKey(target))).toContain('"inputId":"resume-once"');
      },job);
    }
    // A coherent old no-write result is still usable; absent nonRetryable was documented by that route.
    for(const result of [{...old,nonRetryable:undefined},old]){
      await fixture({status:202,body:queued},async(fetcher,calls)=>{
        const saved=storage();
        expect((await attempt(fetcher,saved)).kind).toBe("unsupported");
        expect(saved.getItem(queueProcessingIntentStorageKey(target))).toBeNull();
        expect(calls.filter(call=>call.method==="POST")).toHaveLength(1);
      },{status:200,body:{job:{id:"fixture-job",state:"completed",result}}});
    }
  });

  it("still reads a genuine legacy async job and rejects malformed accepted readback without replay", async () => {
    const queued = { target, inputId: "resume-once", state: "queued", nonRetryable: false, job: { id: "fixture-job", state: "queued", resultRef: "herder://jobs/fixture-job" } };
    for (const [state, kind] of [[native(8, true), "accepted"], [{ ...native(8, true), baseRevision: "8" }, "unknown"]] as const) {
      await fixture({ status: 202, body: queued }, async (fetcher, calls) => {
        const saved = storage();
        expect((await attempt(fetcher, saved)).kind).toBe(kind);
        expect((await attempt(fetcher, saved, "never")).kind).toBe(kind);
        expect(calls).toEqual([{ method: "GET", path }, { method: "POST", path, body: { hostId: target.hostId, inputId: "resume-once", expectedRevision: 7 } }, { method: "GET", path: "/api/jobs/fixture-job?hostId=fixture-host&harness=zcode&sessionId=fixture-session&inputId=resume-once" }]);
      }, { status: 200, body: { job: { id: "fixture-job", state: "completed", result: { ok: true, status: "accepted", inputId: "resume-once", state } } } });
    }
  });
});
