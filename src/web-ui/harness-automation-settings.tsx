import * as React from "react";
import {AUTOCONTINUE_HARNESS_IDS} from "./autocontinue-harnesses.js";
export type AutopilotHarness = "codex" | "opencode" | "claude" | "hermes" | "zcode" | "chatgpt" | "zai";

const HARNESSES = [
  ["codex", "Codex"], ["zcode", "ZCode"], ["claude", "Claude Code"],
  ["opencode", "OpenCode"], ["hermes", "Hermes"], ["qoder", "Qoder"],
  ["fast-agent", "Fast Agent"], ["chatgpt", "ChatGPT"], ["zai", "Z.ai"],
] as const;

export function withAutopilotHarness<T extends { harnesses: AutopilotHarness[] }>(policy: T, harness: AutopilotHarness, enabled: boolean): T {
  return { ...policy, harnesses: enabled ? [...new Set([...policy.harnesses, harness])] : policy.harnesses.filter((item) => item !== harness) };
}

/** One mechanism per settings page; each harness keeps its independent switch. */
export function HarnessAutomationSettings({ mode, available, enabled, loaded, failed, saving, disabledAll, onToggle }: {
  mode: "autopilot" | "autocontinue";
  available: ReadonlySet<string>;
  enabled: ReadonlySet<string>;
  loaded?: ReadonlySet<string>;
  failed?: ReadonlySet<string>;
  saving?: string;
  disabledAll?: boolean;
  onToggle: (harness: string) => void;
}) {
  const label = mode === "autopilot" ? "Автопилот" : "Автопродолжение";
  const renderRow = ([id, name]: (typeof HARNESSES)[number]) => {
      const supported = available.has(id);
      const ready = supported && (!loaded || loaded.has(id));
      const checked = ready && enabled.has(id);
      const disabledByKillSwitch = Boolean(disabledAll);
      const rowClassName = `harness-setting-row${disabledByKillSwitch ? " harness-setting-row-disabled" : ""}`;
      return <section className={rowClassName} key={id} aria-label={`${label} · ${name}`}>
        <div><strong>{name}</strong><small id={`${mode}-${id}-status`}>{disabledByKillSwitch ? "Стоп-сигнал: общий переключатель выключен" : !supported ? "Пока не поддерживается" : saving === id ? "Сохраняю…" : failed?.has(id) ? "Не удалось загрузить" : !ready ? "Загружаю…" : checked ? "Разрешено" : "Выключено"}</small></div>
        <button className={`switch-control ${checked ? "enabled" : ""}`} role="switch" aria-label={`${label} · ${name}`} aria-checked={checked} aria-describedby={`${mode}-${id}-status`} disabled={disabledByKillSwitch || !ready || Boolean(saving)} onClick={() => onToggle(id)}><span /></button>
      </section>;
  };
  const unavailable = HARNESSES.filter(([id]) => !available.has(id));
  return <div className="harness-automation-list" aria-label={`${label} по средам`}>
    {HARNESSES.filter(([id]) => available.has(id)).map(renderRow)}
    {!!unavailable.length && <details className="settings-advanced"><summary>Пока недоступные агенты ({unavailable.length})</summary>{unavailable.map(renderRow)}</details>}
  </div>;
}

export const AUTOPILOT_HARNESS_LABELS: Record<AutopilotHarness, string> = {
  codex: "Codex",
  claude: "Claude Code",
  opencode: "OpenCode",
  hermes: "Hermes",
  zcode: "ZCode",
  chatgpt: "ChatGPT",
  zai: "Z.ai",
};
export const AUTOCONTINUE_HARNESSES = new Set<string>(AUTOCONTINUE_HARNESS_IDS);
