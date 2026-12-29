import { expect, it } from "vitest";
import { environmentState } from "../src/web-ui/settings/harness-runtime-section.js";
import { hookSwitchView, hooksOffNote } from "../src/web-ui/hooks-runtime-switch.js";
import { needsPlace, versionedName } from "../src/web-ui/settings/worker-models.js";

it("says in words whether an environment works", () => {
  expect(environmentState({ hooksEnabled: true })).toEqual({ tone: "ok", word: "Работает", detail: "События приходят" });
  expect(environmentState({ hooksEnabled: false })).toEqual({ tone: "wait", word: "Не работает", detail: "События выключены" });
  expect(environmentState({ hooksEnabled: true, inventory: { chats: 3, scannedAt: 1000 } }).detail).toContain("Последняя проверка");
});

it("shows a single event switch as off while the whole processing is off", () => {
  const off = { known: true, hooksEnabled: false, inactiveHooks: ["Stop" as const] };
  expect(hookSwitchView(off, "PreToolUse")).toEqual({ checked: true, looksOn: false });
  expect(hookSwitchView(off, "Stop")).toEqual({ checked: false, looksOn: false });
  const on = { known: true, hooksEnabled: true, inactiveHooks: ["Stop" as const] };
  expect(hookSwitchView(on, "PreToolUse")).toEqual({ checked: true, looksOn: true });
  expect(hooksOffNote(off)).toBe("Обработка событий выключена, поэтому отдельные события сейчас не действуют.");
  expect(hooksOffNote(on)).toBeNull();
  expect(hooksOffNote(null)).toBeNull();
});

it("offers to say where to run a model that has no place and no note", () => {
  const models = { places: { "GPT Luna": { instance: "x" } }, notes: { "ChatGPT Instant": "Отвечает на письма" } };
  expect(needsPlace(models, "GLM 9")).toBe(true);
  expect(needsPlace(models, "GPT Luna")).toBe(false);
  expect(needsPlace(models, "ChatGPT Instant")).toBe(false);
});

it("calls a model in the lists with the version that its place runs", () => {
  const places = { "GPT Sol": { model: "opencodex/gpt-6.2-sol-high" }, "Claude Opus": { model: "opus" }, "Ночная": { model: "opencodex/gpt-6-luna" }, "ChatGPT Dot": { members: ["dot"] } };
  expect(Object.keys(places).map((name) => versionedName({ places }, name))).toEqual(["GPT-6.2 Sol", "Claude Opus", "Ночная", "ChatGPT Dot"]);
  expect(versionedName({ places }, "GPT Terra")).toBe("GPT Terra");
});
