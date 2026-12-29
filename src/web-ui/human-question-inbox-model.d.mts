export type HumanQuestion = {
  id: string;
  source: "workflow" | "human_request" | "codex" | "claude" | "opencode" | "goal" | "chatgpt_dot";
  /** A Dot's picker: the Dot page to answer on. */
  url?: string;
  title?: string;
  kind: "user" | "secret";
  status: "pending";
  question?: string;
  read_only: boolean;
  run_id?: string;
  question_id?: string;
  options?: string[];
  fields?: (CodexField | ClaudeField | CommonField)[];

  session?: {hostId: string; harness: string; nativeSessionId: string};
};
export type CommonField={id:string;question:string;description?:string;options:{label:string;description?:string}[];multi:boolean;allow_free_text:boolean;required?:boolean;when?:{key:string;op:"eq"|"neq";value:string}[]};
export function commonFields(q:HumanQuestion):CommonField[];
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
