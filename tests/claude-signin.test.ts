import { describe, expect, it } from "vitest";
import {
  attemptView,
  canStart,
  pollDelay,
  profileName,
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
    const idle: SigninProfile = { id: ".claude", standing: { state: "needs_sign_in", ended_by_time: false }, attempt: null };
    const busy: SigninProfile = { ...idle, attempt: { phase: "checking" } };
    const over: SigninProfile = { ...idle, attempt: { phase: "done", outcome: "timed_out" } };
    expect(canStart(idle.attempt)).toBe(true);
    expect(canStart(busy.attempt)).toBe(false);
    expect(canStart(over.attempt)).toBe(true);
    expect(pollDelay([idle, over])).toBe(0);
    expect(pollDelay([idle, busy])).toBe(1000);
  });
});
