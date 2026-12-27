// Offline, trigger-free classification of a synthetic recorded path.
// No account binding, scheduler or production calls.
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
    if (!record) return { kind: "pending", step: expected, atMs: steps.at(-1)?.atMs ?? 0 };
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
      observations.push({ step, atMs: observations.at(-1)?.atMs ?? 0, status: "unknown" });
    }
    const result = assess(observations);
    if (result.kind === "fault") return result;
  }
  return classify(observations);
}
