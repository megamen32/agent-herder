import * as React from "react";
import {AUTOCONTINUE_HARNESS_IDS, loadAutocontinueHarnesses, saveAutocontinueHarness, type AutocontinueHarness, type WebSessionAutostartHarness} from "./autocontinue-harnesses.js";
import {QuotaRecoveryControls} from "./quota-recovery-controls.js";
import {CodexQuotaSettings} from "./codex-quota-settings.js";
import {LaunchPolicySettings} from "./launch-policy-settings.js";
import {FallbackModelsSettings} from "./fallback-models-controls.js";
import type {HerderSession, WebAutopilotSession, WebSessionAutostart} from "./session-activity-panel.js";
export type AutopilotHarness = string;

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
  const renderRow = ([id, name]: readonly [string, string]) => {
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
    {Array.from(available, id => renderRow([id, HARNESSES.find(([key]) => key === id)?.[1] ?? id]))}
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

export type WebAutopilotPolicy = {
  schemaVersion: 1;
  enabled: boolean;
  harnesses: AutopilotHarness[];
  scope: { mode: "all_ingress" } | { mode: "allowlist"; selectors: unknown[] };
  maxContinuationsPerSession: number;
  timeout: { mode: "hold" | "auto_continue"; delayMs: number };
  card: { includeUserMessage: boolean; includeAssistantMessage: boolean; includeReason: boolean };
};
export type WebAutopilotPolicyState = { policy: WebAutopilotPolicy; source: "persisted" | "legacy" | "default" | "error"; revision: string; coverage: string; error?: string };
export type WebSessionRuntimeSettings = { version: number; enabled: boolean; pinActiveSessions?: boolean; rolloverExpiredCache?: boolean; movePinnedOnRollover?: boolean; inventoryWindowHours: number; evidenceMessageCount: number; recoverOnFailure?: boolean; recoverOnDisconnect?: boolean; recoverWithinMinutes?: number; watchdogEnabled?: boolean; watchdogIntervalSeconds?: number; stalledTurnMinutes?: number; judgeModel: string; autopilotJudgeModel: string; source: "persisted" | "default" };
export type WebModelOption = { model: string; harness: string };
function AutomationSettings({ section, state, draft, saving, error, saved, continuation, continuationSaving, continuationFailed, continuationError, runtimeState, runtimeDraft, runtimeSaving, runtimeSaved, runtimeError, modelOptions, autopilotHarnesses, sessionControlAvailable, sessionControlStatus, capabilityNote, onChange, onSave, onGlobalContinuationToggle, onContinuationToggle, onRuntimeChange, onRuntimeSave, onOpenSessionControl }: {
  section: "autocontinue" | "autopilot";
  state?: WebAutopilotPolicyState;
  draft?: WebAutopilotPolicy;
  saving: boolean;
  error?: string;
  saved: boolean;
  continuation: Partial<Record<AutocontinueHarness, WebSessionAutostartHarness>>;
  continuationSaving?: AutocontinueHarness;
  continuationFailed?: ReadonlySet<string>;
  continuationError?: string;
  runtimeState?: WebSessionRuntimeSettings;
  runtimeDraft?: WebSessionRuntimeSettings;
  runtimeSaving: boolean;
  runtimeSaved: boolean;
  runtimeError?: string;
  modelOptions: WebModelOption[];
  autopilotHarnesses: ReadonlySet<string>;
  sessionControlAvailable: boolean;
  sessionControlStatus?: string;
  capabilityNote?: string;
  onChange: (next: WebAutopilotPolicy) => void;
  onSave: () => void;
  onGlobalContinuationToggle: () => void;
  onContinuationToggle: (harness: AutocontinueHarness) => void;
  onRuntimeChange: (next: WebSessionRuntimeSettings) => void;
  onRuntimeSave: () => void;
  onOpenSessionControl: () => void;
}) {
  if (section === "autocontinue") return <section className="global-autopilot-card" aria-label="Общие настройки автопродолжения">
    <div className="global-autopilot-head">
      <div><span className="eyebrow">АВТОПРОДОЛЖЕНИЕ</span><h3>Восстановление сессий</h3><p>Восстанавливает ту же сессию после подтверждённой ошибки, обрыва связи или зависания. Незавершённые задачи оценивает и продолжает автопилот.</p></div>
      {runtimeDraft && <button className={`switch-control large ${runtimeDraft.enabled ? "enabled" : ""}`} role="switch" aria-checked={runtimeDraft.enabled} aria-label="Общее автопродолжение" disabled={runtimeSaving} onClick={onGlobalContinuationToggle}><span /></button>}
    </div>
    {runtimeDraft && <div className={`autopilot-state-banner ${runtimeDraft.enabled ? "enabled" : ""}`}><strong>{runtimeDraft.enabled ? "Автопродолжение включено" : "Автопродолжение выключено"}</strong><span>Это общий переключатель. Настройки каждой среды и активной сессии могут его переопределить; автопилот не изменяется.</span></div>}
    {sessionControlAvailable && <div className="settings-save-row session-settings-link"><span><strong>{sessionControlStatus || "Только для текущей сессии"}</strong><small>Отдельная настройка применяется сразу и переопределяет общую только для этой сессии.</small></span><button className="quiet-button" onClick={onOpenSessionControl}>Настроить текущую сессию</button></div>}
    {runtimeDraft && <details className="settings-advanced"><summary>Дополнительно: закрепление сессий</summary><fieldset className="settings-group"><legend>Закрепление сессий</legend><label className="runtime-toggle-setting timeout-setting"><span><strong>Сразу закреплять активные сессии</strong><small>Сессия Codex или ZCode закрепляется при начале работы или успешном автопродолжении. BezHarness не снимает закрепление после завершения — снимите его сами после проверки результата.</small></span><input type="checkbox" checked={runtimeDraft.pinActiveSessions ?? true} onChange={(event) => onRuntimeChange({ ...runtimeDraft, pinActiveSessions: event.target.checked })} /></label></fieldset></details>}
    <p className="settings-help">Общий переключатель и выбор агента применяются сразу. Параметры восстановления, проверки зависания и закрепления — после «Сохранить автопродолжение».</p>
    <fieldset className="settings-group"><legend>Где разрешено восстановление</legend><HarnessAutomationSettings mode="autocontinue" available={AUTOCONTINUE_HARNESSES} enabled={new Set(Object.values(continuation).filter((setting) => setting?.enabled).map((setting) => setting!.harness))} loaded={new Set(Object.keys(continuation))} failed={continuationFailed} saving={continuationSaving} onToggle={(harness) => onContinuationToggle(harness as AutocontinueHarness)} /><p className="settings-help">Сначала действует настройка конкретной сессии. Если её нет — настройка агента, затем общая. Автопродолжение восстанавливает аварийно прерванную работу. Если автопилот выключен, восстановление после сбоя всё равно работает, но обычные незавершённые задачи не запускаются.</p>{continuationError && <small className="autopilot-error">{continuationError}</small>}</fieldset>
    <QuotaRecoveryControls />

    {runtimeDraft && <><fieldset className="settings-group"><legend>Восстановление после сбоя</legend><label className="runtime-toggle-setting timeout-setting"><span><strong>После ошибки выполнения</strong><small>BezHarness повторно запускает работу только в той же сессии после подтверждённой ошибки агента.</small></span><input type="checkbox" checked={runtimeDraft.recoverOnFailure ?? true} onChange={(event) => onRuntimeChange({ ...runtimeDraft, recoverOnFailure: event.target.checked })} /></label><label className="runtime-toggle-setting timeout-setting"><span><strong>После разрыва соединения</strong><small>BezHarness восстанавливает ту же сессию, если связь с её процессом аварийно оборвалась.</small></span><input type="checkbox" checked={runtimeDraft.recoverOnDisconnect ?? true} onChange={(event) => onRuntimeChange({ ...runtimeDraft, recoverOnDisconnect: event.target.checked })} /></label><div className="context-options runtime-settings-grid"><label><span><strong>Не позже чем через, минут</strong><small>Отсчёт идёт от последней работы сессии. Более старые сессии herder сам не поднимает.</small></span><input type="number" min="1" max="2880" value={runtimeDraft.recoverWithinMinutes ?? 60} onChange={(event) => onRuntimeChange({ ...runtimeDraft, recoverWithinMinutes: Math.min(2880, Math.max(1, Number(event.target.value) || 60)) })} /></label></div><p className="settings-help">Завершённые и работающие сессии, ожидание ответа или разрешения человека и сессии, явно остановленные человеком, исключены. Незавершённые задачи разбирает автопилот.</p></fieldset><fieldset className="settings-group"><legend>Контроль зависания</legend><label className="runtime-toggle-setting timeout-setting"><span><strong>Восстанавливать зависшую работу по таймауту</strong><small>Дополнительная проверка включается отдельно и продолжает ту же сессию только после заданного времени без прогресса.</small></span><input type="checkbox" checked={runtimeDraft.watchdogEnabled ?? false} onChange={(event) => onRuntimeChange({ ...runtimeDraft, watchdogEnabled: event.target.checked })} /></label><div className="context-options runtime-settings-grid"><label><span><strong>Интервал проверки, секунд</strong></span><input type="number" min="5" max="300" disabled={!(runtimeDraft.watchdogEnabled ?? false)} value={runtimeDraft.watchdogIntervalSeconds ?? 10} onChange={(event) => onRuntimeChange({ ...runtimeDraft, watchdogIntervalSeconds: Math.min(300, Math.max(5, Number(event.target.value) || 10)) })} /></label><label><span><strong>Без прогресса, минут</strong></span><input type="number" min="1" max="120" disabled={!(runtimeDraft.watchdogEnabled ?? false)} value={runtimeDraft.stalledTurnMinutes ?? 2} onChange={(event) => onRuntimeChange({ ...runtimeDraft, stalledTurnMinutes: Math.min(120, Math.max(1, Number(event.target.value) || 2)) })} /></label></div></fieldset><div className="settings-save-row settings-footer"><span>{runtimeError ? <small className="autopilot-error">{runtimeError}</small> : runtimeSaved ? <small className="settings-saved">Настройки автопродолжения сохранены</small> : runtimeState && JSON.stringify(runtimeDraft) !== JSON.stringify(runtimeState) ? <small>Изменения ещё не применены. Закрытие оставит их в форме до сохранения или перезагрузки страницы.</small> : <small>Текущие настройки загружены. Здесь сохраняются восстановление, проверки зависания и закрепление.</small>}</span><button className="primary-button" disabled={runtimeSaving || !runtimeDraft.judgeModel.trim()} onClick={onRuntimeSave}>{runtimeSaving ? "Сохраняю…" : "Сохранить автопродолжение"}</button></div></>}
  </section>;

  if (!draft) return <section className="global-autopilot-card"><span className="settings-loading">Загрузка настроек автопилота…</span></section>;
  const policyDirty = Boolean(state && JSON.stringify(draft) !== JSON.stringify(state.policy));
  const modelDirty = Boolean(runtimeState && runtimeDraft && runtimeDraft.autopilotJudgeModel !== runtimeState.autopilotJudgeModel);
  const timeoutMinutes = Math.max(1, Math.round(draft.timeout.delayMs / 60_000));
  const setHarness = (harness: AutopilotHarness, enabled: boolean) => onChange(withAutopilotHarness(draft, harness, enabled));
  const setCard = (key: keyof WebAutopilotPolicy["card"], enabled: boolean) => onChange({ ...draft, card: { ...draft.card, [key]: enabled } });
  return <section className="global-autopilot-card" aria-label="Общие настройки автопилота">
    <div className="global-autopilot-head">
      <div><span className="eyebrow">АВТОПИЛОТ</span><h3>Работа до результата</h3><p>Автопилот решает: продолжить работу, завершить её или показать вам варианты. Эта настройка не включает автопродолжение.</p></div>
      <button className={`switch-control large ${draft.enabled ? "enabled" : ""}`} role="switch" aria-checked={draft.enabled} aria-label="Общий автопилот" onClick={() => onChange({ ...draft, enabled: !draft.enabled })}><span /></button>
    </div>
    <div className={`autopilot-state-banner ${draft.enabled ? "enabled" : ""}`}><strong>{draft.enabled ? "Автопилот включён" : "Автопилот выключен"}</strong><span>{draft.enabled ? "Работает в выбранных средах; настройки отдельных сессий могут переопределить режим." : "Стоп-сигнал: автопилот выключен везде. Включите общий переключатель, чтобы выбрать среды — настройки ниже станут активными."}</span></div>
    {sessionControlAvailable && <div className="settings-save-row session-settings-link"><span><strong>{sessionControlStatus || "Только для текущей сессии"}</strong><small>Отдельная настройка применяется сразу и переопределяет общую только для этой сессии.</small></span><button className="quiet-button" onClick={onOpenSessionControl}>Настроить текущую сессию</button></div>}
    {capabilityNote && <div className="autopilot-state-banner"><strong>Доступные функции этой среды</strong><span>{capabilityNote}</span></div>}

    {runtimeDraft && <details className="settings-advanced"><summary>Дополнительно: модель автопилота</summary><fieldset className="settings-group"><legend>Модель автопилота</legend><div className="context-options runtime-settings-grid">
      <label><span><strong>Модель автопилота</strong><small>Можно выбрать модель из списка или ввести её идентификатор. Если не знаете, оставьте текущее значение.</small></span><input list="all-herder-models" value={runtimeDraft.autopilotJudgeModel} onChange={(event) => onRuntimeChange({ ...runtimeDraft, autopilotJudgeModel: event.target.value })} /></label>
      <datalist id="all-herder-models">{[...new Set([runtimeDraft.autopilotJudgeModel, ...modelOptions.map((item) => item.model)])].map((model) => <option value={model} key={`autopilot-${model}`} />)}</datalist>
    </div><p className="settings-help">Модель сохранится общей кнопкой «Сохранить настройки автопилота» ниже.</p></fieldset></details>}

    <fieldset className="settings-group"><legend>Где работает</legend><HarnessAutomationSettings mode="autopilot" available={autopilotHarnesses} enabled={new Set(draft.harnesses)} disabledAll={!draft.enabled} onToggle={(harness) => setHarness(harness as AutopilotHarness, !draft.harnesses.includes(harness as AutopilotHarness))} /><p className="settings-help">Сначала действует настройка конкретной сессии. Если её нет — выбор агента, затем общая. Для одной сессии режим можно переопределить кнопкой «Настроить текущую сессию» выше.</p></fieldset>

    <fieldset className="settings-group"><legend>Если вы не ответили</legend><label className="timeout-setting"><input type="checkbox" checked={draft.timeout.mode === "auto_continue"} onChange={(event) => onChange({ ...draft, timeout: { ...draft.timeout, mode: event.target.checked ? "auto_continue" : "hold" } })} /><span><strong>{timeoutMinutes} мин без ответа → выбрать следующий шаг автоматически</strong><small>Карточка заранее покажет варианты и рекомендацию. Таймер начинается при показе вариантов. После него автопилот выполнит рекомендованный разрешённый шаг. Если выключить — сессия ждёт вас без таймера.</small></span></label><label className="minutes-control">Через <input type="number" min="1" max="10080" value={timeoutMinutes} disabled={draft.timeout.mode === "hold"} onChange={(event) => onChange({ ...draft, timeout: { ...draft.timeout, delayMs: Math.max(1, Number(event.target.value) || 1) * 60_000 } })} /> минут</label></fieldset>

    <details className="settings-advanced"><summary>Дополнительно: что показывать в вопросе автопилота</summary><fieldset className="settings-group"><legend>Что показывать вам в сообщении автопилота</legend><p className="settings-help">Это карточка следующего шага в этом чате BezHarness. Эти настройки меняют содержимое карточки.</p><div className="context-options">
      <label><input type="checkbox" checked={draft.card.includeUserMessage} onChange={(event) => setCard("includeUserMessage", event.target.checked)} /> Последний запрос пользователя</label>
      <label><input type="checkbox" checked={draft.card.includeAssistantMessage} onChange={(event) => setCard("includeAssistantMessage", event.target.checked)} /> Последний ответ агента</label>
      <label><input type="checkbox" checked={draft.card.includeReason} onChange={(event) => setCard("includeReason", event.target.checked)} /> Почему нужен выбор</label>
    </div></fieldset></details>

    <div className="settings-save-row settings-footer"><span>{error || runtimeError ? <small className="autopilot-error">{error || runtimeError}</small> : saved && runtimeSaved ? <small className="settings-saved">Настройки сохранены</small> : policyDirty || modelDirty ? <small>Изменения ещё не применены. Закрытие оставит их в форме до сохранения или перезагрузки страницы.</small> : <small>Текущие настройки загружены</small>}</span><button className="primary-button" disabled={saving || runtimeSaving || !runtimeDraft?.autopilotJudgeModel.trim()} onClick={() => { onRuntimeSave(); onSave(); }}>{saving || runtimeSaving ? "Сохраняю…" : "Сохранить настройки автопилота"}</button></div>
  </section>;
}

/** Pure global policy draft state; I/O belongs to the hook below. */
type AutomationPolicyState = { policy?: WebAutopilotPolicyState; draft?: WebAutopilotPolicy; saving: boolean; saved: boolean; error?: string };
type AutomationPolicyEvent =
  | {type: "loaded" | "saved"; value: WebAutopilotPolicyState}
  | {type: "edited"; draft: WebAutopilotPolicy}
  | {type: "failed"; error: string}
  | {type: "begin" | "finish"};
export const initialAutomationPolicy = (): AutomationPolicyState => ({saving: false, saved: false});
/** A 200 response is an effective-policy readback, not necessarily a persisted receipt. */
export function autopilotPolicySaveError(value: WebAutopilotPolicyState): string | undefined {
  const policy = value?.policy;
  const valid = value?.source === "persisted" && typeof value.revision === "string" && value.revision.trim().length > 0
    && !["invalid", "default", "legacy"].includes(value.revision) && typeof value.coverage === "string"
    && policy?.schemaVersion === 1 && typeof policy.enabled === "boolean" && Array.isArray(policy.harnesses)
    && policy.harnesses.every(harness => typeof harness === "string") && Number.isSafeInteger(policy.maxContinuationsPerSession)
    && (policy.scope?.mode === "all_ingress" || policy.scope?.mode === "allowlist" && Array.isArray(policy.scope.selectors))
    && (policy.timeout?.mode === "hold" || policy.timeout?.mode === "auto_continue") && Number.isSafeInteger(policy.timeout.delayMs)
    && typeof policy.card?.includeUserMessage === "boolean" && typeof policy.card.includeAssistantMessage === "boolean" && typeof policy.card.includeReason === "boolean";
  if (valid && value.error === undefined) return undefined;
  return typeof value?.error === "string" && value.error.trim() ? value.error : "Не удалось подтвердить сохранение настроек автопилота";
}
export function automationPolicyTransition(state: AutomationPolicyState, event: AutomationPolicyEvent): AutomationPolicyState {
  switch (event.type) {
    case "loaded": return {...state, policy: event.value, draft: event.value.policy, error: event.value.error};
    case "edited": return {...state, draft: event.draft, saved: false};
    case "begin": return {...state, saving: true, saved: false, error: undefined};
    case "saved": { const error = autopilotPolicySaveError(event.value); return error ? {...state, saved: false, error} : {...state, policy: event.value, draft: event.value.policy, saved: true, error: undefined}; }
    case "failed": return {...state, error: event.error};
    case "finish": return {...state, saving: false};
  }
}
/** Acquire before any await or React rerender, then release the same request in finally. */
export async function runAutomationWrite(gate: {current: boolean}, action: () => Promise<void>): Promise<void> {
  if (gate.current) return;
  gate.current = true;
  try { await action(); } finally { gate.current = false; }
}

type AutomationApi = <T>(path: string, init?: RequestInit) => Promise<T>;
/** Global automation settings only. The App owns session-specific refresh callbacks and effect timing. */
export function useAutomationSettings(api: AutomationApi) {
  const [policyState, dispatchPolicy] = React.useReducer(automationPolicyTransition, undefined, initialAutomationPolicy);
  const {policy: autopilotPolicy, draft: autopilotPolicyDraft, saving: autopilotPolicySaving, saved: autopilotPolicySaved, error: autopilotPolicyError} = policyState;
  const policyGate = React.useRef(false), continuationGate = React.useRef(false), runtimeGate = React.useRef(false);
  const [continuationHarnesses, setContinuationHarnesses] = React.useState<Partial<Record<AutocontinueHarness, WebSessionAutostartHarness>>>({});
  const [continuationHarnessSaving, setContinuationHarnessSaving] = React.useState<AutocontinueHarness>();
  const [continuationHarnessError, setContinuationHarnessError] = React.useState<string>();
  const [continuationHarnessFailed, setContinuationHarnessFailed] = React.useState<ReadonlySet<string>>(new Set());
  const [runtimeSettingsState, setRuntimeSettingsState] = React.useState<WebSessionRuntimeSettings>();
  const [runtimeSettingsDraft, setRuntimeSettingsDraft] = React.useState<WebSessionRuntimeSettings>();
  const [runtimeSettingsSaving, setRuntimeSettingsSaving] = React.useState(false);
  const [runtimeSettingsSaved, setRuntimeSettingsSaved] = React.useState(false);
  const [runtimeSettingsError, setRuntimeSettingsError] = React.useState<string>();
  const [runtimeModelOptions, setRuntimeModelOptions] = React.useState<WebModelOption[]>([]);
  const loadAutopilotPolicy = React.useCallback(async () => {
    const [autopilotResult, continuationResult, runtimeResult] = await Promise.allSettled([
      api<WebAutopilotPolicyState>("/api/autopilot/policy"),
      loadAutocontinueHarnesses(api),
      api<WebSessionRuntimeSettings>("/api/session-autostart"),
    ]);
    if (autopilotResult.status === "fulfilled") {
      dispatchPolicy({type: "loaded", value: autopilotResult.value});
    } else dispatchPolicy({type: "failed", error: autopilotResult.reason instanceof Error ? autopilotResult.reason.message : String(autopilotResult.reason)});
    if (continuationResult.status === "fulfilled") {
      setContinuationHarnesses(continuationResult.value.settings);
      setContinuationHarnessFailed(new Set(continuationResult.value.failed));
      setContinuationHarnessError(continuationResult.value.failed.length ? "Некоторые настройки не удалось загрузить. Обновите страницу, чтобы повторить проверку." : undefined);
    } else setContinuationHarnessError(continuationResult.reason instanceof Error ? continuationResult.reason.message : String(continuationResult.reason));
    if (runtimeResult.status === "fulfilled") {
      setRuntimeSettingsState(runtimeResult.value);
      setRuntimeSettingsDraft(runtimeResult.value);
      setRuntimeSettingsError(undefined);
    } else setRuntimeSettingsError(runtimeResult.reason instanceof Error ? runtimeResult.reason.message : String(runtimeResult.reason));
  }, [api]);
  const saveAutopilotPolicy = async (afterSave?: () => Promise<void>) => {
    if (!autopilotPolicy || !autopilotPolicyDraft || autopilotPolicySaving) return;
    await runAutomationWrite(policyGate, async () => {
      dispatchPolicy({type: "begin"});
      try {
        const saved = await api<WebAutopilotPolicyState>("/api/autopilot/policy", {
          method: "PUT",
          body: JSON.stringify({ expectedRevision: autopilotPolicy.source === "persisted" ? autopilotPolicy.revision : null, policy: autopilotPolicyDraft }),
        });
        dispatchPolicy({type: "saved", value: saved});
        if (!autopilotPolicySaveError(saved) && afterSave) await afterSave();
      } catch (error) {
        dispatchPolicy({type: "failed", error: (error as Error).message.includes("409") ? "Настройки изменились в другом окне. Обновите страницу и повторите." : (error as Error).message});
      } finally {
        dispatchPolicy({type: "finish"});
      }
    });
  };
  const toggleContinuationHarness = async (harness: AutocontinueHarness, afterSave?: () => Promise<void>) => {
    const current = continuationHarnesses[harness];
    if (!current || continuationHarnessSaving) return;
    await runAutomationWrite(continuationGate, async () => {
      setContinuationHarnessSaving(harness);
      setContinuationHarnessError(undefined);
      try {
        const saved = await saveAutocontinueHarness(api, harness, !current.enabled);
        setContinuationHarnesses((values) => ({ ...values, [harness]: saved }));
        if (afterSave) await afterSave();
      } catch (error) {
        setContinuationHarnessError((error as Error).message);
      } finally {
        setContinuationHarnessSaving(undefined);
      }
    });
  };
  const loadRuntimeModels = React.useCallback(async () => {
    const registry = await api<{ adapters: Array<{ id: string; active: boolean }> }>("/api/adapters");
    const catalogs = await Promise.all(registry.adapters.filter((adapter) => adapter.active).map(async (adapter) => {
      const result = await api<{ models?: string[] }>(`/api/models?harness=${encodeURIComponent(adapter.id)}`).catch(() => ({ models: [] as string[] }));
      return (result.models || []).map((model) => ({ model, harness: adapter.id }));
    }));
    setRuntimeModelOptions([...new Map(catalogs.flat().map((item) => [item.model, item])).values()].sort((left, right) => left.model.localeCompare(right.model)));
  }, [api]);
  const toggleGlobalContinuation = async (afterSave?: () => Promise<void>) => {
    if (!runtimeSettingsDraft || runtimeSettingsSaving) return;
    await runAutomationWrite(runtimeGate, async () => {
      setRuntimeSettingsSaving(true);
      setRuntimeSettingsError(undefined);
      setRuntimeSettingsSaved(false);
      try {
        const saved = await api<WebSessionRuntimeSettings>("/api/session-autostart", {
          method: "PUT",
          body: JSON.stringify({ enabled: !runtimeSettingsDraft.enabled }),
        });
        setRuntimeSettingsState(saved);
        setRuntimeSettingsDraft((current) => current ? { ...current, enabled: saved.enabled } : saved);
        const result = await loadAutocontinueHarnesses(api);
        setContinuationHarnesses(result.settings);
        setContinuationHarnessFailed(new Set(result.failed));
        setContinuationHarnessError(result.failed.length ? "Некоторые настройки не удалось загрузить. Обновите страницу, чтобы повторить проверку." : undefined);
        if (afterSave) await afterSave();
        setRuntimeSettingsSaved(true);
      } catch (error) {
        setRuntimeSettingsError((error as Error).message);
      } finally {
        setRuntimeSettingsSaving(false);
      }
    });
  };
  const saveRuntimeSettings = async () => {
    if (!runtimeSettingsDraft || runtimeSettingsSaving) return;
    await runAutomationWrite(runtimeGate, async () => {
      setRuntimeSettingsSaving(true);
      setRuntimeSettingsError(undefined);
      setRuntimeSettingsSaved(false);
      try {
        const saved = await api<WebSessionRuntimeSettings>("/api/session-autostart", {
          method: "PUT",
          body: JSON.stringify({
            enabled: runtimeSettingsDraft.enabled,
            pinActiveSessions: runtimeSettingsDraft.pinActiveSessions ?? true,
            rolloverExpiredCache: runtimeSettingsDraft.rolloverExpiredCache ?? false,
            movePinnedOnRollover: runtimeSettingsDraft.movePinnedOnRollover ?? false,
            inventoryWindowHours: runtimeSettingsDraft.inventoryWindowHours,
            evidenceMessageCount: runtimeSettingsDraft.evidenceMessageCount,
            recoverOnFailure: runtimeSettingsDraft.recoverOnFailure ?? true,
            recoverOnDisconnect: runtimeSettingsDraft.recoverOnDisconnect ?? true, recoverWithinMinutes: runtimeSettingsDraft.recoverWithinMinutes,
            watchdogEnabled: runtimeSettingsDraft.watchdogEnabled ?? false,
            watchdogIntervalSeconds: runtimeSettingsDraft.watchdogIntervalSeconds ?? 10,
            stalledTurnMinutes: runtimeSettingsDraft.stalledTurnMinutes ?? 2,
            judgeModel: runtimeSettingsDraft.judgeModel.trim(),
            autopilotJudgeModel: runtimeSettingsDraft.autopilotJudgeModel.trim(),
          }),
        });
        setRuntimeSettingsState(saved);
        setRuntimeSettingsDraft(saved);
        setRuntimeSettingsSaved(true);
      } catch (error) {
        setRuntimeSettingsError((error as Error).message);
      } finally {
        setRuntimeSettingsSaving(false);
      }
    });
  };
  const editAutopilotPolicy = (draft: WebAutopilotPolicy) => dispatchPolicy({type: "edited", draft});
  const editRuntimeSettings = (next: WebSessionRuntimeSettings) => { setRuntimeSettingsDraft(next); setRuntimeSettingsSaved(false); };
  return {autopilotPolicy, autopilotPolicyDraft, autopilotPolicySaving, autopilotPolicyError, autopilotPolicySaved,
    continuationHarnesses, continuationHarnessSaving, continuationHarnessFailed, continuationHarnessError,
    runtimeSettingsState, runtimeSettingsDraft, runtimeSettingsSaving, runtimeSettingsSaved, runtimeSettingsError, runtimeModelOptions,
    loadAutopilotPolicy, loadRuntimeModels, editAutopilotPolicy, editRuntimeSettings,
    saveAutopilotPolicy, toggleContinuationHarness, toggleGlobalContinuation, saveRuntimeSettings};
}

/** The App retains view visibility, dialog focus, and scoped session state. */
type AutomationSettingsDialogData = {
  automationSettings: "autocontinue" | "autopilot" | "launch-policy";
  automationDialogRef: React.RefObject<HTMLDivElement | null>;
  setAutomationSettings: React.Dispatch<React.SetStateAction<"autocontinue" | "autopilot" | "launch-policy" | undefined>>;
  setShowProjects: React.Dispatch<React.SetStateAction<boolean>>;
  settings: ReturnType<typeof useAutomationSettings>;
  sessionAutostart?: WebSessionAutostart; autopilotSession?: WebAutopilotSession; activeSession?: HerderSession;
  activeHarnessSupportsAutocontinue: boolean; activeHarnessSupportsAutopilot: boolean; autopilotHarnesses: ReadonlySet<string>;
  openSessionInspector: (returnTo?: "autocontinue" | "autopilot") => void;
};

export function AutomationSettingsDialog({data}: {data: AutomationSettingsDialogData}) {
  const {automationSettings, automationDialogRef, setAutomationSettings, setShowProjects, settings, sessionAutostart, autopilotSession, activeSession, activeHarnessSupportsAutocontinue, activeHarnessSupportsAutopilot, autopilotHarnesses, openSessionInspector} = data;
  const {autopilotPolicy, autopilotPolicyDraft, autopilotPolicySaving, autopilotPolicyError, autopilotPolicySaved, continuationHarnesses, continuationHarnessSaving, continuationHarnessFailed, continuationHarnessError, runtimeSettingsState, runtimeSettingsDraft, runtimeSettingsSaving, runtimeSettingsSaved, runtimeSettingsError, runtimeModelOptions, editAutopilotPolicy, editRuntimeSettings, saveAutopilotPolicy, toggleGlobalContinuation, toggleContinuationHarness, saveRuntimeSettings} = settings;
  const title = automationSettings === "autocontinue" ? "Автопродолжение" : automationSettings === "autopilot" ? "Автопилот" : "Запуск сессий";
  return <div className="autopilot-settings-overlay" ref={automationDialogRef} role="dialog" aria-modal="true" aria-label={title}><div className="autopilot-settings-shell"><header className="settings-dialog-header"><div className="settings-dialog-title"><h2>{title}</h2><p>{automationSettings === "autocontinue" ? "Выберите, где продолжать работу после сбоя." : automationSettings === "autopilot" ? "Настройте автоматическую проверку и продолжение задач." : "Выберите среды и модели для новых задач."}</p></div><button className="settings-close" aria-label={`Закрыть настройки ${title}`} onClick={() => setAutomationSettings(undefined)}>×</button></header><div className="settings-dialog-body">{automationSettings === "launch-policy" ? <><LaunchPolicySettings onOpenProjects={() => { setAutomationSettings(undefined); setShowProjects(true); }} /><details className="settings-advanced"><summary>Подробности</summary><CodexQuotaSettings /><FallbackModelsSettings /></details></> : <AutomationSettings section={automationSettings} state={autopilotPolicy} draft={autopilotPolicyDraft} saving={autopilotPolicySaving} error={autopilotPolicyError} saved={autopilotPolicySaved} continuation={continuationHarnesses} continuationSaving={continuationHarnessSaving} continuationFailed={continuationHarnessFailed} continuationError={continuationHarnessError} runtimeState={runtimeSettingsState} runtimeDraft={runtimeSettingsDraft} runtimeSaving={runtimeSettingsSaving} runtimeSaved={runtimeSettingsSaved} runtimeError={runtimeSettingsError} modelOptions={runtimeModelOptions} autopilotHarnesses={autopilotHarnesses} sessionControlAvailable={automationSettings === "autocontinue" ? Boolean(sessionAutostart) : activeHarnessSupportsAutopilot && Boolean(autopilotSession)} sessionControlStatus={automationSettings === "autocontinue" ? `Эта сессия: ${!activeSession || !activeHarnessSupportsAutocontinue ? "недоступно" : sessionAutostart === undefined ? "проверяем…" : sessionAutostart.enabled ? "включено" : "выключено"}` : `Эта сессия: ${!activeSession || !activeHarnessSupportsAutopilot ? "недоступно" : autopilotSession === undefined ? "проверяем…" : autopilotSession.enabled ? "включено" : "выключено"}`} capabilityNote={activeSession && !activeHarnessSupportsAutocontinue ? `Для ${AUTOPILOT_HARNESS_LABELS[activeSession.harness as AutopilotHarness]} эта функция недоступна.` : undefined} onChange={editAutopilotPolicy} onSave={() => void saveAutopilotPolicy()} onGlobalContinuationToggle={() => void toggleGlobalContinuation()} onContinuationToggle={(harness) => void toggleContinuationHarness(harness)} onRuntimeChange={editRuntimeSettings} onRuntimeSave={() => void saveRuntimeSettings()} onOpenSessionControl={() => openSessionInspector(automationSettings === "autocontinue" ? "autocontinue" : "autopilot")} />}</div></div></div>;
}
