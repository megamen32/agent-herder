import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

const root = resolve(import.meta.dirname, "..");

describe("/autopilot plugin surfaces", () => {
  it("packages OpenCode, Hermes, and ZCode adapters", () => {
    const sharedCommandLauncher = readFileSync(resolve(root, "scripts/autopilot-command-launcher.sh"), "utf8");
    const opencode = readFileSync(resolve(root, "integrations/opencode/agent-herder-autopilot.js"), "utf8");
    const hermes = readFileSync(resolve(root, "integrations/hermes/agent-herder-autopilot/__init__.py"), "utf8");
    const zcodeHooks = readFileSync(resolve(root, "integrations/zcode/agent-herder-autopilot/hooks/hooks.json"), "utf8");
    const zcodeStop = readFileSync(resolve(root, "integrations/zcode/agent-herder-autopilot/hooks/stop.mjs"), "utf8");
    const zcodeInstaller = readFileSync(resolve(root, "scripts/install-zcode-autopilot.sh"), "utf8");
    const packageJson = JSON.parse(readFileSync(resolve(root, "package.json"), "utf8")) as { files: string[] };
    const codexStop = readFileSync(resolve(root, "scripts/codex-stop-hook.mjs"), "utf8");
    const webUi = readFileSync(resolve(root, "src/web-ui/main.tsx"), "utf8");

    expect(sharedCommandLauncher).toContain("exit 1");
    expect(packageJson.files).toEqual(expect.arrayContaining([
      "scripts/codex-stop-hook.mjs",
      "integrations/zcode/agent-herder-autopilot/hooks/stop.mjs",
    ]));
    expect(codexStop).toContain('decision: "block"');
    expect(codexStop).toContain('payload = await readContext(true)');
    expect(webUi).toContain('activeSession.harness in AUTOPILOT_HARNESS_LABELS');
    expect(webUi).not.toContain('!["codex", "opencode", "claude", "hermes", "zcode"].includes(activeSession.harness)');
    expect(opencode).toContain('command !== "autopilot"');
    expect(opencode).toContain("config.command.autopilot");
    expect(opencode).toContain('event.type !== "session.idle"');
    expect(opencode).toContain("controlTurns.delete(sessionID)");
    expect(opencode).toContain('consume: "1"');
    expect(hermes).toContain('ctx.register_command("autopilot"');
    expect(hermes).toContain('ctx.register_hook("post_llm_call"');
    expect(hermes).toContain("get_messages_as_conversation");
    expect(hermes).toContain('"--resume", session_id');
    expect(hermes).toContain("gateway._enqueue_fifo");
    expect(hermes).toContain("_await_choice");
    expect(hermes).toContain('"lastUserMessage": last_user');
    expect(hermes).toContain('"consume": "1"');
    expect(readFileSync(resolve(root, "integrations/fast-agent/coordination_hooks.py"), "utf8")).toContain('"consume": "1"');
    const zcodeCoordination = readFileSync(resolve(root, "integrations/zcode/agent-herder-autopilot/hooks/coordination.mjs"), "utf8");
    expect(zcodeCoordination).toContain('AGENT_HERDER_HARNESS = "zcode"');
    expect(zcodeCoordination).toContain('scripts/coordination-hook.mjs');
    expect(readFileSync(resolve(root, "scripts/coordination-hook.mjs"), "utf8")).toContain('consume: "1"');
    expect(zcodeHooks).toContain('"Stop"');
    expect(zcodeStop).toContain('AGENT_HERDER_AUTOPILOT_ALL_SESSIONS');
    expect(zcodeStop).toContain('continue: true');
    expect(zcodeStop).toContain('userContext?.turnId');
    expect(zcodeStop).not.toContain('spawn("zcode"');
    expect(zcodeInstaller).toContain("UserPromptSubmit");
    expect(zcodeInstaller).toContain("604800000");
  });
});
