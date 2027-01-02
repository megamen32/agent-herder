import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { createApi, NAVIGATION_GROUPS, pageFromLocation, sectionOfPage } from "../src/web-ui/codex-navigation.js";
import {
  extensionCommand, extensionView, previewExtensionSwitch, settleExtensionSwitch, writeExtensionSwitch,
  type ExtensionAnswer, type ExtensionInventory,
} from "../src/web-ui/settings/settings-screen.js";

const { inventory, refused, packDisabled } = JSON.parse(readFileSync(
  new URL("./fixtures/skills-page-responses.json", import.meta.url), "utf8",
)) as { inventory: ExtensionInventory; refused: ExtensionAnswer; packDisabled: ExtensionAnswer };
const list = extensionView(inventory, "skill", "");
const pack = list.rows.find(row => row.packed)!;
const docs = list.rows.find(row => row.title === "docs")!;
const notes = list.rows.find(row => row.title === "notes")!;
const OFF = { state: "off" } as const;
const ON = { state: "on" } as const;
const PROJECT = { state: "project", project: "/demo/video_watching" } as const;

describe("skills cabinet", () => {
  it("opens a real section beside projects, also from the legacy address", () => {
    expect(NAVIGATION_GROUPS.at(-1)).toEqual(["projects", "skills", "settings", "menu"]);
    expect(pageFromLocation("/skills", "")).toBe("skills");
    expect(pageFromLocation("/", "?page=skills")).toBe("skills");
    expect(sectionOfPage("skills")).toBe("skills");
  });

  it("counts both types, loaded skills, mixed and project-only rows, and folded packs; leaves disabled rows at the end", () => {
    expect(list.counts).toEqual({ skill: 5, mcp: 2 });
    expect(list.totals).toEqual({ on: 1, mixed: 2, off: 1 });
    expect(list.unavailable).toEqual(["OpenCode"]);
    expect(list.rows.map(({ title, state }) => [title, state])).toEqual([
      ["docs", "mixed"], ["notes", "on"], ["release-kit", "mixed"], ["old-reports", "off"],
    ]);
    expect(docs.harnesses.split(", ").sort()).toEqual(["Codex", "OpenCode"]);
    expect(pack.children.map(row => row.title)).toEqual(["release-check", "release-plan"]);
    expect(extensionView(inventory, "mcp", "").totals).toEqual({ on: 1, mixed: 1, off: 0 });
  });

  it("shows each place’s project, effective state and source without assuming all places agree", () => {
    expect(docs.details).toEqual([
      { where: "OpenCode · Рабочая машина", state: "только в проекте", project: PROJECT.project,
        source: "/demo/video_watching/.agents/skills/docs/SKILL.md" },
      { where: "Codex · Рабочая машина", state: "выключено", project: null, source: "/demo/skills/docs/SKILL.md" },
    ]);
    expect(pack.children[0].state).toBe("mixed"); // One place, but not globally on.
    expect(extensionView(inventory, "skill", "video_watching").rows).toEqual([]);
  });

  it("searches member names and descriptions without narrowing a pack switch", () => {
    const filtered = extensionView(inventory, "skill", "  ПЛАН ВЫПУСКА ");
    expect(filtered.rows.map(row => row.title)).toEqual(["release-kit"]);
    expect(filtered.rows[0].children.map(row => row.title)).toEqual(["release-plan"]);
    expect(extensionCommand("skill", filtered.rows, OFF).names).toEqual(["release-check", "release-plan"]);
  });

  it("previews a mixed skill as disabled in every place without mutating the snapshot, and can enable it again", () => {
    const off = extensionCommand("skill", [docs], OFF);
    const preview = previewExtensionSwitch(inventory, off);
    const disabled = extensionView(preview, "skill", "docs").rows[0];
    expect(disabled.state).toBe("off");
    expect(disabled.details.every(place => place.project === null)).toBe(true);
    expect(disabled.details[0].source).toBeUndefined();
    expect(docs.details[0].project).toBe(PROJECT.project);
    expect(extensionView(inventory, "skill", "docs").rows[0].state).toBe("mixed");
    const on = extensionCommand("skill", [docs], ON);
    expect(extensionView(previewExtensionSwitch(preview, on), "skill", "docs").rows[0].state).toBe("on");
  });

  it("rolls a refused row back and tells the owner where to look", () => {
    const result = settleExtensionSwitch(inventory, extensionCommand("skill", [notes], OFF), refused);
    expect(extensionView(result.data, "skill", "notes").rows[0].state).toBe("on");
    expect(result.issues.get("skill:notes")).toEqual([
      "Codex · Рабочая машина: эта среда не меняет настройку через пастуха. Проверьте её настройки.",
    ]);
    expect(result.needsRead).toBe(false);
  });

  it("does not treat not_present or a previously unavailable instance as refusal of a successful pack", () => {
    const result = settleExtensionSwitch(inventory, extensionCommand("skill", [pack], OFF), packDisabled);
    expect(result.issues.size).toBe(0);
    expect(extensionView(result.data, "skill", "release-kit").rows[0].state).toBe("off");
  });

  it("never infers success from a missing receipt; accepts a confirmed read-back", () => {
    const command = extensionCommand("skill", [docs], OFF);
    const missing = settleExtensionSwitch(inventory, command, { instances: [] });
    expect(missing.needsRead).toBe(true);
    expect(missing.issues.get("skill:docs")?.join(" ")).toMatch(/OpenCode.*не подтвердилось/);
    expect(extensionView(missing.data, "skill", "docs").rows[0].state).toBe("mixed");
    const confirmed = settleExtensionSwitch(inventory, command, undefined, previewExtensionSwitch(inventory, command));
    expect(confirmed.issues.size).toBe(0);
    expect(extensionView(confirmed.data, "skill", "docs").rows[0].state).toBe("off");
  });

  it("does not mistake a project-only receipt or a pending read-back for globally enabled", () => {
    const command = extensionCommand("skill", [docs], ON);
    const answer = { instances: inventory.instances.slice(0, 2).map(instance => ({
      ...instance, results: [{ name: "docs", status: "loaded", project: PROJECT.project }],
    })) };
    const pending = previewExtensionSwitch(inventory, command);
    pending.items[0].places[0].pending = true;
    const result = settleExtensionSwitch(inventory, command, answer, pending);
    expect(result.issues.get("skill:docs")).toEqual([
      "OpenCode · Рабочая машина: настройка применена не полностью. Обновите список.",
    ]);
    expect(extensionView(result.data, "skill", "docs").rows[0].state).toBe("mixed");
    expect(extensionView(pending, "skill", "docs").rows[0].details[0].state).toBe("применено не полностью");
  });

  it("deduplicates selections and sends one POST with just kind, names and state", async () => {
    const send = vi.fn<typeof fetch>().mockResolvedValue(Response.json(packDisabled));
    await expect(writeExtensionSwitch(extensionCommand("skill", [pack, pack.children[0]], OFF), createApi(send)))
      .resolves.toEqual(packDisabled);
    expect(send).toHaveBeenCalledExactlyOnceWith("/api/extensions/switch", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ kind: "skill", names: ["release-check", "release-plan"], state: "off" }),
    });
  });

  it("serializes project scope only for a project-target command", async () => {
    const send = vi.fn<typeof fetch>().mockResolvedValue(Response.json({ instances: [] }));
    const command = extensionCommand("skill", [docs], PROJECT);
    await writeExtensionSwitch(command, createApi(send));
    expect(send).toHaveBeenCalledExactlyOnceWith("/api/extensions/switch", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ kind: "skill", names: ["docs"], state: "project", project: PROJECT.project }),
    });
    expect(extensionView(previewExtensionSwitch(inventory, command), "skill", "docs").rows[0].details)
      .toEqual(expect.arrayContaining([expect.objectContaining({ state: "только в проекте", project: PROJECT.project })]));
  });

  it("never sends a second POST after an error", async () => {
    const send = vi.fn<typeof fetch>().mockResolvedValue(Response.json({ error: "node_busy" }, { status: 409 }));
    await expect(writeExtensionSwitch(extensionCommand("skill", [docs], OFF), createApi(send)))
      .rejects.toThrow("node_busy");
    expect(send).toHaveBeenCalledTimes(1);
  });
});
