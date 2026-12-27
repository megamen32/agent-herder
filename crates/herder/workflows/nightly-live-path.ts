// Offline, trigger-free classification scaffold. No account/tool calls.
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

// RED scaffold: the behavior is supplied in the following change.
export function classify(_steps: readonly Observation[]): Check {
  return { kind: "ok" };
}

// Test-only adapter seam. The scaffold intentionally does not run observations yet.
export async function runRecorded(_mcp: (step: Step) => Promise<Observation>): Promise<Check> {
  return { kind: "ok" };
}
