import * as React from "react";

export type QuotaRecoverySession = { harness: string; id: string; cwd: string };
export type WaitForQuotaSource = "session" | "harness" | "global" | "default" | string;
export type WaitForQuotaSettings = {
  waitForQuota: boolean;
  fallbackForQuota?: boolean;
  fallbackForQuotaSource?: WaitForQuotaSource;
  fallbackForQuotaOverride?: boolean | null;
  waitForQuotaSource: WaitForQuotaSource;
  waitForQuotaOverride?: boolean | null;
};
export const QUOTA_RECOVERY_HARNESSES = ["opencode", "zcode", "codex"] as const;
const HARNESS_LABELS: Record<(typeof QUOTA_RECOVERY_HARNESSES)[number], string> = {
  opencode: "OpenCode",
  zcode: "ZCode",
  codex: "Codex",
};

export type QuotaRecoveryMode = "off" | "fallback" | "wait" | "fallback-then-wait";
export function quotaRecoveryMode(wait: boolean, fallback: boolean): QuotaRecoveryMode {
  return wait ? fallback ? "fallback-then-wait" : "wait" : fallback ? "fallback" : "off";
}
export function quotaRecoveryModeFlags(mode: QuotaRecoveryMode) {
  return { waitForQuota: mode === "wait" || mode === "fallback-then-wait", fallbackForQuota: mode === "fallback" || mode === "fallback-then-wait" };
}

function ModelSwitchToggle({ setting, label, disabled, onChange }: {
  setting: WaitForQuotaSettings;
  label: string;
  disabled: boolean;
  onChange: (enabled: boolean) => void;
}) {
  return <label className="runtime-toggle-setting">
    <span><strong>Автопереключение моделей</strong><small>При подтверждённом сбое провайдера или исчерпании квоты — следующая разрешённая модель по приоритету проекта. Сессия и история сохраняются.</small></span>
    <input type="checkbox" role="switch" aria-label={label} checked={setting.fallbackForQuota === true}
      disabled={disabled} onChange={event => onChange(event.target.checked)} />
  </label>;
}
function modeOptions(codex = false) {
  return <><option value="off">Выключено</option>{!codex && <option value="fallback">Переключиться на запасную модель</option>}<option value="wait">Ждать квоту исходной модели</option>{!codex && <option value="fallback-then-wait">Запасные модели, затем ждать исходную</option>}</>;
}

export type WaitForQuotaScope =
  | { kind: "global" }
  | { kind: "harness"; harness: string }
  | { kind: "session"; session: QuotaRecoverySession };

function settingsPath(scope: WaitForQuotaScope): string {
  if (scope.kind === "global") return "/api/session-autostart";
  if (scope.kind === "harness") return `/api/session-autostart/harnesses/${encodeURIComponent(scope.harness)}`;
  return `/api/session-autostart/sessions/${encodeURIComponent(scope.session.harness)}/${encodeURIComponent(scope.session.id)}?cwd=${encodeURIComponent(scope.session.cwd)}`;
}

export async function readWaitForQuota(scope: WaitForQuotaScope): Promise<WaitForQuotaSettings> {
  const response = await fetch(settingsPath(scope), { headers: { accept: "application/json" }, cache: "no-store" });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const body = await response.json() as Partial<WaitForQuotaSettings>;
  if (typeof body.waitForQuota !== "boolean" || typeof body.waitForQuotaSource !== "string") {
    throw new Error("Invalid waitForQuota settings response");
  }
  if (body.waitForQuotaOverride !== undefined && body.waitForQuotaOverride !== null && typeof body.waitForQuotaOverride !== "boolean") {
    throw new Error("Invalid waitForQuota override response");
  }
  return {
    waitForQuota: body.waitForQuota,
    ...(typeof body.fallbackForQuota === "boolean" ? { fallbackForQuota: body.fallbackForQuota } : {}),
    ...(typeof body.fallbackForQuotaSource === "string" ? { fallbackForQuotaSource: body.fallbackForQuotaSource } : {}),
    ...(body.fallbackForQuotaOverride === undefined ? {} : { fallbackForQuotaOverride: body.fallbackForQuotaOverride }),
    waitForQuotaSource: body.waitForQuotaSource,
    ...(body.waitForQuotaOverride === undefined ? {} : { waitForQuotaOverride: body.waitForQuotaOverride }),
  };
}

export async function writeWaitForQuota(scope: WaitForQuotaScope, value: boolean | null, fallbackForQuota?: boolean | null): Promise<WaitForQuotaSettings> {
  const response = await fetch(settingsPath(scope), {
    method: "PUT",
    headers: { "content-type": "application/json", accept: "application/json" },
    body: JSON.stringify({ waitForQuota: value, ...(fallbackForQuota === undefined ? {} : { fallbackForQuota }), ...(scope.kind === "session" ? { cwd: scope.session.cwd } : {}) }),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const body = await response.json() as Partial<WaitForQuotaSettings>;
  if (typeof body.waitForQuota !== "boolean" || typeof body.waitForQuotaSource !== "string") {
    throw new Error("Invalid waitForQuota settings response");
  }
  return {
    waitForQuota: body.waitForQuota,
    ...(typeof body.fallbackForQuota === "boolean" ? { fallbackForQuota: body.fallbackForQuota } : {}),
    ...(typeof body.fallbackForQuotaSource === "string" ? { fallbackForQuotaSource: body.fallbackForQuotaSource } : {}),
    ...(body.fallbackForQuotaOverride === undefined ? {} : { fallbackForQuotaOverride: body.fallbackForQuotaOverride }),
    waitForQuotaSource: body.waitForQuotaSource,
    ...(body.waitForQuotaOverride === undefined ? {} : { waitForQuotaOverride: body.waitForQuotaOverride }),
  };
}

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

const UNKNOWN_QUOTA_HELP = "Если квоту проверить нельзя, включённый режим разрешает одну ограниченную попытку для каждой модели с интервалом между проверками. Подтверждённое исчерпание квоты откладывает попытку. Принятый или неизвестный результат отправки останавливает повторы до проверки квитанции.";

function sourceLabel(source: WaitForQuotaSource): string {
  if (source === "session") return "сессия";
  if (source === "harness") return "среда";
  if (source === "global") return "общая настройка";
  return "значение по умолчанию";
}

/**
 * Reusable controls for the existing autocontinue settings and session inspector.
 * The caller mounts one copy without a session for global/harness switches and
 * another with the selected session for its independent override.
 */
export function QuotaRecoveryControls({ session }: { session?: QuotaRecoverySession }) {
  const [globalSetting, setGlobalSetting] = React.useState<WaitForQuotaSettings>();
  const [harnessSettings, setHarnessSettings] = React.useState<Partial<Record<string, WaitForQuotaSettings>>>({});
  const [sessionSetting, setSessionSetting] = React.useState<WaitForQuotaSettings>();
  const [loading, setLoading] = React.useState(true);
  const [saving, setSaving] = React.useState<string>();
  const [error, setError] = React.useState<string>();

  const refreshSettings = React.useCallback(async () => {
    setLoading(true);
    setError(undefined);
    try {
      if (session) {
        setSessionSetting(await readWaitForQuota({ kind: "session", session }));
      } else {
        const [global, ...harnessResults] = await Promise.all([
          readWaitForQuota({ kind: "global" }),
          ...QUOTA_RECOVERY_HARNESSES.map((harness) => readWaitForQuota({ kind: "harness", harness })),
        ]);
        setGlobalSetting(global);
        setHarnessSettings(Object.fromEntries(QUOTA_RECOVERY_HARNESSES.map((harness, index) => [harness, harnessResults[index]!] as const)));
      }
    } catch {
      setError("Не удалось загрузить настройку ожидания квоты. Попробуйте обновить её ещё раз.");
    } finally {
      setLoading(false);
    }
  }, [session?.harness, session?.id, session?.cwd]);

  React.useEffect(() => { void refreshSettings(); }, [refreshSettings]);

  const save = async (scope: WaitForQuotaScope, key: string, value: boolean | null, fallbackForQuota?: boolean | null) => {
    setSaving(key);
    setError(undefined);
    try {
      const saved = await writeWaitForQuota(scope, value, fallbackForQuota);
      if (scope.kind === "global") setGlobalSetting(saved);
      else if (scope.kind === "harness") setHarnessSettings((current) => ({ ...current, [scope.harness]: saved }));
      else setSessionSetting(saved);
    } catch {
      setError("Не удалось сохранить настройку ожидания квоты.");
    } finally {
      setSaving(undefined);
    }
  };

  if (loading) return <section className="settings-group" aria-label="Восстановление после квоты"><p role="status">Загружаем настройку ожидания квоты…</p></section>;

  if (session) {
    const setting = sessionSetting;
    const overridden = typeof setting?.waitForQuotaOverride === "boolean" || typeof setting?.fallbackForQuotaOverride === "boolean";
    return <fieldset className="settings-group quota-recovery-settings" aria-label="Ожидание восстановления квоты">
      <legend>Восстановление после квоты</legend>
      <p className="settings-help">{UNKNOWN_QUOTA_HELP}</p>
      {setting && <>
        {session.harness !== "codex" && <ModelSwitchToggle setting={setting} label="Автопереключение моделей текущей сессии" disabled={Boolean(saving)}
          onChange={enabled => void save({ kind: "session", session }, "session", setting.waitForQuota, enabled)} />}
        <label className="launch-policy-field"><span>Поведение при исчерпании квоты</span>
          <select aria-label="Политика квоты для текущей сессии" disabled={Boolean(saving)}
            value={quotaRecoveryMode(setting.waitForQuota, session.harness === "codex" ? false : setting.fallbackForQuota === true)}
            onChange={event => { const flags = quotaRecoveryModeFlags(event.target.value as QuotaRecoveryMode); void save({kind:"session",session},"session",flags.waitForQuota,flags.fallbackForQuota); }}>
            {modeOptions(session.harness === "codex")}
          </select></label>
        {session.harness === "codex" && <p className="settings-help">Codex: ожидание исходной модели. Независимая квота запасных моделей не подтверждена.</p>}
        <label className="runtime-toggle-setting timeout-setting">
          <span><strong>Продолжить эту сессию после восстановления квоты</strong>
            <small>Сейчас {setting.waitForQuota ? "включено" : "выключено"}; значение берётся из настройки: {sourceLabel(setting.waitForQuotaSource)}.</small>
          </span>
          <input type="checkbox" role="switch" aria-label="Ожидание квоты для текущей сессии" checked={setting.waitForQuota}
            disabled={Boolean(saving)} onChange={(event) => void save({ kind: "session", session }, "session", event.target.checked)} />
        </label>
        {overridden && <button type="button" className="quiet-button" disabled={Boolean(saving)}
          onClick={() => void save({ kind: "session", session }, "session", null, null)}>Использовать настройку среды</button>}
      </>}
      {error && <p className="autopilot-error" role="alert">{error}</p>}
    </fieldset>;
  }

  return <fieldset className="settings-group quota-recovery-settings" aria-label="Ожидание восстановления квоты">
    <legend>Восстановление после квоты</legend>
    <p className="settings-help">{UNKNOWN_QUOTA_HELP}</p>
    <p className="settings-help">Политики действуют независимо от общего автопродолжения. Сохранённый список запасных моделей сам по себе не включает переключение. Выключение сохраняет его порядок.</p>
    <p className="settings-help">Приоритеты меняются в настройках проекта, в разделе «Приоритет моделей при исчерпании квоты». Проекты без своего порядка наследуют общий список.</p>
    {globalSetting && <ModelSwitchToggle setting={globalSetting} label="Автопереключение моделей по умолчанию" disabled={Boolean(saving)}
      onChange={enabled => void save({ kind: "global" }, "global", globalSetting.waitForQuota, enabled)} />}
    {globalSetting && <label className="runtime-toggle-setting timeout-setting">
      <span><strong>Разрешить ожидание после квоты по умолчанию</strong><small>По умолчанию выключено. Настройки среды и отдельной сессии имеют приоритет.</small></span>
      <input type="checkbox" role="switch" aria-label="Ожидание квоты по умолчанию" checked={globalSetting.waitForQuota}
        disabled={Boolean(saving)} onChange={(event) => void save({ kind: "global" }, "global", event.target.checked)} />
    </label>}
    {globalSetting && <label className="launch-policy-field"><span>Политика квоты по умолчанию</span>
      <select aria-label="Политика квоты по умолчанию" disabled={Boolean(saving)}
        value={quotaRecoveryMode(globalSetting.waitForQuota, globalSetting.fallbackForQuota === true)}
        onChange={event => {const flags=quotaRecoveryModeFlags(event.target.value as QuotaRecoveryMode);void save({kind:"global"},"global",flags.waitForQuota,flags.fallbackForQuota);}}>
        {modeOptions()}
      </select><small>Codex использует только ожидание; список приоритетов хранится отдельно и не включает политику.</small>
    </label>}
    <div className="harness-automation-list" aria-label="Ожидание квоты по средам">
      {QUOTA_RECOVERY_HARNESSES.map((harness) => {
        const setting = harnessSettings[harness];
        return <section className="harness-setting-row" key={harness} aria-label={`Ожидание квоты · ${HARNESS_LABELS[harness]}`}>
          <div><strong>{HARNESS_LABELS[harness]}</strong><small>{setting ? `Переключение: ${setting.fallbackForQuota ? "включено" : "выключено"} · ожидание квоты: ${setting.waitForQuota ? "включено" : "выключено"}` : "Не загружено"}</small>
            {setting && (typeof setting.waitForQuotaOverride === "boolean" || typeof setting.fallbackForQuotaOverride === "boolean") && <button type="button" className="inherit-button" disabled={Boolean(saving)}
              onClick={() => void save({ kind: "harness", harness }, harness, null, null)}>Использовать общую настройку</button>}
          </div>
          {setting && harness !== "codex" && <ModelSwitchToggle setting={setting} label={`Автопереключение моделей · ${HARNESS_LABELS[harness]}`} disabled={Boolean(saving)}
            onChange={enabled => void save({ kind: "harness", harness }, harness, setting.waitForQuota, enabled)} />}
          <label className="launch-policy-field"><span className="sr-only">Политика квоты · {HARNESS_LABELS[harness]}</span>
            <select aria-label={`Политика квоты · ${HARNESS_LABELS[harness]}`} disabled={!setting || Boolean(saving)}
              value={setting ? quotaRecoveryMode(setting.waitForQuota, harness === "codex" ? false : setting.fallbackForQuota === true) : "off"}
              onChange={event => { const flags=quotaRecoveryModeFlags(event.target.value as QuotaRecoveryMode); void save({kind:"harness",harness},harness,flags.waitForQuota,flags.fallbackForQuota); }}>
              {modeOptions(harness === "codex")}
            </select>
          </label>
        </section>;
      })}
    </div>
    {error && <p className="autopilot-error" role="alert">{error}</p>}
  </fieldset>;
}


// This line represents the scanner's current wait policy, not a guaranteed
// future run or an account reset estimate. Never infer it from HTTP 429.
export function quotaStopText(value: unknown, timestamps: readonly (string | undefined)[], now: number, pending: boolean, held: unknown, status: unknown): string | undefined {
  if (typeof status !== "string" || !status || status === "running" || held !== false || pending || !record(value) || value.state !== "waiting_for_quota"
    || typeof value.observedAtMs !== "number" || !Number.isSafeInteger(value.observedAtMs) || value.observedAtMs <= 0
    || now < value.observedAtMs || now - value.observedAtMs >= 120_000) return undefined;
  const at = value.observedAtMs;
  if (timestamps.some(timestamp => typeof timestamp === "string" && Date.parse(timestamp) > at)) return undefined;
  return "Лимит исчерпан. Автопродолжение ждёт обновления лимита.";
}

export function QuotaStopLine({proof, timestamps, pending, held, status}: {proof: unknown; timestamps: readonly (string | undefined)[]; pending: boolean; held: unknown; status: unknown}) {
  const [, refresh] = React.useState(0);
  React.useEffect(() => {
    if (!record(proof) || typeof proof.observedAtMs !== "number" || !Number.isSafeInteger(proof.observedAtMs)) return;
    const delay = proof.observedAtMs + 120_000 - Date.now();
    if (delay <= 0 || delay > 120_000) return;
    const timer = setTimeout(() => refresh(n => n + 1), delay);
    return () => clearTimeout(timer);
  }, [proof]);
  const text = quotaStopText(proof, timestamps, Date.now(), pending, held, status);
  return text ? <p className="settings-help" role="status">{text}</p> : null;
}
