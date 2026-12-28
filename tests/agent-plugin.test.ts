import { readFileSync, readdirSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

const root = resolve(import.meta.dirname, "..");
const plugin = "plugins/agent-herder";
const json = (file: string) => JSON.parse(readFileSync(resolve(root, file), "utf8"));

describe("the plugin for Codex and Claude Code", () => {
  it("is offered to both from this repository", () => {
    const claude = json(".claude-plugin/marketplace.json");
    const codex = json(".agents/plugins/marketplace.json");
    expect([claude.name, codex.name]).toEqual(["agent-herder", "agent-herder"]);
    expect(claude.plugins).toMatchObject([{ name: "agent-herder", source: `./${plugin}` }]);
    expect(codex.plugins).toMatchObject([{ name: "agent-herder", source: { path: `./${plugin}` } }]);
    expect(json(`${plugin}/.claude-plugin/plugin.json`)).toEqual(json(`${plugin}/.codex-plugin/plugin.json`));
  });

  it("holds the hook and nothing that changes often: Codex asks for a new confirmation after any change", () => {
    const files = readdirSync(resolve(root, plugin), { recursive: true, withFileTypes: true });
    expect(files.filter((file) => file.isFile()).map((file) => file.name).sort()).toEqual([
      "hooks.json", "plugin.json", "plugin.json", "turn-end.sh",
    ]);
  });
});
