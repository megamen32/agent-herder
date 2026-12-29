export type HumanQuestion = {
  id: string;
  source: "workflow" | "human_request";
  kind: "user" | "secret";
  status: "pending";
  question?: string;
  read_only: boolean;
  run_id?: string;
  question_id?: string;
  options?: string[];
  session?: {hostId: string; harness: string; nativeSessionId: string};
};
export function pendingQuestions(rows: unknown): HumanQuestion[];
export function questionText(q: HumanQuestion): string;
export function questionAnswer(q: HumanQuestion, text: string): {run_id:string;question_id:string;text:string} | null;
