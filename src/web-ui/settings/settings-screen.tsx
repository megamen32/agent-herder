import { createApi, PageFrame, pagePath } from "../codex-navigation.js";
import React from "react";

import { ProjectsSettings } from "../projects-settings.js";
import {
  baseVersions,
  loadSettings,
  loadSettingsAudit,
  recordValue,
  recordsOf,
  rollbackSetting,
  saveSettings,
  touchesCommonSettings,
  type SettingsAuditRecord,
  type SettingsChanges,
  type SettingsRecord,
  type SettingsView,
} from "./settings-client.js";
import { StopControl } from "./stop-control.js";
import { OwnerNoticesSection } from "./owner-notices-section.js";
import { ExtensionHooks } from "./extension-hooks.js";
import { ConnectionsSection } from "./connections-section.js";
import { McpConnectionSection } from "./mcp-connection-section.js";
import { DeepSeekPace, IndexingSection } from "./indexing-section.js";
import { RuntimeSection } from "./runtime-section.js";
import { LessonsSection, WorkerModelsSection } from "./worker-models.js";
import { HarnessRuntimeSection } from "./harness-runtime-section.js";
import { ProjectsSection } from "./projects-section.js";
import { FleetConfirmation } from "./fleet-confirmation.js";
import { CommonSettingsSection } from "./common-settings-section.js";
import "./settings.css";
import "./settings-polish.css";

/**
 * The screen of the settings of the herder.
 *
 * The screen shows what the owner needs: the values of the settings of the
 * product, the state of their application, the journal of the changes and the
 * way back. A secret is never shown: the owner types it once and the screen
 * keeps only the fact that it is set and its fingerprint.
 *
 * The first tab is «Настройки»: every setting of the product is in one
 * place, and the general switch of the optional hooks of the herder comes
 * first, because it is the switch that decides whether the herder gets in the
 * way of the work at all. The second tab is the screen of the Projects
 * contour; the herder does not touch it, it only gives it a place.
 */

export type SettingsTab = "settings" | "harnesses" | "skills" | "projects";

/**
 * The one line that says how the state of a setting is in effect.
 *
 * The state itself is one word — «Записано», «Применено», «Применено
 * частично», «Узел недоступен» — and the application is one line. The two say
 * different things, so the screen never repeats one of them twice.
 */
/** The short guide, kept true by a catalogue test (docs/guide.ru.md). */
export const GUIDE_URL = "https://github.com/megamen32/agent-herder/blob/main/docs/guide.ru.md";

export function applicationText(confirmed: { state: string; applyMode: string; requiresRestart: boolean }): string {
  if (confirmed.state === "Применено") return "работает сейчас";
  if (confirmed.applyMode === "после перезапуска") return "применится после перезапуска";
  if (confirmed.applyMode === "к новым задачам") return "применится к новым задачам";
  return "применится сразу";
}

/** The state of a setting, colored by its meaning in both themes. */
export function stateClass(state: string): string {
  const base = "herder-settings-state";
  if (state === "Применено") return `${base} herder-settings-state-applied`;
  if (state === "Узел недоступен") return `${base} herder-settings-state-unreachable`;
  if (state === "Применяется") return `${base} herder-settings-state-running`;
  return `${base} herder-settings-state-pending`;
}

/** The routes of the projects of the launch policy, as the policy names them. */
export function projectRoutes(policy: unknown): Array<{ project: string; profileId?: string }> {
  if (!policy || typeof policy !== "object") return [];
  const routes = (policy as Record<string, unknown>).projectRoutes;
  if (!Array.isArray(routes)) return [];
  return routes.map((route) => {
    const record = (route ?? {}) as Record<string, unknown>;
    const project = typeof record.project === "string" ? record.project : "маршрут без имени";
    const profileId = typeof record.profileId === "string" && record.profileId.trim() ? record.profileId.trim() : undefined;
    return { project, ...(profileId ? { profileId } : {}) };
  });
}

const buildLeaseWarning = (view: SettingsView): string | undefined =>
  (view as SettingsView & { buildLeaseWarning?: string }).buildLeaseWarning;

export function SettingsScreen({
  tab,
  onTabChange,
  onOpenLaunchSettings,
  onOpenAutomationSettings,
}: {
  tab: SettingsTab;
  onTabChange: (tab: SettingsTab) => void;
  onOpenLaunchSettings: () => void;
  onOpenAutomationSettings: (section: "autopilot" | "autocontinue" | "launch-policy") => void;
}): React.ReactElement {
  const [connecting, setConnecting] = React.useState(false);
  React.useEffect(() => { if (tab !== "settings") setConnecting(false); }, [tab]);
  const current = connecting && tab === "settings" ? "connection" : tab;
  if (tab === "skills") return <PageFrame section="skills">
    <nav className="page-actions" aria-label="На этой странице">
      <a className="btn" href="#extension-hooks">Хуки</a>
      <a className="btn" href="#extension-skills">Скиллы и MCP-серверы</a>
    </nav>
    <ExtensionHooks />
    <div id="extension-skills" className="extension-stack"><SkillsSection /></div>
  </PageFrame>;
  return (
    <PageFrame section={tab === "projects" ? "projects" : "settings"}>
    {tab === "projects" ? <ProjectsSettings onOpenLaunchSettings={onOpenLaunchSettings} /> :
    <section className="herder-settings-page" aria-label="Настройки">
      <div className="tabs" role="tablist" aria-label="Разделы настроек">
        {([['settings', 'Раздача дел'], ['harnesses', 'Среды'], ['connection', 'Подключение']] as const).map(([key, label]) =>
          <button key={key} type="button" role="tab" aria-selected={current === key} onClick={() => {
            setConnecting(key === 'connection');
            onTabChange(key === 'connection' ? 'settings' : key);
          }}>{label}</button>)}
      </div>
      <div className="herder-settings-panel" role="tabpanel">
        {current === 'harnesses' && <HarnessRuntimeSection />}
        {current === 'connection' && <McpConnectionSection />}
        {current === 'settings' && <>
          <WorkerModelsSection />
          <div className="herder-settings-actions">
            <a className="btn" href={pagePath("autopilot")}>Автопилот</a>
            <a className="btn" href={pagePath("autocontinue")}>Автопродолжение</a>
            <a className="btn" href={pagePath("launch-policy")}>Запуск чатов</a>
            <a className="btn" href={GUIDE_URL} target="_blank" rel="noopener noreferrer">Что умеет пастух</a>
          </div>
          <details className="card"><summary>Подробности</summary>
            <LessonsSection /><DeepSeekPace /><IndexingSection />
            <HerderSettings onOpenLaunchSettings={onOpenLaunchSettings} />
          </details>
        </>}
      </div>
    </section>}
    </PageFrame>
  );
}

/** The settings of the herder itself. */
export function HerderSettings({ onOpenLaunchSettings }: { onOpenLaunchSettings: () => void }): React.ReactElement {
  const [view, setView] = React.useState<SettingsView | null>(null);
  const [audit, setAudit] = React.useState<SettingsAuditRecord[]>([]);
  const [drafts, setDrafts] = React.useState<Record<string, string>>({});
  const [secretDrafts, setSecretDrafts] = React.useState<Record<string, string>>({});
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [notice, setNotice] = React.useState<string | null>(null);
  const [difference, setDifference] = React.useState<string | null>(null);
  // The round of the delivery of the common settings: it changes when the
  // owner changes a common setting, and the section of the common settings
  // asks the fleet to take the new document and shows who applied it.
  const [delivery, setDelivery] = React.useState(0);

  const reload = React.useCallback(async () => {
    try {
      const [settings, journal] = await Promise.all([loadSettings(), loadSettingsAudit(50)]);
      setView(settings);
      setAudit(journal);
      setError(null);
    } catch (cause) {
      setError((cause as Error).message);
    }
  }, []);

  // The screen reads only the settings and the journal: nothing here starts
  // an executor of the herder.
  React.useEffect(() => { void reload(); }, [reload]);

  const envRecords = view ? recordsOf(view, "herder.env") : [];
  const nodeRecords = view ? recordsOf(view, "node-config") : [];

  const save = async (changes: SettingsChanges, ids: string[]): Promise<void> => {
    if (!view) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    setDifference(null);
    const result = await saveSettings(
      ids.length > 0 ? { ...changes, baseVersion: baseVersions(view, ids) } : changes,
      view.etag,
    );
    setBusy(false);
    if (!result.ok) {
      setError(result.error);
      if (result.difference?.length) {
        setDifference(result.difference
          .map((item) => `${item.id}: было версии ${item.baseVersion}, стало ${item.currentVersion}${item.changedBy ? ` (${item.changedBy})` : ""}`)
          .join("; "));
      }
      await reload();
      return;
    }
    setView(result.view);
    // The value of a secret leaves the form with the answer: it is never
    // kept in the state of the screen.
    setSecretDrafts({});
    // A common setting changed: the fleet is asked to take the new document
    // and the answer of the nodes is the confirmation of the delivery. The
    // panel never says "применено" on its own.
    const common = touchesCommonSettings(view, ids);
    setNotice(buildLeaseWarning(result.view) ?? (common
      ? "Записано. Доставка общих настроек на узлы — в блоке «Общие настройки флота»."
      : "Записано."));
    if (common) setDelivery((value) => value + 1);
    await reload();
  };

  const saveEnvironment = async (): Promise<void> => {
    const environment: Record<string, string | null> = {};
    const ids: string[] = [];
    for (const [key, value] of Object.entries(drafts)) {
      environment[key] = value;
      ids.push(`herder.env/${key}`);
    }
    for (const [key, value] of Object.entries(secretDrafts)) {
      if (!value) continue;
      environment[key] = value;
      ids.push(`herder.env/${key}`);
    }
    if (Object.keys(environment).length === 0) return;
    await save({ environment }, ids);
    setDrafts({});
  };

  const revokeSecret = async (key: string): Promise<void> => {
    await save({ secrets: { [key]: { operation: "revoke" } } }, []);
  };

  const checkSecret = async (key: string, fingerprint?: string): Promise<void> => {
    if (!view) return;
    const result = await saveSettings({ secrets: { [key]: { operation: "check", ...(fingerprint ? { fingerprint } : {}) } } }, view.etag);
    if (!result.ok) {
      setError(result.error);
      return;
    }
    const body = result.view as unknown as { results?: Record<string, { state?: string; matches?: boolean; expired?: boolean }> };
    const check = body.results?.[key];
    setNotice(check
      ? `Проверка ${key}: ${check.state === "ok" ? "тот же ключ, что вы видели" : check.state === "expired" ? "срок истёк" : check.state === "changed" ? "ключ изменился" : "ключ не задан"}`
      : "Проверка выполнена.");
    await reload();
  };

  const rollback = async (record: SettingsAuditRecord): Promise<void> => {
    if (!view) return;
    const result = await rollbackSetting(record.entity, record.key, view.etag);
    if (!result.ok) {
      setError(result.error);
      await reload();
      return;
    }
    setView(result.view);
    setNotice(buildLeaseWarning(result.view) ?? `Откат выполнен: ${record.key}`);
    await reload();
  };

  if (!view) {
    return (
      <div className="herder-settings-content">
        <div className="herder-settings-block">
          {error ? <p className="herder-settings-error" role="alert">{error}</p> : <p className="herder-settings-hint">Читаю настройки…</p>}
        </div>
      </div>
    );
  }

  return (
    <div className="herder-settings-content">
      {error ? <p className="herder-settings-error" role="alert">{error}</p> : null}
      {difference ? <p className="herder-settings-notice" role="status">Разница: {difference}</p> : null}
      {notice ? <p className="herder-settings-notice" role="status">{notice}</p> : null}

      <section className="herder-settings-block" aria-label="Переменные продукта herder">
        <h2>Переменные продукта herder</h2>
        <p className="herder-settings-hint">
          Источник — {view.environment.path}. {view.environment.applies ?? ""}
        </p>
        <table className="herder-settings-table">
          <thead>
            <tr><th>Настройка</th><th>Значение</th><th>Состояние</th><th>Действия</th></tr>
          </thead>
          <tbody>
            {envRecords.map((record) => {
              const key = record.id.slice("herder.env/".length);
              const secret = record.desired.value === null && record.desired.fingerprint !== undefined;
              // A common setting is changed here once and reaches every node
              // that takes the common settings.
              const common = (view.commonSettings?.keys ?? []).includes(key);
              return (
                <tr key={record.id}>
                  <td>
                    <strong>{record.humanName}</strong>
                    {common ? <span className="herder-settings-badge">общая настройка</span> : null}
                    <span className="herder-settings-action">{record.action}</span>
                    <details className="herder-settings-details">
                      <summary>Технические подробности</summary>
                      <code>{record.id}</code> · область {record.scope.kind} · источник {record.source} · ревизия {record.desired.desired_revision} · в силе{" "}
                        {record.confirmed.applied_revision === null ? "не подтверждена, ждёт перезапуска" : record.confirmed.applied_revision}
                    </details>
                  </td>
                  <td>
                    {key === "BUILD_LEASE_ENABLED" ? (
                      <label className="herder-settings-switch">
                        <input
                          type="checkbox"
                          checked={!["0", "off", "no", "false"].includes((drafts[key] ?? recordValue(record)).trim().toLowerCase())}
                          onChange={(event) => setDrafts((previous) => ({ ...previous, [key]: event.target.checked ? "1" : "0" }))}
                          aria-label={`${record.humanName}: включено`}
                        />
                        {!["0", "off", "no", "false"].includes((drafts[key] ?? recordValue(record)).trim().toLowerCase()) ? "включено" : "выключено"}
                      </label>
                    ) : secret ? (
                      <span className="herder-settings-secret">
                        {record.desired.fingerprint ? `задан · ${record.desired.fingerprint}` : "не задан"}
                      </span>
                    ) : (
                      <input
                        className="herder-settings-input"
                        value={drafts[key] ?? recordValue(record)}
                        onChange={(event) => setDrafts((previous) => ({ ...previous, [key]: event.target.value }))}
                        aria-label={`${record.humanName}: значение`}
                      />
                    )}
                  </td>
                  <td>
                    <span className={stateClass(record.confirmed.state)}>{record.confirmed.state}</span>
                    <span className="herder-settings-hint">{applicationText(record.confirmed)}</span>
                    {record.changedBy ? <span className="herder-settings-hint">{record.changedBy} · {record.changedAt}</span> : null}
                  </td>
                  <td className="herder-settings-actions">
                    {secret ? (
                      <>
                        <input
                          type="password"
                          className="herder-settings-input"
                          autoComplete="new-password"
                          value={secretDrafts[key] ?? ""}
                          onChange={(event) => setSecretDrafts((previous) => ({ ...previous, [key]: event.target.value }))}
                          placeholder="новое значение"
                          aria-label={`${record.humanName}: новое значение`}
                        />
                        <button type="button" className="herder-settings-button" disabled={busy || !secretDrafts[key]} onClick={() => { void saveEnvironment(); }}>Заменить</button>
                        <button type="button" className="herder-settings-button" disabled={busy} onClick={() => { void checkSecret(key, record.desired.fingerprint); }}>Проверить</button>
                        <button type="button" className="herder-settings-button" disabled={busy} onClick={() => { void revokeSecret(key); }}>Отозвать</button>
                      </>
                    ) : (
                      <>
                        <button type="button" className="herder-settings-button" disabled={busy || !(key in drafts)} onClick={() => { void saveEnvironment(); }}>Сохранить</button>
                      </>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </section>

      <section className="herder-settings-block" aria-label="Конфигурация узла">
        <h2>Конфигурация узла</h2>
        <p className="herder-settings-hint">
          {view.fleetNode.present
            ? `Файл узла: ${view.fleetNode.path}. Идентичность узла и отпечаток источника — параметры запуска, формой не меняются.`
            : `Узла нет: ${view.fleetNode.note ?? view.fleetNode.path}`}
        </p>
        <table className="herder-settings-table">
          <thead>
            <tr><th>Настройка</th><th>Значение</th><th>Состояние</th></tr>
          </thead>
          <tbody>
            {nodeRecords.map((record) => (
              <tr key={record.id}>
                <td>
                  <strong>{record.humanName}</strong>
                  <span className="herder-settings-action">{record.action}</span>
                </td>
                <td><code>{recordValue(record)}</code></td>
                <td>
                  <span className={stateClass(record.confirmed.state)}>{record.confirmed.state}</span>
                  <span className="herder-settings-hint">{applicationText(record.confirmed)}</span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>

      <section className="herder-settings-block" aria-label="Политика запуска">
        <h2>Политика запуска</h2>
        {view.launchPolicy.state === "valid" ? (
          <>
            <p className="herder-settings-hint">
              Политика живёт в своём разделе и меняется там: {view.launchPolicy.write ?? view.launchPolicy.endpoint}
            </p>
            <table className="herder-settings-table">
              <thead>
                <tr><th>Параметр</th><th>Значение</th></tr>
              </thead>
              <tbody>
                {Object.entries((view.launchPolicy.policy ?? {}) as Record<string, unknown>).map(([key, value]) => (
                  <tr key={key}>
                    <td><code>{key}</code></td>
                    <td><code>{typeof value === "object" ? JSON.stringify(value) : String(value)}</code></td>
                  </tr>
                ))}
              </tbody>
            </table>
            {projectRoutes(view.launchPolicy.policy).length ? (
              <table className="herder-settings-table">
                <thead>
                  <tr><th>Маршрут проекта</th><th>Профиль ИИ</th></tr>
                </thead>
                <tbody>
                  {projectRoutes(view.launchPolicy.policy).map((route) => (
                    <tr key={route.project}>
                      <td>{route.project}</td>
                      <td>
                        {route.profileId ? (
                          <>
                            <code>{route.profileId}</code>{" "}
                            {/* The profile lives in the herder: the link opens
                                it here instead of editing it in two places. */}
                            <a href="#herder-projects">Открыть профиль в BezHarness</a>
                          </>
                        ) : (
                          <span>профиль не назван</span>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
          </>
        ) : (
          <div className="herder-settings-not-configured">
            <p>Политика запуска на этом узле не настроена.</p>
            {/* The reason of the absence is named: an empty state that looks
                like a finished answer is not an answer. */}
            <p className="herder-settings-hint">
              Состояние: {view.launchPolicy.state}
              {view.launchPolicy.error ? ` — ${view.launchPolicy.error}` : ""}
            </p>
            <button type="button" className="herder-settings-button" onClick={onOpenLaunchSettings}>
              Настройки запуска новых сессий →
            </button>
          </div>
        )}
      </section>

      <ProjectsSection view={view} onSave={save} />
      <RuntimeSection />
      <ConnectionsSection />
      <StopControl />

      <CommonSettingsSection delivery={delivery} />

      <OwnerNoticesSection />

      <FleetConfirmation />

      <section className="herder-settings-block" aria-label="Журнал изменений">
        <h2>Журнал изменений</h2>
        <button type="button" className="herder-settings-button" onClick={() => { void reload(); }}>Обновить журнал</button>
        <table className="herder-settings-table">
          <thead>
            <tr><th>Когда</th><th>Кто</th><th>Что</th><th>Действие</th></tr>
          </thead>
          <tbody>
            {audit.map((record) => (
              <tr key={record.id}>
                <td>{record.at}</td>
                <td>{record.actor}</td>
                <td>
                  <code>{record.key}</code>
                  <span className="herder-settings-hint">
                    {record.kind === "secret"
                      ? ` секрет: ${record.after.configured ? "задан" : "не задан"} · ${record.after.fingerprint ?? "—"}`
                      : ` ${JSON.stringify(record.before.value ?? null)} → ${JSON.stringify(record.after.value ?? null)}`}
                  </span>
                </td>
                <td>
                  <button type="button" className="herder-settings-button" disabled={busy} onClick={() => { void rollback(record); }}>Откатить</button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
    </div>
  );
}

// The cabinet API owns discovery and applies a single write across environments.
export type ExtensionKind = "skill" | "mcp";
type ExtensionState = "on" | "off" | "mixed";
type ExtensionPlaceState = "on" | "off" | "project";
type ExtensionPlace = {
  instance_ref: string; state: ExtensionPlaceState; source?: string | null; project?: string | null; pending?: boolean;
};
type ExtensionInstance = { instance_ref: string; harness: string; node_ref?: string; error?: string | null };
type ExtensionItem = { kind: ExtensionKind; name: string; description?: string | null; pack?: string | null; places: ExtensionPlace[] };
export type ExtensionInventory = { instances: ExtensionInstance[]; items: ExtensionItem[] };
type ExtensionTarget = { state: "on" | "off"; project?: never } | { state: "project"; project: string };
type ExtensionCommand = ExtensionTarget & { kind: ExtensionKind; names: string[] };
type ExtensionResult = { name: string; code?: string; status?: string; outcome?: string; project?: string; effect?: string };
export type ExtensionAnswer = { instances: Array<ExtensionInstance & { results?: ExtensionResult[] }> };

const extensionTabs = { skill: "Скиллы", mcp: "MCP-серверы" } as const;
const extensionStates = { on: "включено", off: "выключено", mixed: "частично" } as const;
const extensionHarnesses: Record<string, string> = { opencode: "OpenCode", codex: "Codex", claude: "Claude Code", zcode: "ZCode" };
const extensionRef = (instance?: ExtensionInstance) => instance ? extensionHarnesses[instance.harness] ?? instance.harness : "Неизвестная среда";
const extensionWhere = (instance?: ExtensionInstance) => [extensionRef(instance), instance?.node_ref].filter(Boolean).join(" · ");

const extensionInventory = createApi();

export function extensionView(data: ExtensionInventory, kind: ExtensionKind, query: string) {
  const byId = new Map(data.instances.map(instance => [instance.instance_ref, instance]));
  const search = query.trim().toLowerCase();
  const groups = new Map<string, ExtensionItem[]>();
  const counts = { skill: 0, mcp: 0 };
  for (const item of data.items) {
    counts[item.kind]++;
    if (item.kind !== kind) continue;
    const id = kind === "skill" && item.pack ? `pack:${item.pack}` : `item:${item.name}`;
    groups.set(id, [...(groups.get(id) ?? []), item]);
  }
  const describe = (id: string, title: string, items: ExtensionItem[]) => {
    const places = items.flatMap(item => item.places);
    const all = (state: ExtensionPlaceState) => places.every(place => !place.pending && place.state === state);
    const state: ExtensionState = all("off") ? "off" : all("on") ? "on" : "mixed";
    const details = places.map(place => ({
      where: extensionWhere(byId.get(place.instance_ref)),
      state: place.pending ? "применено не полностью"
        : place.state === "project" ? "только в проекте" : extensionStates[place.state],
      project: place.project,
      source: place.source,
    }));
    return { id, title, items, state, details,
      harnesses: [...new Set(places.map(place => extensionRef(byId.get(place.instance_ref))))].sort().join(", ") };
  };
  const order = (a: ReturnType<typeof describe>, b: ReturnType<typeof describe>) =>
    Number(a.state === "off") - Number(b.state === "off") || a.title.localeCompare(b.title, "ru");
  const totals = { on: 0, off: 0, mixed: 0 };
  const rows = [...groups].flatMap(([id, items]) => {
    const packed = id.startsWith("pack:");
    const row = describe(id, packed ? id.slice(5) : items[0].name, items);
    totals[row.state]++;
    const members = items.map(item => describe(`item:${item.name}`, item.name, [item]));
    const matches = (item: ReturnType<typeof describe>) =>
      [item.title, item.harnesses, ...(item.items.length === 1 ? [item.items[0].description] : [])]
        .some(text => text?.toLowerCase().includes(search));
    const children = packed ? members.filter(member => matches(row) || matches(member)).sort(order) : [];
    return matches(row) || children.length ? [{ ...row, children, packed }] : [];
  }).sort(order);
  const unavailable = [...new Set(data.instances.filter(instance => instance.error).map(extensionRef))];
  return { rows, counts, totals, unavailable };
}

export function extensionCommand(kind: ExtensionKind, rows: Array<{ items: ExtensionItem[] }>, target: ExtensionTarget): ExtensionCommand {
  return { kind, names: [...new Set(rows.flatMap(row => row.items.map(item => item.name)))], ...target };
}

export function previewExtensionSwitch(data: ExtensionInventory, command: ExtensionCommand): ExtensionInventory {
  return { ...data, items: data.items.map(item => item.kind === command.kind && command.names.includes(item.name)
    ? { ...item, places: item.places.map(place => ({ ...place,
      state: command.state, project: command.project ?? null, pending: false,
      source: (place.project ?? null) === (command.project ?? null) ? place.source : undefined,
    })) } : item) };
}

export function settleExtensionSwitch(
  data: ExtensionInventory, command: ExtensionCommand, answer?: ExtensionAnswer, observed?: ExtensionInventory,
) {
  const preview = previewExtensionSwitch(data, command);
  const issues = new Map<string, string[]>();
  let needsRead = false;
  const instances = new Map((Array.isArray(answer?.instances) ? answer.instances : []).map(instance => [instance.instance_ref, instance]));
  const before = new Map(data.instances.map(instance => [instance.instance_ref, instance]));
  const items = data.items.map((item, index) => {
    if (preview.items[index] === item) return item;
    const key = `${item.kind}:${item.name}`;
    const issue = (where: string, text: string) => issues.set(key, [...(issues.get(key) ?? []), `${where}: ${text}`]);
    const placeIds = new Set(item.places.map(place => place.instance_ref));
    const readItem = observed?.items.find(row => row.kind === item.kind && row.name === item.name);
    const matches = (state?: ExtensionPlaceState, project?: string | null) =>
      state === command.state && (project ?? null) === (command.project ?? null);
    const confirmedPlaces = new Map<string, ExtensionPlace>();
    for (const id of new Set([...placeIds, ...instances.keys()])) {
      const instance = instances.get(id);
      const previous = before.get(id);
      const result = instance?.results?.find(receipt => receipt.name === item.name);
      if (!placeIds.has(id) && !result && (!instance?.error || previous?.error)) continue;
      if (!placeIds.has(id) && result?.code === "not_present") continue;
      const where = extensionWhere(instance ?? previous);
      const code = result?.code ?? instance?.error;
      const pending = result?.effect === "pending" || result?.status === "pending";
      if (code === "action_unsupported" || code === "method_not_advertised") {
        issue(where, "эта среда не меняет настройку через пастуха. Проверьте её настройки.");
      } else if (!pending && result?.code && !["not_present", "outcome_unknown"].includes(result.code)) {
        issue(where, "не удалось сохранить настройку. Проверьте настройки среды и обновите список.");
      } else {
        const check = readItem?.places.find(entry => entry.instance_ref === id);
        if (check && !check.pending && matches(check.state, check.project)) {
          confirmedPlaces.set(id, check);
          continue;
        }
        const status = result?.status ?? result?.outcome;
        const state = result?.project || status === "project" ? "project" : status === "disabled" ? "off"
          : ["loaded", "working", "installed"].includes(status ?? "") ? "on" : undefined;
        if (!code && !pending && result?.outcome !== "not_confirmed" && matches(state, result?.project)) {
          const place = preview.items[index].places.find(entry => entry.instance_ref === id);
          if (!observed && (!place || item.places.some(entry => entry.instance_ref === id && entry.state === "project")
            || command.state === "project")) needsRead = true;
          confirmedPlaces.set(id, place ?? { instance_ref: id, state: command.state, project: command.project });
          continue;
        }
        needsRead = true;
        issue(where, pending || check?.pending ? "настройка применена не полностью. Обновите список."
          : instance?.error ? "среда не ответила. Проверьте связь и обновите список."
          : "изменение не подтвердилось. Обновите список.");
      }
    }
    return issues.has(key) ? item : { ...item, places: [...confirmedPlaces.values()] };
  });
  return { data: { ...data, items }, issues, needsRead };
}

async function readExtensionInventory() {
  const data = await extensionInventory<ExtensionInventory>("/api/extensions");
  if (!Array.isArray(data?.items) || !Array.isArray(data?.instances)) throw new Error("invalid_inventory");
  return data;
}

export function writeExtensionSwitch(command: ExtensionCommand, request: ReturnType<typeof createApi> = extensionInventory) {
  return request<ExtensionAnswer>("/api/extensions/switch", { method: "POST", body: JSON.stringify(command) });
}

type ExtensionRow = ReturnType<typeof extensionView>["rows"][number];
type ExtensionControls = {
  checked: ReadonlySet<string>;
  issues: ReadonlyMap<string, string[]>; busy: boolean;
  select: (id: string, checked: boolean) => void;
  change: (command: ExtensionCommand, pack?: boolean) => void;
};

function ExtensionLine({ row, controls }: { row: Omit<ExtensionRow, "children" | "packed"> & Partial<Pick<ExtensionRow, "children" | "packed">>; controls: ExtensionControls }) {
  const { checked, issues, busy, select, change } = controls;
  const { id, title, items, state, details, harnesses, packed, children } = row;
  const primary = items[0];
  const trouble = [...new Set(items.flatMap(item => issues.get(`${item.kind}:${item.name}`) ?? []))];
  return <li data-extension-state={state}>
    <div className="row-top">
      <div className="extension-label">
        <label className="extension-check">
          <input type="checkbox" aria-label={`Выбрать ${title}`} checked={checked.has(id)} disabled={busy}
            onChange={event => select(id, event.target.checked)} />
        </label>
        <div><strong>{title}</strong>{packed && <span className="row-sub"> · Скиллы: {items.length}</span>}
          <div className="row-sub">{harnesses}</div>
        </div>
      </div>
      <button type="button" className="btn" aria-pressed={state === "mixed" ? "mixed" : state === "on"}
        aria-label={`Переключить ${title} во всех средах`} disabled={busy || trouble.length > 0 || items.length > 256}
        onClick={() => change(extensionCommand(primary.kind, [row], { state: state === "off" ? "on" : "off" }), packed)}>
        <span className="extension-switch" aria-hidden="true" />{extensionStates[state]}
      </button>
    </div>
    {!packed && primary.description && <details className="row-sub extension-description">
      <summary><span>{primary.description}</span><span>Описание</span></summary><p>{primary.description}</p>
    </details>}
    {trouble.length > 0 && <div className="notice bad" role="status">{trouble.map(message => <div key={message}>{message}</div>)}</div>}
    {packed && items.length > 256 && <p className="row-sub">В наборе больше 256 скиллов. Переключите скиллы по отдельности.</p>}
    {packed && <details className="row-sub"><summary>Показать скиллы</summary>
      <ul className="rows">{children?.map(child => <ExtensionLine key={child.id} row={child} controls={controls} />)}</ul>
    </details>}
    {!packed && <details className="row-sub"><summary>Подробности</summary>
      <ul>{details.map((place, index) => <li key={`${place.where}:${index}`}>
        {place.where} · {place.state}
        {place.project && <div>Проект: <code>{place.project}</code></div>}
        {place.source && <div>Источник: <code>{place.source}</code></div>}
      </li>)}</ul>
    </details>}
  </li>;
}

export function SkillsSection() {
  const [data, setData] = React.useState<ExtensionInventory>();
  const [kind, setKind] = React.useState<ExtensionKind>("skill");
  const [query, setQuery] = React.useState("");
  const [checked, setChecked] = React.useState<ReadonlySet<string>>(new Set());
  const [issues, setIssues] = React.useState<ReadonlyMap<string, string[]>>(new Map());
  const [readError, setReadError] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const working = React.useRef(false);
  const tabId = React.useId();
  const refresh = React.useCallback(async () => {
    if (working.current) return;
    working.current = true;
    setBusy(true);
    setReadError(false);
    try {
      setData(await readExtensionInventory());
      setIssues(new Map());
    } catch {
      setReadError(true);
    } finally {
      working.current = false;
      setBusy(false);
    }
  }, []);
  React.useEffect(() => { void refresh(); }, [refresh]);

  if (!data) return <section className="card">
    {readError ? <><p className="notice bad">Не удалось загрузить список. Проверьте связь с пастухом.</p>
      <button type="button" className="btn" onClick={refresh}>Обновить список</button></>
      : <p className="notice" role="status">Загружаем список…</p>}
  </section>;

  const view = extensionView(data, kind, query);
  const allRows = query ? extensionView(data, kind, "").rows : view.rows;
  const selection = allRows.flatMap(row => [row, ...row.children]).filter(row => checked.has(row.id));
  const bulk = extensionCommand(kind, selection, { state: "off" });
  const blocked = bulk.names.some(name => issues.has(`${kind}:${name}`));
  const select = (id: string, value: boolean) => setChecked(previous => {
    const next = new Set(previous);
    if (value) next.add(id); else next.delete(id);
    return next;
  });

  const change = async (command: ExtensionCommand, pack?: boolean) => {
    if (working.current || !command.names.length || command.names.length > 256) return;
    working.current = true;
    setBusy(true);
    setData(previewExtensionSwitch(data, command));
    try {
      const answer = await writeExtensionSwitch(command).catch(() => undefined);
      let result = settleExtensionSwitch(data, command, answer);
      if (result.needsRead) {
        // Read back state after a missing receipt. Never send the same write again here.
        const observed = await readExtensionInventory().catch(() => undefined);
        if (observed) result = settleExtensionSwitch(data, command, answer, observed);
      }
      setData(pack && result.issues.size ? data : result.data);
      setIssues(previous => new Map([...previous, ...result.issues]));
      if (!result.issues.size) setChecked(new Set());
    } finally {
      working.current = false;
      setBusy(false);
    }
  };
  const controls = { checked, busy, issues, select, change };
  return <>
    {view.unavailable.length > 0 && <p className="notice wait">Не все места ответили: {view.unavailable.join(", ")}. Записи из остальных мест доступны.</p>}
    <div className="tabs" aria-label="Виды расширений">
      {(Object.keys(extensionTabs) as ExtensionKind[]).map(key => <button key={key} type="button"
        aria-pressed={kind === key} aria-controls={tabId} disabled={busy} onClick={() => {
          setKind(key); setChecked(new Set()); setQuery("");
        }}>{extensionTabs[key]} ({view.counts[key]})</button>)}
    </div>
    <label className="field">Поиск
      <input type="search" value={query} onChange={event => setQuery(event.target.value)} placeholder="Название или описание" />
    </label>
    <div className="tiles">
      {(Object.keys(extensionStates) as ExtensionState[]).map(key => <div className="tile" key={key}>
        <b>{view.totals[key]}</b><span>{extensionStates[key]}</span>
      </div>)}
    </div>
    <section className="card" id={tabId} aria-label={extensionTabs[kind]}>
      <div className="page-actions">
        <button className="btn main" type="button" disabled={!selection.length || bulk.names.length > 256 || busy || blocked}
          onClick={() => void change(bulk)}>Выключить выбранные ({selection.length})</button>
        {issues.size > 0 && <button className="btn" type="button" disabled={busy} onClick={refresh}>Обновить список</button>}
      </div>
      {bulk.names.length > 256 && <p className="row-sub">За раз можно выключить до 256. Снимите часть отметок.</p>}
      {readError && <p className="notice bad">Не удалось обновить список. Проверьте связь с пастухом.</p>}
      {view.rows.length ? <ul className="rows">{view.rows.map(row => <ExtensionLine key={row.id} row={row} controls={controls} />)}</ul>
        : <div className="empty">{query.trim() ? "Ничего не найдено. Попробуйте другой запрос." : "Здесь пока ничего нет."}</div>}
      <p className="row-sub">Выключение не удаляет скилл. Для уже открытых чатов применение не проверено.</p>
    </section>
  </>;
}
