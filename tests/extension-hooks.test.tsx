import { describe, expect, it } from "vitest";
import { foreignView, hasPartReceipt, installationView, partRunView } from "../src/web-ui/settings/extension-hooks.js";

describe("hooks on the extensions page", () => {
  const part = { id: "turn-end", title: "Вопрос в конце хода", description: "API description", enabled: true };
  const time = new Intl.DateTimeFormat("ru", { timeZone: "UTC", dateStyle: "short", timeStyle: "short" });

  it("uses a sentence with the trigger and readable outcome, never the raw fault", () => {
    expect(partRunView({ ...part, lastRun: null }, time)).toMatchObject({
      description: expect.stringMatching(/^В конце хода/), when: "Ещё не запускался", status: null,
    });
    expect(partRunView({ ...part, id: "memory-brief", events: ["SessionStart"], lastRun: null }, time).description)
      .toBe("В начале чата добавляет краткую сводку памяти проекта и общих заметок.");
    const run = { at: "2026-12-30T09:00:00Z", fault: null };
    expect(partRunView({ ...part, lastRun: run }, time)).toMatchObject({ when: "30.12.2026, 09:00", status: "Без сбоя", tone: "ok" });
    expect(partRunView({ ...part, id: "graphify", events: ["PreToolUse"], lastRun: { ...run, at: "invalid", fault: "raw command failure" } }, time))
      .toEqual({ description: "API description — перед вызовом инструмента.", when: "Время неизвестно", status: "Со сбоем", tone: "bad" });
  });

  it("only calls an installation confirmed on evidence and names the native action", () => {
    expect(installationView("confirmed", "codex")).toEqual({ tone: "ok", text: "Установлен и подтверждён" });
    expect(installationView("needs_approval", "codex").action).toContain("/hooks");
    expect(installationView("missing", "claude").action).toContain("/plugin");
    expect(installationView("no_approval_needed", "claude").text).toContain("не нужно");
    expect(installationView(undefined, "codex").text).toBe("Не удалось проверить");
    expect(installationView("disabled", "claude").action).toContain("Включить");
    expect(installationView("needs_update", "codex").action).toContain("Обновите");
  });

  it("lists a foreign plugin and a local entry without treating them as parts", () => {
    expect(foreignView([
      { machine: "Mac", harness: "codex", instance: "test", inventory: { installation: "confirmed", incomplete: false, foreign: [
        { event: "preToolUse", owner: "Graphify@tools", approval: "confirmed" },
        { event: "stop", owner: null, approval: "not_confirmed" },
      ] } },
      { machine: "Linux", harness: "claude", instance: "test", inventory: null },
    ])).toEqual([
      { event: "Перед вызовом инструмента", owner: "Graphify", place: "Mac · Codex", approval: "Подтверждён" },
      { event: "Конец хода", owner: "Своя запись", place: "Mac · Codex", approval: "Не подтверждён" },
    ]);
  });

  it("checks the receipt for the exact part and requested state", () => {
    expect(hasPartReceipt({ ok: true, id: "turn-end", enabled: false }, "turn-end", false)).toBe(true);
    expect(hasPartReceipt({ ok: true, id: "other", enabled: false }, "turn-end", false)).toBe(false);
    expect(hasPartReceipt({ ok: true, id: "turn-end", enabled: true }, "turn-end", false)).toBe(false);
    expect(hasPartReceipt(undefined, "turn-end", false)).toBe(false);
  });
});
