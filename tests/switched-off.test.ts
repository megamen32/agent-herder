import { describe, expect, it } from "vitest";
import { routedInstances, switchedName, toggled, type SwitchedOff } from "../src/web-ui/switched-off-model.mjs";

describe("switched off on the site", () => {
  it("switches one account off and on again, leaving the rest as it was", () => {
    const before: SwitchedOff = { accounts: ["codex:maha"], instances: ["claude-code-local"] };
    const off = toggled(before, "account", "claude:.claude-web");
    expect(off).toEqual({ accounts: ["codex:maha", "claude:.claude-web"], instances: ["claude-code-local"] });
    expect(toggled(off, "account", "claude:.claude-web")).toEqual(before);
    expect(toggled(undefined, "instance", "fast-agent-local")).toEqual({ accounts: [], instances: ["fast-agent-local"] });
    // Whatever else the section holds is not sent back.
    const broken = { accounts: "codex:maha", instances: [null, 7, "claude-code-local"] } as unknown as SwitchedOff;
    expect(toggled(broken, "account", "codex:maha")).toEqual({ accounts: ["codex:maha"], instances: ["claude-code-local"] });
    expect(before).toEqual({ accounts: ["codex:maha"], instances: ["claude-code-local"] });
  });

  it("names a Claude profile the way the sign-in card does", () => {
    expect(switchedName("claude:.claude-web")).toBe("Claude (claude-web)");
    expect(switchedName("claude:.claude")).toBe("Claude (claude)");
    expect(switchedName("codex:key-1")).toBe("codex:key-1");
  });

  it("lists each instance that takes work once", () => {
    const places = {
      "GPT Astra": { instance: "fast-agent-local", model: "x" },
      "Claude Opus": { instance: "claude-code-local" },
      "ChatGPT Dot": { members: ["maha-dot"] },
      "GLM 5.4": { instance: "opencode-noticeplace-local", model: "y" },
      "GLM 5.3": { instance: "opencode-noticeplace-local" },
    };
    const named = ["claude-code-local", "fast-agent-local", "opencode-noticeplace-local"];
    const cases = [
      [{ accountPlaces: { "claude/work": ["claude-code-local/work", "claude-work-local/opus", "claude-work-local"] } }, ["claude-code-local", "claude-work-local"]],
      [{ places }, named],
      [{ places, router: { models: ["Claude Opus", { instance: "router-only" }, { members: ["maha-dot"] }] } }, [...named, "router-only"]],
      [undefined, []],
    ] as const;
    for (const [models, expected] of cases) expect(routedInstances(models)).toEqual(expected);
  });
});

it("offers active subscription accounts and Claude profiles in Settings, once each", async () => {
  const { activeAccountSwitches } = await import("../src/web-ui/switched-off.js");
  const accounts = [
    { accountId: "codex:maha", title: "ChatGPT", account: "Маха" },
    { accountId: "claude:claude", title: "Claude" },
    { title: "Unknown account" },
  ];
  const profiles = [{ id: ".claude" }, { id: ".claude-work" }];
  const cases = [
    [[], [["codex:maha", "ChatGPT · Маха"], ["claude:.claude", "Claude"], ["claude:.claude-work", "Claude (claude-work)"]]],
    [["codex:maha", "claude:.claude"], [["claude:.claude-work", "Claude (claude-work)"]]],
  ] as const;
  for (const [off, expected] of cases) {
    expect(activeAccountSwitches(accounts, profiles, off).map(({ id, name }) => [id, name])).toEqual(expected);
  }
});
