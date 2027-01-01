import * as React from "react";
import { routeModelViolation } from "../project-model-gate.js";
import { isRecoveryModelReference } from "../recovery-model-reference.js";
import { moveFallbackModel } from "./fallback-models-controls.js";
import type { LaunchPolicy, ProjectLaunchRoute } from "./launch-policy-settings.js";

export type CommonProjectRules = Pick<ProjectLaunchRoute, "harnesses" | "models" | "allowedModels" | "deniedModels" | "fallbackModels">;
export type WorkerModelsProject = { parallel?: number; [key: string]: unknown };
export type WorkerModelsSettings = { parallel?: number; projects?: Record<string, WorkerModelsProject> };

export function resetProjectRules(route: ProjectLaunchRoute, common: CommonProjectRules): ProjectLaunchRoute {
  return {
    ...route,
    harnesses: [...common.harnesses],
    models: common.models ? { ...common.models } : undefined,
    allowedModels: common.allowedModels ? [...common.allowedModels] : undefined,
    deniedModels: common.deniedModels ? [...common.deniedModels] : undefined,
    fallbackModels: common.fallbackModels ? Object.fromEntries(Object.entries(common.fallbackModels).map(([key, models]) => [key, [...models]])) : undefined,
  };
}

export function projectParallelValue(settings: WorkerModelsSettings | undefined, project: string): number {
  return settings?.projects?.[project]?.parallel ?? settings?.parallel ?? 5;
}

export function updateProjectParallel(settings: WorkerModelsSettings, project: string, parallel?: number): WorkerModelsSettings {
  const projects = { ...(settings.projects ?? {}) };
  const current = { ...(projects[project] ?? {}) };
  if (parallel === undefined) delete current.parallel;
  else current.parallel = parallel;
  projects[project] = current;
  return { ...settings, projects };
}

export function useProjectParallelSettings() {
  const [settings, setSettings] = React.useState<WorkerModelsSettings>();
  const [known, setKnown] = React.useState<Record<string, { folder?: string | null }>>({});
  const [saving, setSaving] = React.useState(false);
  React.useEffect(() => {
    let active = true;
    void fetch("/api/settings/worker-models").then(async response => {
      if (!response.ok) throw new Error("worker models unavailable");
      const answer = await response.json();
      if (active) { setSettings(answer.models); setKnown(answer.knownProjects ?? {}); }
    }).catch(() => {});
    return () => { active = false; };
  }, []);
  const update = React.useCallback((project: string, parallel?: number) => {
    setSettings(current => {
      if (!current) return current;
      const next = updateProjectParallel(current, project, parallel);
      setSaving(true);
      void fetch("/api/settings/worker-models", {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(next),
      }).finally(() => setSaving(false));
      return next;
    });
  }, []);
  const lists: KnownProjectList[] = Object.entries({ ...known, ...(settings?.projects ?? {}) })
    .map(([name, item]) => ({ name, folder: typeof item?.folder === "string" && item.folder.trim() ? item.folder : known[name]?.folder ?? null }));
  return {
    lists,
    common: settings?.parallel ?? 5,
    parallel: (project: string) => projectParallelValue(settings, project),
    hasOwn: (project: string) => settings?.projects?.[project]?.parallel !== undefined,
    update,
    reset: (project: string) => update(project),
    saving,
  };
}

const normalize = (values: string[] | undefined) => [...(values ?? [])].map((value) => value.trim()).filter(Boolean).sort();
const ruleMap = (value: Record<string, string> | undefined) =>
  Object.fromEntries(Object.entries(value ?? {}).sort(([left], [right]) => left.localeCompare(right)).map(([key, model]) => [key, model.trim()]));
const ruleLists = (value: Record<string, string[]> | undefined) =>
  Object.fromEntries(Object.entries(value ?? {}).sort(([left], [right]) => left.localeCompare(right)).map(([key, models]) => [key, [...models].map((model) => model.trim()).filter(Boolean).sort()]));

export function projectHasOwnRules(route: ProjectLaunchRoute, common: CommonProjectRules): boolean {
  const own = {
    harnesses: normalize(route.harnesses),
    models: ruleMap({ ...(common.models ?? {}), ...(route.models ?? {}) }),
    allowedModels: normalize(route.allowedModels ?? common.allowedModels),
    deniedModels: normalize(route.deniedModels ?? common.deniedModels),
    fallbackModels: ruleLists({ ...(common.fallbackModels ?? {}), ...(route.fallbackModels ?? {}) }),
  };
  const base = {
    harnesses: normalize(common.harnesses),
    models: ruleMap(common.models),
    allowedModels: normalize(common.allowedModels),
    deniedModels: normalize(common.deniedModels),
    fallbackModels: ruleLists(common.fallbackModels),
  };
  return JSON.stringify(own) !== JSON.stringify(base);
}

function pluralCount(count: number, one: string, few: string, many: string): string {
  const mod10 = count % 10;
  const mod100 = count % 100;
  if (mod10 === 1 && mod100 !== 11) return one;
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) return few;
  return many;
}

export function chatCountLabel(count: number): string {
  return count + " " + pluralCount(count, "чат", "чата", "чатов");
}

/** A shared list of items and the folder it works in. */
export type KnownProjectList = { name: string; folder?: string | null };
/** One chat, reduced to its folder and its last activity. */
export type ChatFolderFact = { cwd: string; lastActivity: string };
/** One row of the list of the projects. */
export type ProjectRow = { project: string; name: string; lists: string[]; chatCount: number; lastActivity: string; hasRule: boolean };

const trimFolder = (path: string) => path.trim().replace(/\/+$/, "");
const holds = (folder: string, cwd: string) => cwd === folder || cwd.startsWith(`${folder}/`);
const time = (iso: string) => { const value = Date.parse(iso); return Number.isFinite(value) ? value : 0; };

/**
 * The projects the herder knows: the folders of the own rules, of the shared
 * lists and of the chats, once each. A chat belongs to the deepest folder that
 * holds it; a chat outside every known folder makes its folder a project.
 */
export function projectRows({ ruleFolders, lists, chats, aliases = {} }: {
  ruleFolders: string[];
  lists: KnownProjectList[];
  chats: ChatFolderFact[];
  aliases?: Record<string, string[]>;
}): ProjectRow[] {
  const rules = new Set(ruleFolders.map(trimFolder).filter(Boolean));
  const folders = new Set([...rules, ...lists.map((list) => trimFolder(list.folder ?? "")).filter(Boolean)]);
  const cwds = chats.map((chat) => ({ ...chat, cwd: trimFolder(chat.cwd) })).filter((chat) => chat.cwd);
  for (const chat of cwds) if (![...folders].some((folder) => holds(folder, chat.cwd))) folders.add(chat.cwd);
  const owner = (cwd: string) => [...folders].filter((folder) => holds(folder, cwd)).sort((a, b) => b.length - a.length)[0];
  return [...folders].map((project) => {
    const own = cwds.filter((chat) => owner(chat.cwd) === project);
    const names = lists.filter((list) => trimFolder(list.folder ?? "") === project).map((list) => list.name);
    const alias = (aliases[project] ?? []).map((item) => item.trim()).find(Boolean);
    const lastActivity = own.reduce((last, chat) => time(chat.lastActivity) > time(last) ? chat.lastActivity : last, "");
    return {
      project,
      name: names.join(", ") || alias || project.split("/").filter(Boolean).pop() || project,
      lists: names,
      chatCount: own.length,
      lastActivity,
      hasRule: rules.has(project),
    };
  }).sort((a, b) => time(b.lastActivity) - time(a.lastActivity) || b.chatCount - a.chatCount || a.name.localeCompare(b.name, "ru"));
}

/** The muted line of a project row: «3 чата · 5 минут назад»; nothing while the chats are not known. */
export function projectRowSub(chatCount: number, when: string, known = true): string {
  if (!known) return "";
  return chatCount > 0 ? [chatCountLabel(chatCount), when].filter(Boolean).join(" · ") : "Нет недавних чатов";
}

/** The muted line of the row of the common rules. */
export function commonRulesText(environments: string[], parallel: number): string {
  const list = environments.length > 0 ? environments.join(", ") : "Ни одна среда не разрешена";
  return `${list} · до ${parallel} ${pluralCount(parallel, "дела", "дел", "дел")} одновременно`;
}

/** The one sentence of a failed load: the reason once, one full stop. */
export function projectsLoadNotice(error: string): string {
  const reason = error.trim().replace(/[.\s]+$/, "");
  const tail = /обновите страницу/i.test(reason) ? "" : " Обновите страницу.";
  return `Правила проектов не загрузились, поэтому их пока нельзя менять: ${reason}.${tail}`;
}

/** Priority references only: the model catalog and project permissions stay authoritative. */
export function ProjectModelPriorities({ project, route, policy, catalog, fallbackHarnesses, disabled, onChange }: {
  project: string;
  route: ProjectLaunchRoute;
  policy: LaunchPolicy;
  catalog: Record<string, string[]>;
  fallbackHarnesses: ReadonlySet<string>;
  disabled?: boolean;
  onChange: (route: ProjectLaunchRoute) => void;
}) {
  const harnesses = route.harnesses.filter(harness => fallbackHarnesses.has(harness));
  if (!harnesses.length) return null;
  return <section className="projects-field" aria-label={`Автопереключение моделей проекта ${project}`}>
    <strong>Приоритет моделей при исчерпании квоты</strong>
    <p className="settings-help">Включатель находится в «Автопродолжение → Автопереключение моделей». Здесь задаётся порядок уже доступных моделей. Разрешения проекта действуют на каждую попытку; новая модель в реестре не создаётся.</p>
    {harnesses.map(harness => {
      const override = route.fallbackModels?.[harness];
      const inherited = override === undefined;
      const models = override ?? policy.fallbackModels?.[harness] ?? [];
      const available = [...new Set([...(catalog[harness] ?? []), ...(route.allowedModels ?? [])])]
        .filter(model => isRecoveryModelReference(model) && !routeModelViolation(route, model) && !models.includes(model));
      const change = (next?: string[]) => {
        const fallbackModels = { ...route.fallbackModels };
        if (next === undefined) delete fallbackModels[harness];
        else fallbackModels[harness] = next;
        // Explicit {} clears the override; omission belongs to legacy editors.
        onChange({ ...route, fallbackModels });
      };
      return <div key={harness}>
        <label className="runtime-toggle-setting"><span>{harness}: использовать общий порядок</span>
          <input type="checkbox" checked={inherited} disabled={disabled} aria-label={`Общий порядок моделей ${harness} проекта ${project}`}
            onChange={event => change(event.target.checked ? undefined : [...models])} />
        </label>
        <ol className="projects-model-list" aria-label={`Порядок моделей ${harness} проекта ${project}`}>
          {models.length === 0 && <li className="settings-help">{inherited ? "Общий список пуст — переключаться не на что." : "Порядок пуст — для этого проекта переключение выключено."}</li>}
          {models.map((model, index) => {
            const blocked = routeModelViolation(route, model);
            return <li key={model} className="projects-model-item">
              <span><code>{model}</code>{blocked && <small className="autopilot-error">Модель не разрешена проектом и будет пропущена.</small>}</span>
              <div>
                <button type="button" className="quiet-button" disabled={disabled || inherited || index === 0}
                  aria-label={`Повысить приоритет ${model} в ${harness}`} onClick={() => change(moveFallbackModel(models, index, -1))}>↑</button>
                <button type="button" className="quiet-button" disabled={disabled || inherited || index === models.length - 1}
                  aria-label={`Понизить приоритет ${model} в ${harness}`} onClick={() => change(moveFallbackModel(models, index, 1))}>↓</button>
                <button type="button" className="quiet-button" disabled={disabled || inherited}
                  aria-label={`Убрать ${model} из порядка ${harness}`} onClick={() => change(models.filter(value => value !== model))}>Убрать</button>
              </div>
            </li>;
          })}
        </ol>
        {!inherited && <label className="launch-policy-field"><span>Выбрать следующую разрешённую модель</span>
          <select value="" disabled={disabled || models.length >= 8 || available.length === 0}
            aria-label={`Добавить в порядок моделей ${harness} проекта ${project}`}
            onChange={event => { if (event.target.value) change([...models, event.target.value]); }}>
            <option value="">{available.length ? "Выберите из существующего каталога" : "Нет других разрешённых моделей"}</option>
            {available.map(model => <option key={model} value={model}>{model}</option>)}
          </select>
        </label>}
      </div>;
    })}
  </section>;
}
