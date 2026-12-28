import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { SharedTasksList, groupOf, groupTasks, readSharedTasks, whoText, type SharedTask } from "../src/web-ui/session-metadata.js";

const task = (patch: Partial<SharedTask> = {}): SharedTask => ({ topic: "roadmap", id: "t-1", text: "Не звонит", state: "open", left: 0, ...patch });
const render = (tasks: SharedTask[], failed: string[] = []): string => renderToStaticMarkup(createElement(SharedTasksList, { answer: { tasks, failed } }));

describe("shared tasks", () => {
  it("puts what waits for the owner first and hides cancelled items", () => {
    const groups = groupTasks([
      task({ id: "done", state: "done" }), task({ id: "work", state: "active" }), task({ id: "free" }),
      task({ id: "stuck", state: "blocked" }), task({ id: "pay", state: "blocked", needsOwner: true, question: { text: "Оплатить?" } }), task({ id: "unclear", state: "open", needsOwner: true }), task({ id: "off", state: "cancelled" }),
    ]);
    expect(groups.map((entry) => [entry.group, entry.tasks.map((row) => row.id)])).toEqual([
      ["Нужен ты", ["pay"]], ["Застряло", ["stuck", "unclear"]], ["Никто не взял", ["free"]], ["Чинят", ["work"]], ["Готово за неделю", ["done"]],
    ]);
  });
  it("tells an offered item from a taken one", () => {
    expect(whoText(task())).toBe("Исполнителя нет");
    expect(whoText(task({ assignee: "dot" }))).toBe("Предложено dot");
    expect(whoText(task({ assignee: "dot", state: "active" }))).toBe("dot");
  });
  it("keeps put-off work apart from what nobody took", () => {
    expect(groupOf(task({ standing: "after", after: ["api"] }))).toBe("Отложено");
    const later = task({ assignee: "dot", standing: "later", due: "2026-12-25T06:00:00Z" });
    expect(groupTasks([later, task({ standing: "free" })]).map((entry) => entry.group)).toEqual(["Никто не взял", "Отложено"]);
    expect(whoText(later)).toBe("Отложил dot");
    expect(render([later])).toContain("Не раньше");
  });
  it("shows the item, who has it, the reason and unread topics", () => {
    const html = render([task({ state: "active", assignee: "dot", area: "UserIO", note: "Мост найден", left: 2 })], ["game"]);
    for (const text of ["Не звонит", "dot", "UserIO", "Мост найден", "Осталось пунктов: 2", "Не прочитать темы: game"]) expect(html).toContain(text);
    expect(render([])).toContain("закинь в roadmap");
  });
  it("does not claim the list is empty when a topic was not read", () => {
    const html = render([], ["roadmap"]);
    expect(html).not.toContain("Дел нет");
    expect(html).toContain("В прочитанных темах дел нет");
  });
  it("fails loudly when the server refuses", async () => {
    await expect(readSharedTasks((async () => new Response("", { status: 503 })) as typeof fetch)).rejects.toThrow("shared_tasks_503");
  });
});
