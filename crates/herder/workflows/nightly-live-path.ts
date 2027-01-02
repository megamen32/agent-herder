// Once a night walks the live path on a real ChatGPT account: new chat, answer, second message,
// answer, transcript, archive. A fault becomes one letter to the coordinator; a good night is silent.
// Save a named copy with a nightly cron and set its workflow state account. The request keys carry the date, so a second
// run of the same night cannot open a second chat. A write whose outcome is unknown is not repeated.
export type Step = "create" | "first_answer" | "second_send" | "second_answer" | "transcript" | "archive";
export type Observation = {
  step: Step;
  atMs: number;
  status: "ok" | "missing" | "refused" | "unknown";
  code?: string;
  messageId?: string;
  messageIds?: string[];
};
export type Check = { kind: "ok" } | { kind: "fault"; step: Step; code: string; atMs: number };
type Prefix = Check | { kind: "pending"; step: Step; atMs: number };

const order: readonly Step[] = ["create", "first_answer", "second_send", "second_answer", "transcript", "archive"];
const fault = (step: Step, code: string, atMs: number): Check => ({ kind: "fault", step, code, atMs });

function missingCode(step: Step): string {
  if (step === "first_answer") return "no_first_answer";
  if (step === "second_answer") return "no_second_answer";
  return "missing_step";
}

function transcriptFault(expected: readonly string[], actual: readonly string[]): string | null {
  if (new Set(expected).size !== expected.length) return "duplicate_receipt";
  const indexes = expected.map(id => actual.indexOf(id));
  if (indexes[1] < 0 || indexes[3] < 0) return "answer_lost";
  if (indexes[0] < 0 || indexes[2] < 0) return "prompt_lost";
  if (expected.some(id => actual.indexOf(id) !== actual.lastIndexOf(id))) return "duplicate_receipt";
  if (indexes.some((index, i) => i > 0 && index <= indexes[i - 1])) return "order_wrong";
  return null;
}

function assess(steps: readonly Observation[]): Prefix {
  const ids: string[] = [];
  for (let i = 0; i < order.length; i++) {
    const expected = order[i];
    const record = steps[i];
    if (!record) return { kind: "pending", step: expected, atMs: steps[steps.length - 1]?.atMs ?? 0 };
    if (record.step !== expected) return fault(expected, "record_order_wrong", record.atMs);
    if (record.status === "missing") return fault(expected, missingCode(expected), record.atMs);
    if (record.status !== "ok") {
      return fault(expected, record.code || (record.status === "unknown" ? "outcome_unknown" : "step_refused"), record.atMs);
    }
    if (i < 4) {
      if (!record.messageId) return fault(expected, missingCode(expected), record.atMs);
      ids.push(record.messageId);
    } else if (expected === "transcript") {
      const code = transcriptFault(ids, record.messageIds ?? []);
      if (code) return fault(expected, code, record.atMs);
    }
  }
  if (steps.length > order.length) {
    const extra = steps[order.length];
    return fault(extra.step, "unexpected_step", extra.atMs);
  }
  return { kind: "ok" };
}

// Pure: a cut record is never a successful completed path.
export function classify(steps: readonly Observation[]): Check {
  const checked = assess(steps);
  return checked.kind === "pending" ? fault(checked.step, "missing_step", checked.atMs) : checked;
}

// Effects are injected. The synthetic adapter emits one recorded observation per
// requested step. No retry, even when a write's outcome is unknown.
export async function runRecorded(mcp: (step: Step) => Promise<Observation>): Promise<Check> {
  const observations: Observation[] = [];
  for (const step of order) {
    try {
      observations.push(await mcp(step));
    } catch {
      observations.push({ step, atMs: observations[observations.length - 1]?.atMs ?? 0, status: "unknown" });
    }
    const result = assess(observations);
    if (result.kind === "fault") return result;
  }
  return classify(observations);
}

type Tool = (tool: string, args: Record<string, unknown>) => Promise<any>;
export type World = { call: Tool; now: () => Promise<number>; sleep: (ms: number) => Promise<unknown> };

const POLL_MS = 10_000;
const POLLS = 12;
const prompt = (word: string) => `Nightly check of agent-herder. Reply with exactly: ${word}`;

// Pure: the message id inside herder's receipt "ahap-receipt:v1:{...}".
export function receiptId(receipt: any): string | undefined {
  const raw = receipt?.native_receipt_id;
  if (receipt?.outcome !== "confirmed" || typeof raw !== "string" || !raw.includes("{")) return undefined;
  try {
    const parsed = JSON.parse(raw.slice(raw.indexOf("{")));
    return parsed.kind === "message" ? parsed.native_id : undefined;
  } catch {
    return undefined;
  }
}

// Pure: the finished answer that follows a prompt. One still being written is not an answer yet.
export function answerAfter(read: any, promptId: string | undefined): string | undefined {
  const rows: any[] = read?.page?.messages ?? [];
  const ended: string[] = read?.page?.ended_message_ids ?? [];
  const at = rows.findIndex(row => row.id === promptId);
  if (at < 0) return undefined;
  return rows.slice(at + 1).find(row => row.role === "assistant" && row.text?.trim() && ended.includes(row.id))?.id;
}

type Seen = Omit<Observation, "step" | "atMs">;
type Poll = { left: number };
type PollRead = { answer: string | undefined } | { error: string };

// Pure: what one read of the chat means while an answer is awaited. A failed read is only a fault when it was the last one.
export function afterRead(state: Poll, read: PollRead): { move: "done"; seen: Seen } | { move: "again"; next: Poll } {
  if ("answer" in read && read.answer) return { move: "done", seen: { status: "ok", messageId: read.answer } };
  if (state.left > 1) return { move: "again", next: { left: state.left - 1 } };
  return { move: "done", seen: "error" in read ? { status: "refused", code: read.error } : { status: "missing" } };
}

const codeOf = (error: unknown): string => String(error instanceof Error ? error.message : error).slice(0, 300);

export async function walk(world: World, account: string, night: string): Promise<{ check: Check; session?: string }> {
  let session: string | undefined;
  let lastPrompt: string | undefined;
  const key = (step: Step) => `nightly-live-path:${night}:${step}`;
  const read = () => world.call("session_messages", { session_ref: session, last: 10 });
  const sent = (receipt: any): Seen => {
    lastPrompt = receiptId(receipt);
    return lastPrompt ? { status: "ok", messageId: lastPrompt } : { status: "unknown", code: "send_outcome_unknown" };
  };
  const answer = async () => {
    let state: Poll = { left: POLLS };
    for (;;) {
      await world.sleep(POLL_MS);
      let seen: PollRead;
      try {
        seen = { answer: answerAfter(await read(), lastPrompt) };
      } catch (error) {
        seen = { error: codeOf(error) };
      }
      const move = afterRead(state, seen);
      if (move.move === "done") return move.seen;
      state = move.next;
    }
  };
  const steps: Record<Step, () => Promise<Seen>> = {
    create: async () => {
      const made = await world.call("session_create", {
        instance_ref: account, prompt: prompt("NIGHT-ONE"), request_key: key("create"), on_complete: "none",
      });
      session = made?.create?.session_ref;
      return session ? sent(made.prompt) : { status: "unknown", code: "create_outcome_unknown" };
    },
    first_answer: answer,
    second_send: async () => sent(await world.call("deliver_message", {
      session_ref: session, message: prompt("NIGHT-TWO"), mode: "start", request_key: key("second_send"),
    })),
    second_answer: answer,
    transcript: async () => ({ status: "ok", messageIds: ((await read())?.page?.messages ?? []).map((row: any) => row.id) }),
    archive: async () => {
      const done = await world.call("session_archive", { session_ref: session, request_key: key("archive") });
      return done?.archived === true ? { status: "ok" } : { status: "unknown", code: "archive_outcome_unknown" };
    },
  };
  const check = await runRecorded(async step => {
    let seen: Seen;
    try {
      seen = await steps[step]();
    } catch (error) {
      seen = { status: "unknown", code: codeOf(error) };
    }
    return { step, atMs: await world.now(), ...seen };
  });
  return { check, session };
}

// Pure: what the coordinator reads after a bad night.
export function letter(check: Check, account: string, night: string, session?: string): string | null {
  if (check.kind === "ok") return null;
  return `Nightly live path ${night} failed on ${account} at step ${check.step}: ${check.code}. `
    + `Chat: ${session ?? "not created"}, left open to look at. Reproduce it on the fake ChatGPT stand first.`;
}

export default async function main(args: { night?: string; account?: string } = {}) {
  const target = "mcp:shell:server-100:agent-herder";
  const account: unknown = args.account ?? await state.get("account");
  if (typeof account !== "string" || !account.trim()) {
    throw Error("Configure the test account in workflow state account, or pass args.account for a manual run");
  }
  const night = args?.night ?? `day-${Math.floor(Number(await now()) / 86_400_000)}`;
  const { check, session } = await walk({
    call: async (tool, input) => {
      const value: any = await mcp(target, tool, input);
      return typeof value === "string" ? JSON.parse(value) : value;
    },
    now: async () => Number(await now()),
    sleep: ms => sleep(ms),
  }, account, night);
  const text = letter(check, account, night, session);
  if (text) await herder("mailbox_post", {
    me: "nightly-live-path", topic: "roadmap", to: ["coordinator@agent-herder"], tag: "important",
    nonce: `nightly-live-path:${night}`, text,
  });
  return { night, session, check };
}
