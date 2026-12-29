import { describe, expect, it } from "vitest";
import { commonRulesText, projectRowSub, projectRows, projectsLoadNotice } from "../src/web-ui/project-model-priorities.js";

describe("the list of the projects the herder knows", () => {
  const rows = projectRows({
    ruleFolders: ["/home/u/PycharmProjects/TelegramAuto/", "/home/u/PycharmProjects/TelegramAuto/comment-orchestrator"],
    lists: [
      { name: "agent-herder", folder: "/home/u/agents-projects/agent-herder" },
      { name: "ci-repair", folder: "/home/u/agents-projects/ci-repair" },
      { name: "pr-second-look", folder: "/home/u/agents-projects/ci-repair" },
      { name: "roadmap", folder: null },
      { name: "telegramauto", folder: "/home/u/PycharmProjects/TelegramAuto" },
    ],
    chats: [
      { cwd: "/home/u/agents-projects/agent-herder", lastActivity: "2026-12-29T03:00:00Z" },
      { cwd: "/home/u/agents-projects/agent-herder/crates", lastActivity: "2026-12-29T04:00:00Z" },
      { cwd: "/home/u/PycharmProjects/TelegramAuto/comment-orchestrator/x", lastActivity: "2026-12-28T04:00:00Z" },
      { cwd: "/home/u/apps/vpn-panel", lastActivity: "2026-12-29T05:00:00Z" },
    ],
    aliases: { "/home/u/PycharmProjects/TelegramAuto/comment-orchestrator": ["tg-commentator"] },
  });

  it("joins the folders of the rules, of the shared lists and of the chats, once each", () => {
    expect(rows.map((row) => row.project)).toEqual([
      "/home/u/apps/vpn-panel",
      "/home/u/agents-projects/agent-herder",
      "/home/u/PycharmProjects/TelegramAuto/comment-orchestrator",
      "/home/u/agents-projects/ci-repair",
      "/home/u/PycharmProjects/TelegramAuto",
    ]);
  });

  it("gives every chat to the deepest folder that holds it", () => {
    const byFolder = Object.fromEntries(rows.map((row) => [row.project, row]));
    expect(byFolder["/home/u/agents-projects/agent-herder"].chatCount).toBe(2);
    expect(byFolder["/home/u/agents-projects/agent-herder"].lastActivity).toBe("2026-12-29T04:00:00Z");
    expect(byFolder["/home/u/PycharmProjects/TelegramAuto/comment-orchestrator"].chatCount).toBe(1);
    expect(byFolder["/home/u/PycharmProjects/TelegramAuto"].chatCount).toBe(0);
  });

  it("names a project by its shared lists, then by its card name, then by its folder", () => {
    const names = Object.fromEntries(rows.map((row) => [row.project, row.name]));
    expect(names["/home/u/agents-projects/ci-repair"]).toBe("ci-repair, pr-second-look");
    expect(names["/home/u/PycharmProjects/TelegramAuto/comment-orchestrator"]).toBe("tg-commentator");
    expect(names["/home/u/apps/vpn-panel"]).toBe("vpn-panel");
  });

  it("knows which project has rules of its own and which list names it", () => {
    const byFolder = Object.fromEntries(rows.map((row) => [row.project, row]));
    expect(byFolder["/home/u/PycharmProjects/TelegramAuto"].hasRule).toBe(true);
    expect(byFolder["/home/u/PycharmProjects/TelegramAuto"].lists).toEqual(["telegramauto"]);
    expect(byFolder["/home/u/apps/vpn-panel"].hasRule).toBe(false);
  });
});

describe("the words of the rows", () => {
  it("says how many chats and when, without empty parts", () => {
    expect(projectRowSub(3, "5 минут назад")).toBe("3 чата · 5 минут назад");
    expect(projectRowSub(0, "")).toBe("Нет недавних чатов");
    expect(projectRowSub(0, "", false)).toBe("");
  });

  it("says the common rules in one line without internal words", () => {
    const text = commonRulesText(["Codex", "ZCode"], 5);
    expect(text).toBe("Codex, ZCode · до 5 дел одновременно");
    expect(commonRulesText([], 2)).toBe("Ни одна среда не разрешена · до 2 дел одновременно");
    for (const word of ["маршрут", "политик", "едет"]) expect(text).not.toContain(word);
  });

  it("says a failed load once, with one full stop", () => {
    const text = projectsLoadNotice("Сервер не вернул версию настроек запуска. Обновите страницу и повторите.");
    expect(text).not.toContain("..");
    expect(text.split("Обновите страницу")).toHaveLength(2);
    expect(projectsLoadNotice("нет связи")).toBe("Правила проектов не загрузились, поэтому их пока нельзя менять: нет связи. Обновите страницу.");
  });
});
