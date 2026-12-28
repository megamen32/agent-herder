import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { HarnessAutomationSettings, withAutopilotHarness } from "../src/web-ui/harness-automation-settings.js";
import * as automation from "../src/web-ui/harness-automation-settings.js";
import type { WebAutopilotPolicyState } from "../src/web-ui/harness-automation-settings.js";
import {AUTOCONTINUE_HARNESS_IDS,loadAutocontinueHarnesses} from '../src/web-ui/autocontinue-harnesses.js';

describe("separate mechanism pages with independent harness settings", () => {
  it('renders all existing recovery settings and distinguishes a failed read from unsupported capability',async()=>{
    const result=await loadAutocontinueHarnesses(async(path)=>{
      const harness=path.split('/').at(-1)!;
      if(harness==='qoder')throw new Error('failed');
      return {harness,enabled:harness==='hermes',source:'global'} as any;
    });
    const html=renderToStaticMarkup(createElement(HarnessAutomationSettings,{
      mode:'autocontinue',available:new Set(AUTOCONTINUE_HARNESS_IDS),loaded:new Set(Object.keys(result.settings)),
      failed:new Set(result.failed),enabled:new Set(['hermes']),onToggle:()=>{},
    }));
    // Z.ai is now a supported recovery target with its own live switch.
    expect(html).toMatch(/role="switch" aria-label="Автопродолжение · Z\.ai" aria-checked="false"[^>]*>/);
    expect(html).toContain('Не удалось загрузить');
    expect(html).toMatch(/role="switch" aria-label="Автопродолжение · Hermes" aria-checked="true"[^>]*>/);
    expect(html).toMatch(/role="switch" aria-label="Автопродолжение · Qoder"[^>]*disabled=""/);
    for(const name of ['OpenCode','Claude Code','Fast Agent','ChatGPT'])expect(html).toMatch(new RegExp(`role="switch" aria-label="Автопродолжение · ${name}"[^>]*(?<!disabled="")>`));
    // Unsupported harnesses stay visible but disabled and clearly named.
    const withoutZai=renderToStaticMarkup(createElement(HarnessAutomationSettings,{
      mode:'autocontinue',available:new Set(AUTOCONTINUE_HARNESS_IDS.filter(h=>h!=='zai')),loaded:new Set(Object.keys(result.settings)),
      failed:new Set(result.failed),enabled:new Set(['hermes']),onToggle:()=>{},
    }));
    expect(withoutZai).toContain('Пока не поддерживается');
    expect(withoutZai).toContain('Пока недоступные агенты');
    expect(withoutZai).toMatch(/role="switch" aria-label="Автопродолжение · Z\.ai"[^>]*disabled=""/);
  });
  it("renders only Autopilot switches on the Autopilot page", () => {
    const html = renderToStaticMarkup(createElement(HarnessAutomationSettings, {
      mode: "autopilot", available: new Set(["codex", "zcode", "claude", "opencode", "hermes"]), enabled: new Set(["zcode"]), onToggle: () => {},
    }));
    for (const name of ["Codex", "ZCode", "Claude Code", "OpenCode", "Hermes", "Qoder", "Fast Agent", "ChatGPT"]) expect(html).toContain(`aria-label="Автопилот · ${name}"`);
    expect(html).not.toContain("Автопродолжение");
    expect(html).toContain('aria-label="Автопилот · ZCode" aria-checked="true"');
  });
  it("renders only recovery switches on the Autocontinue page", () => {
    const html = renderToStaticMarkup(createElement(HarnessAutomationSettings, {
      mode: "autocontinue", available: new Set(["codex", "zcode"]), enabled: new Set(["codex"]), loaded: new Set(["codex", "zcode"]), onToggle: () => {},
    }));
    expect(html).not.toContain("Автопилот");
    expect(html).toContain('aria-label="Автопродолжение · Codex" aria-checked="true"');
    expect(html).toContain('aria-label="Автопродолжение · ZCode" aria-checked="false"');
    expect(html).toMatch(/aria-label="Автопродолжение · OpenCode".*?disabled=""/);
  });
  it("changes a single harness without changing other policy settings", () => {
    const policy = { enabled: true, harnesses: ["zcode", "hermes"] as Array<"zcode" | "hermes" | "opencode">, timeout: { mode: "hold" } };
    expect(withAutopilotHarness(policy, "opencode", true)).toEqual({ ...policy, harnesses: ["zcode", "hermes", "opencode"] });
    expect(withAutopilotHarness(policy, "hermes", false)).toEqual({ ...policy, harnesses: ["zcode"] });
    expect(policy.harnesses).toEqual(["zcode", "hermes"]);
  });
});


describe("automation settings hook ownership", () => {
  const loaded: WebAutopilotPolicyState = { source: "persisted", revision: "7", coverage: "fixture", policy: {
    schemaVersion: 1, enabled: true, harnesses: ["codex"], scope: {mode: "all_ingress"},
    maxContinuationsPerSession: 3, timeout: {mode: "hold", delayMs: 60000},
    card: {includeUserMessage: true, includeAssistantMessage: true, includeReason: true},
  }};
  it("exports the hook and loads the authoritative policy into its draft", () => {
    expect(typeof automation.useAutomationSettings).toBe("function");
    const state = automation.automationPolicyTransition(automation.initialAutomationPolicy(), {type: "loaded", value: loaded});
    expect(state.policy).toEqual(loaded);
    expect(state.draft).toEqual(loaded.policy);
    expect(state.error).toBeUndefined();
  });
  it("keeps the edited draft and the original revision when a save fails", () => {
    const initial = automation.automationPolicyTransition(automation.initialAutomationPolicy(), {type: "loaded", value: loaded});
    const draft = {...loaded.policy, enabled: false};
    const edited = automation.automationPolicyTransition(initial, {type: "edited", draft});
    const busy = automation.automationPolicyTransition(edited, {type: "begin"});
    const failed = automation.automationPolicyTransition(busy, {type: "failed", error: "fixture refusal"});
    const finished = automation.automationPolicyTransition(failed, {type: "finish"});
    expect(busy.saving).toBe(true);
    expect(finished.policy).toEqual(loaded);
    expect(finished.draft).toEqual(draft);
    expect(finished.error).toBe("fixture refusal");
    expect(finished.saved).toBe(false);
    expect(finished.saving).toBe(false);
  });
  it("does not treat a HTTP-200 fallback policy as a persisted save receipt", () => {
    const initial = automation.automationPolicyTransition(automation.initialAutomationPolicy(), {type: "loaded", value: loaded});
    const draft = {...loaded.policy, timeout: {mode: "auto_continue" as const, delayMs: 420000}};
    const busy = automation.automationPolicyTransition(automation.automationPolicyTransition(initial, {type: "edited", draft}), {type: "begin"});
    const fallback: WebAutopilotPolicyState = {source: "error", revision: "invalid", coverage: "none", error: "fixture policy unreadable", policy: {...loaded.policy, enabled: false, timeout: {mode: "auto_continue", delayMs: 1800000}}};
    const failed = automation.automationPolicyTransition(automation.automationPolicyTransition(busy, {type: "saved", value: fallback}), {type: "finish"});
    expect(failed).toMatchObject({policy: loaded, draft, error: fallback.error, saved: false, saving: false});
    const valid = {...loaded, revision: "r1-fixture", policy: draft};
    expect(automation.automationPolicyTransition(busy, {type: "saved", value: valid})).toMatchObject({policy: valid, draft, saved: true});
    for (const invalid of [{...valid, source: "default", revision: "default"}, {...valid, revision: "invalid"}, {...valid, revision: ""}, {...valid, policy: undefined}]) {
      const result=automation.automationPolicyTransition(busy,{type:"saved",value:invalid as WebAutopilotPolicyState});
      expect(result).toMatchObject({policy: loaded, draft, saved: false});expect(result.error).toBeTruthy();
    }
  });
  it("admits only one save while the first same-render action is in flight", async () => {
    const gate = {current: false};
    let writes = 0;
    let release!: () => void;
    const deferred = new Promise<void>(resolve => { release = resolve; });
    const first = automation.runAutomationWrite(gate, async () => { writes++; await deferred; });
    await automation.runAutomationWrite(gate, async () => { writes++; });
    expect(writes).toBe(1);
    release(); await first;
    await automation.runAutomationWrite(gate, async () => { writes++; });
    expect(writes).toBe(2);
  });
});

describe("session automation selection isolation", () => {
  const first = {harness:"chatgpt", id:"a", hostId:"fixture", cwd:"/a"};
  const second = {...first, id:"b", cwd:"/b"};
  const a = {harness:"chatgpt", sessionId:"a", enabled:false, source:"session"} as const;
  const b = {...a, sessionId:"b", enabled:true};
  it("shows only the current exact selection and rejects a delayed prior write or refresh", async () => {
    const scoped = await import("../src/web-ui/session-activity-panel.js");
    const current = {scope:second, value:b};
    expect(scoped.sessionAutomationView(first,current).value).toBeUndefined();
    expect(scoped.sessionAutomationTransition(current,first,{value:a,error:"old failure"})).toEqual(current);
    expect(scoped.sessionAutomationView(second,current).value).toEqual(b);
  });
  it("refreshes only a revisited logical policy target after an earlier write settles", async () => {
    const {revisitNeedsAutomationRead} = await import("../src/web-ui/session-activity-panel.js");
    expect(revisitNeedsAutomationRead(first, first)).toBe(false);
    expect(revisitNeedsAutomationRead(first, second)).toBe(false);
    expect(revisitNeedsAutomationRead(first, undefined)).toBe(false);
    expect(revisitNeedsAutomationRead(first, {...first})).toBe(true);
    // Existing server policy keys are harness/id; cwd and host are not new grants.
    const laterVisit = {...first, hostId:"different", cwd:"/other"};
    expect(revisitNeedsAutomationRead(first, laterVisit)).toBe(true);
    expect(revisitNeedsAutomationRead(first, {...first, harness:"codex"})).toBe(false);
  });
  it("does not reuse an earlier visit or a foreign reply", async () => {
    const scoped = await import("../src/web-ui/session-activity-panel.js");
    const current = {scope:first, value:a};
    expect(scoped.sessionAutomationView({...first},current).value).toBeUndefined();
    expect(scoped.sessionAutomationView(first,{scope:first,value:b}).value).toBeUndefined();
    expect(typeof scoped.useSessionAutomation).toBe("function");
  });
});
