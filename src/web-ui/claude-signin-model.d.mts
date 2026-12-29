/** Types for claude-signin-model.mjs (what the «Вход в Claude» card shows). */
export type Standing =
  | { state: "signed_in"; until: number | null }
  | { state: "needs_sign_in"; ended_by_time: boolean };

export type Outcome = "signed_in" | "wrong_code" | "timed_out" | "failed" | "cancelled";

export type Attempt =
  | { phase: "starting" }
  | { phase: "waiting_for_code"; link: string }
  | { phase: "checking" }
  | { phase: "done"; outcome: Outcome };

export type SigninProfile = { id: string; standing: Standing; attempt: Attempt | null };

export type Tone = "ok" | "wait" | "bad";

export type AttemptView =
  | { step: "idle" }
  | { step: "starting"; text: string }
  | { step: "code"; link: string }
  | { step: "checking"; text: string }
  | { step: "result"; tone: Tone; text: string };

export function profileName(id: string): string;
export function standingView(standing: Standing, now: number): { tone: Tone; text: string };
export function attemptView(attempt: Attempt | null): AttemptView;
export function canStart(attempt: Attempt | null): boolean;
export function pollDelay(profiles: SigninProfile[]): number;
