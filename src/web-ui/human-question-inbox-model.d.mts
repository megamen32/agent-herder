export type HumanQuestion = {
  sessionLink?: import("./session-link.js").SessionLinkData;
  id: string;
  source: "workflow" | "human_request" | "codex" | "claude" | "opencode" | "goal" | "chatgpt_dot";
  /** A Dot's picker or a claude.ai chat: the page to answer on. */
  url?: string;
  title?: string;
  kind: "user" | "secret";
  status: "pending";
  question?: string;
  read_only: boolean;
  asked_at?: string;
  fields?: CommonField[];
  session?: {hostId: string; harness: string; nativeSessionId: string};
};
export type CommonField={id:string;question:string;description?:string;options:{label:string;description?:string}[];multi:boolean;allow_free_text:boolean;required?:boolean;when?:{key:string;op:"eq"|"neq";value:string}[]|null};
export function commonFields(q:HumanQuestion):CommonField[];
export function oneTapField(q:HumanQuestion):CommonField|null;
export function claudeWebLink(q:HumanQuestion):string|undefined;
export function pendingQuestions(rows: unknown): HumanQuestion[];
export function questionText(q: HumanQuestion): string;
export type Outcome = {done: boolean; text: string};
export function questionsOfSession(rows: HumanQuestion[], target: {hostId: string; harness: string; sessionId: string}): HumanQuestion[];
export function outcome(status: string): Outcome;
export function folded(q: HumanQuestion, answers: Record<string, string[]>, result: Outcome): {title: string; text: string};
export function silentSources(failed: unknown): string;
