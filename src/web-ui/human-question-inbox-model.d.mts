export type HumanQuestion = {
  id: string;
  source: "workflow" | "human_request" | "codex" | "claude";
  kind: "user" | "secret";
  status: "pending";
  question?: string;
  read_only: boolean;
  run_id?: string;
  question_id?: string;
  options?: string[];
  fields?: (CodexField | ClaudeField)[];
  session?: {hostId: string; harness: string; nativeSessionId: string};
};
export function pendingQuestions(rows: unknown): HumanQuestion[];
export function questionText(q: HumanQuestion): string;
export function questionAnswer(q: HumanQuestion, text: string): {run_id:string;question_id:string;text:string} | null;
export type CodexField={id:string;question:string;options:string[];allow_free_text:boolean};
export function codexFields(q:HumanQuestion):CodexField[];
export function codexQuestionAnswer(q:HumanQuestion,answers:Record<string,string>):{id:string;session:{hostId:string;harness:"codex";nativeSessionId:string};answers:Record<string,string>}|null;
export function codexResolution(result:unknown):"resolved"|"unconfirmed";

export type ClaudeField={id:string;question:string;options:string[];allow_free_text:false;multi_select:boolean};
export function claudeFields(q:HumanQuestion):ClaudeField[];
export function claudeSelection(field:ClaudeField,current:string[],option:string,checked:boolean):string[];
export function claudeQuestionAnswer(q:HumanQuestion,answers:Record<string,string[]>):{id:string;session:{hostId:string;harness:"claude";nativeSessionId:string};answers:Record<string,string[]>}|null;
export function claudeResolution(result:unknown):"resolved"|"unconfirmed";
