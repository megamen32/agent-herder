/**
 * What the «Вход в Claude» card shows. The answer of /api/settings/claude-signin
 * comes from crates/herder/src/adapters/claude/signin; it never holds a code
 * or a token.
 */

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

const WARN_AHEAD = 3 * 86_400_000;

export const profileName = (id: string): string => id.replace(/^\./u, "");

const day = (ms: number): string =>
  new Date(ms).toLocaleString("ru-RU", { day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" });

/** The state of a profile in one line. A short access token never counts here. */
export function standingView(standing: Standing, now: number): { tone: Tone; text: string } {
  if (standing.state === "needs_sign_in") {
    return { tone: "bad", text: standing.ended_by_time ? "Нужно войти: срок входа закончился" : "Нужно войти" };
  }
  if (standing.until == null) return { tone: "ok", text: "Вход есть" };
  return standing.until - now < WARN_AHEAD
    ? { tone: "wait", text: `Вход закончится ${day(standing.until)}` }
    : { tone: "ok", text: `Вход есть до ${day(standing.until)}` };
}

export type AttemptView =
  | { step: "idle" }
  | { step: "starting"; text: string }
  | { step: "code"; link: string }
  | { step: "checking"; text: string }
  | { step: "result"; tone: Tone; text: string };

const RESULTS: Record<Outcome, { tone: Tone; text: string }> = {
  signed_in: { tone: "ok", text: "Вход выполнен." },
  wrong_code: { tone: "bad", text: "Код не подошёл. Начните вход заново и вставьте новый код целиком." },
  timed_out: { tone: "wait", text: "Время вышло. Начните вход заново." },
  failed: { tone: "bad", text: "Claude Code закрылся, не дав ссылку. Попробуйте ещё раз." },
  cancelled: { tone: "wait", text: "Вход отменён." },
};

export function attemptView(attempt: Attempt | null): AttemptView {
  if (!attempt) return { step: "idle" };
  switch (attempt.phase) {
    case "starting": return { step: "starting", text: "Запускаю вход…" };
    case "waiting_for_code": return { step: "code", link: attempt.link };
    case "checking": return { step: "checking", text: "Проверяю код…" };
    case "done": return { step: "result", ...RESULTS[attempt.outcome] };
  }
}

/** One sign-in per profile at a time. */
export const canStart = (attempt: Attempt | null): boolean => !attempt || attempt.phase === "done";

/** Ask the server again every second while a sign-in runs, otherwise not at all. */
export const pollDelay = (profiles: SigninProfile[]): number =>
  profiles.some(profile => !canStart(profile.attempt)) ? 1000 : 0;
