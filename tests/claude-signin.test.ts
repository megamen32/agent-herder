import { describe, expect, it } from "vitest";
import {
  attemptView,
  canStart,
  pollDelay,
  profileName,
  profileView,
  standingView,
  type SigninProfile,
} from "../src/web-ui/claude-signin-model.mjs";

const NOW = Date.UTC(2026, 11, 29, 10, 0);
const DAY = 86_400_000;

describe("Claude sign-in page decisions", () => {
  it("names a profile by its folder without the dot", () => {
    expect(profileName(".claude-rc2")).toBe("claude-rc2");
    expect(profileName(".claude")).toBe("claude");
  });

  it("says signed in with the end date, and warns three days ahead", () => {
    const far = standingView({ state: "signed_in", until: NOW + 10 * DAY }, NOW);
    expect(far.tone).toBe("ok");
    expect(far.text).toMatch(/^Вход есть до /);
    const near = standingView({ state: "signed_in", until: NOW + 2 * DAY }, NOW);
    expect(near.tone).toBe("wait");
    expect(near.text).toMatch(/^Вход закончится /);
    expect(standingView({ state: "signed_in", until: null }, NOW)).toEqual({ tone: "ok", text: "Вход есть" });
  });

  it("says a sign-in is needed and why", () => {
    expect(standingView({ state: "needs_sign_in", ended_by_time: true }, NOW)).toEqual({ tone: "bad", text: "Нужно войти: срок входа закончился" });
    expect(standingView({ state: "needs_sign_in", ended_by_time: false }, NOW)).toEqual({ tone: "bad", text: "Нужно войти" });
  });

  it("a run-out access token with a good refresh token is signed in, limits not known right now", () => {
    const renewing: SigninProfile = {
      id: ".claude-web",
      standing: { state: "signed_in", until: NOW + 10 * DAY },
      attempt: null,
      limits: { last: { at_ms: NOW - 3 * 3_600_000, usage: { session: { used: 40.4, resets_at_ms: null }, weekly: { used: 12, resets_at_ms: null } } } },
    };
    const view = profileView(renewing, NOW);
    expect(view.state).toMatchObject({ tone: "ok" });
    expect(view.state.text).toMatch(/^Вход есть до /);
    expect(view.limits?.text).toBe("Лимиты сейчас не известны: Claude Code сам обновит доступ при следующем запуске. Входить заново не нужно.");
    expect(view.limits?.last).toMatch(/^Последние данные на .+: пятичасовой лимит 40%, недельный 12%$/);
    expect(view.action).toEqual({ text: "Войти заново", main: false });
    const words = JSON.stringify(view);
    expect(words).not.toMatch(/Нужно войти/);
    const unread = profileView({ ...renewing, limits: { last: null } }, NOW);
    expect(unread.limits).toEqual({ text: view.limits?.text, last: null });
    expect(profileView({ ...renewing, limits: null }, NOW).limits).toBeNull();
  });

  it("a run-out or missing refresh token needs a sign-in", () => {
    for (const ended_by_time of [true, false]) {
      const view = profileView({ id: ".claude-web", standing: { state: "needs_sign_in", ended_by_time }, attempt: null, limits: null }, NOW);
      expect(view.state.tone).toBe("bad");
      expect(view.state.text).toMatch(/^Нужно войти/);
      expect(view.limits).toBeNull();
      expect(view.action).toEqual({ text: "Войти", main: true });
    }
  });

  it("walks the steps of an attempt", () => {
    expect(attemptView(null).step).toBe("idle");
    expect(attemptView({ phase: "starting" }).step).toBe("starting");
    const code = attemptView({ phase: "waiting_for_code", link: "https://claude.ai/oauth/authorize?x=1" });
    expect(code).toMatchObject({ step: "code", link: "https://claude.ai/oauth/authorize?x=1" });
    expect(attemptView({ phase: "checking" }).step).toBe("checking");
  });

  it("tells every result in plain words", () => {
    expect(attemptView({ phase: "done", outcome: "signed_in" })).toMatchObject({ step: "result", tone: "ok", text: "Вход выполнен." });
    expect(attemptView({ phase: "done", outcome: "wrong_code" })).toMatchObject({ tone: "bad" });
    expect(attemptView({ phase: "done", outcome: "wrong_code" }).text).toMatch(/Код не подошёл/);
    expect(attemptView({ phase: "done", outcome: "timed_out" }).text).toMatch(/Время вышло/);
    expect(attemptView({ phase: "done", outcome: "failed" }).tone).toBe("bad");
    expect(attemptView({ phase: "done", outcome: "cancelled" }).text).toBe("Вход отменён.");
  });

  it("allows one sign-in per profile at a time and polls only while one runs", () => {
    const idle: SigninProfile = { id: ".claude", standing: { state: "needs_sign_in", ended_by_time: false }, attempt: null, limits: null };
    const busy: SigninProfile = { ...idle, attempt: { phase: "checking" } };
    const over: SigninProfile = { ...idle, attempt: { phase: "done", outcome: "timed_out" } };
    expect(canStart(idle.attempt)).toBe(true);
    expect(canStart(busy.attempt)).toBe(false);
    expect(canStart(over.attempt)).toBe(true);
    expect(pollDelay([idle, over])).toBe(0);
    expect(pollDelay([idle, busy])).toBe(1000);
  });
});
