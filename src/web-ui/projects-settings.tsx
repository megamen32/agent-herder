import * as React from "react";
import {
  labelFor,
  incidentModelRoute,
  mergeProjectRouteParts,
  moveProjectRouteHarness,
  normalizeProjectKey,
  removeProjectRouteHarness,
  removeProjectRouteModelList,
  routeInputId,
  sameProjectRoute,
  updateProjectRouteModel,
  updateProjectRouteModelList,
  useHarnessModelCatalog,
  useLaunchPolicyDraft,
  useRuntimeModels,
  type LaunchPolicy,
  type LaunchRuntimeOption,
  type PolicyMergeContext,
  type PolicyMergeResult,
  type ProjectLaunchRoute,
} from "./launch-policy-settings.js";
import { conflictingModelEntries, modelMatchesEntry, routeModelViolation } from "../project-model-gate.js";
import { modelRouteLabel } from "./model-route-label.js";
import {
  MODEL_STATUS_WORDS,
  MODEL_VERDICT_LABELS,
  approvedModelId,
  explainModelListError,
  hasRestrictedProviderToken,
  isRestrictedProjectPath,
  modelCandidates,
  modelVerdict,
  routeStatusLabel,
  unusedListEntries,
  workingModelId,
  type LeafVerdictEntry,
  type LeafVerdictMap,
  type ModelVerdict,
} from "./model-status.js";
import { machineName } from "./fleet/machine-labels.js";
import { ProjectModelPriorities, commonRulesText, projectRowSub, projectRows, projectsLoadNotice, type ChatFolderFact, chatCountLabel, projectHasOwnRules, projectParallelValue, resetProjectRules, updateProjectParallel, useProjectParallelSettings, type CommonProjectRules } from "./project-model-priorities.js";
export { chatCountLabel, projectHasOwnRules, projectParallelValue, resetProjectRules, updateProjectParallel, type CommonProjectRules } from "./project-model-priorities.js";
export { BLOCKED_MODEL_ACTION, hasRestrictedProviderToken } from "./model-status.js";
export { RESTRICTED_PROJECT_ROOTS } from "./model-status.js";
/**
 * Merge the edited project routes into a newer document.
 *
 * Only the parts the operator changed are carried over. The merge is per part:
 * an edit of the model lists of a project does not overwrite a route change
 * that happened elsewhere at the same time, and the other way round. A part
 * both sides changed is a real conflict: the server value survives, the
 * operator's draft stays in the form, and the project is reported.
 */
export function mergeProjectRoutes({ base, fresh, draft, kept }: PolicyMergeContext): PolicyMergeResult {
  const baseRoutes = base.projectRoutes ?? {};
  const freshRoutes = fresh.projectRoutes ?? {};
  const draftRoutes = draft.projectRoutes ?? {};
  const merged: Record<string, ProjectLaunchRoute> = { ...freshRoutes };
  const nextKept: Record<string, ProjectLaunchRoute | undefined> = {};
  const conflicts: string[] = [];
  const keys = new Set([...Object.keys(baseRoutes), ...Object.keys(draftRoutes)]);
  for (const key of keys) {
    const baseValue = baseRoutes[key];
    const draftValue = draftRoutes[key];
    if (sameProjectRoute(baseValue, draftValue)) continue;
    const frozen = kept[key];
    if (key in kept && sameProjectRoute(frozen, draftValue)) {
      // The operator already lost this project once and has not re-edited it.
      conflicts.push(key);
      nextKept[key] = draftValue;
      continue;
    }
    const freshValue = freshRoutes[key];
    if (draftValue === undefined) {
      // The operator removed the project.
      if (sameProjectRoute(baseValue, freshValue)) {
        delete merged[key];
        continue;
      }
      conflicts.push(key);
      nextKept[key] = draftValue;
      continue;
    }
    if (baseValue === undefined) {
      // The operator added the project.
      if (freshValue === undefined) {
        merged[key] = draftValue;
        continue;
      }
      conflicts.push(key);
      nextKept[key] = draftValue;
      continue;
    }
    const result = mergeProjectRouteParts(baseValue, freshValue, draftValue);
    if (result.route === undefined) delete merged[key];
    else merged[key] = result.route;
    if (result.conflict) {
      conflicts.push(key);
      nextKept[key] = draftValue;
    }
  }
  return { merged: { ...fresh, projectRoutes: merged }, conflicts, kept: nextKept };
}
/* ---------- Данные флота: машина и свежесть проекта ---------- */
/** One machine of the fleet as the panel knows it. */
export type FleetHostFact = { hostId: string; label: string; state: string; reason?: string };
/** One session of the fleet, reduced to the facts a project row needs. */
export type FleetSessionFact = { hostId: string; launchCwd: string; lastActivity: string; model: string };
/** The state of one machine for one project: did it answer, does it run it. */
export type ProjectNodeState = { hostId: string; label: string; answered: boolean; applies: boolean };
/** How the state of a project is shown: an icon and a word, never a colour alone. */
export type ProjectStateTone = "done" | "partial" | "unknown" | "idle";
export type ProjectStateView = { icon: string; label: string; detail: string; tone: ProjectStateTone };
/** One project of the list with everything the row needs. */
export type ProjectEntry = {
  project: string;
  route: ProjectLaunchRoute;
  name: string;
  aliases: string[];
  hostId: string;
  hostLabel: string;
  lastActivity: string;
  environmentCount: number;
  modelCount: number;
  chatCount: number;
  nodeStates: ProjectNodeState[];
};
/** The order of the list of the projects. */
export type ProjectSort = "recent" | "machine" | "name";
/** The switcher of the order of the list, as the operator sees it. */
export const PROJECT_SORT_LABELS: ReadonlyArray<readonly [ProjectSort, string]> = [
  ["recent", "Недавние"],
  ["machine", "По машине"],
  ["name", "По имени"],
];
/**
 * The closed projects of the rule of the owner live in the module of the
 * models of the panel, so the panel and the server name the same projects.
 * The guard of the OpenCode integration is the source of truth there, and the
 * panel never touches the guard itself.
 */
/* ---------- Общие мелочи: путь, склонение, время ---------- */
/** The path without its trailing slash. */
export function normalizePath(value: string): string {
  return value.trim().replace(/\/+$/, "");
}
/** True when the working directory lies inside the project folder. */
export function pathInsideProject(project: string, cwd: string): boolean {
  const left = normalizePath(project);
  const right = normalizePath(cwd);
  if (!left || !right) return false;
  return right === left || right.startsWith(`${left}/`);
}
/** The Russian plural of a count: 1 среда, 2 среды, 5 сред. */
export function plural(count: number, one: string, few: string, many: string): string {
  const mod10 = count % 10;
  const mod100 = count % 100;
  if (mod10 === 1 && mod100 !== 11) return one;
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) return few;
  return many;
}
/** The moment of the last change as a number, so the rows can be sorted. */
export function activityValue(iso: string): number {
  const time = Date.parse(iso);
  return Number.isFinite(time) ? time : 0;
}
/** The last change in words: «5 минут назад». */
export function relativeTime(iso: string, now: number = Date.now()): string {
  const time = Date.parse(iso);
  if (!Number.isFinite(time)) return "время неизвестно";
  const seconds = Math.round((now - time) / 1000);
  if (seconds < 60) return "только что";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} ${plural(minutes, "минуту", "минуты", "минут")} назад`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} ${plural(hours, "час", "часа", "часов")} назад`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days} ${plural(days, "день", "дня", "дней")} назад`;
  const months = Math.floor(days / 30);
  if (months < 12) return `${months} ${plural(months, "месяц", "месяца", "месяцев")} назад`;
  const years = Math.floor(months / 12);
  return `${years} ${plural(years, "год", "года", "лет")} назад`;
}
/** The same moment in full, for the tooltip of the row. */
export function absoluteTime(iso: string): string {
  const time = Date.parse(iso);
  if (!Number.isFinite(time)) return "";
  return new Date(time).toLocaleString("ru-RU");
}
/* ---------- Имя проекта, поиск, порядок, группировка ---------- */
/** The human name of the project: the first card identifier, else the folder name. */
export function projectName(project: string, route: ProjectLaunchRoute): string {
  const alias = (route.aliases ?? []).map((item) => item.trim()).filter(Boolean)[0];
  if (alias) return alias;
  const segments = normalizePath(project).split("/").filter(Boolean);
  return segments[segments.length - 1] ?? project;
}
/** The search over the projects: the name, the path and the machine. */
export function filterProjectEntries(entries: ProjectEntry[], query: string): ProjectEntry[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return entries;
  return entries.filter((entry) =>
    entry.name.toLowerCase().includes(needle)
    || entry.aliases.some((alias) => alias.toLowerCase().includes(needle))
    || entry.project.toLowerCase().includes(needle)
    || entry.hostId.toLowerCase().includes(needle)
    || entry.hostLabel.toLowerCase().includes(needle));
}
/** The order of the list: by the last change, or by the name. */
export function sortProjectEntries(entries: ProjectEntry[], sort: ProjectSort): ProjectEntry[] {
  const copy = [...entries];
  if (sort === "name") {
    return copy.sort((left, right) => left.name.localeCompare(right.name, "ru") || left.project.localeCompare(right.project));
  }
  return copy.sort((left, right) =>
    activityValue(right.lastActivity) - activityValue(left.lastActivity)
    || left.name.localeCompare(right.name, "ru"));
}
/** The projects grouped by the machine they run on. */
export function groupProjectEntriesByMachine(entries: ProjectEntry[]): Array<{ hostId: string; label: string; entries: ProjectEntry[] }> {
  const groups = new Map<string, { hostId: string; label: string; entries: ProjectEntry[] }>();
  for (const entry of entries) {
    const key = entry.hostId || "unknown";
    const group = groups.get(key) ?? { hostId: entry.hostId, label: entry.hostLabel || "Машина неизвестна", entries: [] };
    group.entries.push(entry);
    groups.set(key, group);
  }
  // The groups follow the freshness of their projects, so the machine that
  // worked last is the first one the operator sees.
  return [...groups.values()].sort((left, right) =>
    Math.max(...right.entries.map((entry) => activityValue(entry.lastActivity)))
      - Math.max(...left.entries.map((entry) => activityValue(entry.lastActivity)))
    || left.label.localeCompare(right.label, "ru"));
}
/* ---------- Список известных папок: мусор убран ---------- */
/** The parts of a path that never belong to a real project of the operator. */
const JUNK_PATH_PARTS = new Set([
  ".cache", ".codex", ".npm", ".local", ".config", ".cargo", ".rustup", ".bun", ".yarn",
  "node_modules", ".venv", "venv", "__pycache__", ".git", ".mypy_cache", ".pytest_cache",
  ".tmp", ".worktrees", "worktrees", "worktree", "tmp", "temp", "Library", ".Trash",
  ".mavis", ".agents", ".claude", ".codex-worktrees",
]);
/** True when the path is a real project folder and not a scratch copy of one. */
export function isRealProjectPath(path: string): boolean {
  const normalized = normalizePath(path);
  if (!normalized.startsWith("/")) return false;
  const segments = normalized.split("/").filter(Boolean);
  if (segments.some((segment) => JUNK_PATH_PARTS.has(segment) || /[-_.]worktrees?$|^herder-artifacts$/.test(segment))) return false;
  const last = segments[segments.length - 1] ?? "";
  if (/^\.lhc-|\.lhc-|\.herder-|snapshot|scratch/i.test(last)) return false;
  return true;
}
/** The known project folders without the junk of the scratch copies. */
export function filterKnownProjectPaths(paths: string[]): string[] {
  return paths.filter((path) => isRealProjectPath(path));
}
/* ---------- Модель: имя, маршрут, проверка ---------- */
const MODEL_PROVIDER_NAMES: Record<string, string> = {
  omniroute: "OmniRoute",
  minimax: "MiniMax",
  "minimax-coding-plan": "MiniMax Coding Plan",
  openai: "OpenAI",
  anthropic: "Anthropic",
  google: "Google",
  zai: "Z.ai",
  "z-ai": "Z.ai",
  openrouter: "OpenRouter",
  azure: "Azure",
  groq: "Groq",
  codex: "Codex",
};

const MODEL_WORD_NAMES: Record<string, string> = {
  gpt: "GPT", minimax: "MiniMax", m3: "M3", "m4": "M4", m2: "M2", "m3.1": "M3.1", "m2.5": "M2.5",
  claude: "Claude", sonnet: "Sonnet", opus: "Opus", haiku: "Haiku", gemini: "Gemini",
  qwen: "Qwen", glm: "GLM", kimi: "Kimi", deepseek: "DeepSeek", combo: "Combo",
  flash: "Flash", pro: "Pro", mini: "Mini", nano: "Nano", turbo: "Turbo", sol: "Sol",
  luna: "Luna", code: "Code", mmcode: "mmcode", codex: "Codex",
};

/** The name of the provider of a model route: `omniroute` becomes `OmniRoute`. */
export function humanProviderName(modelId: string): string {
  const provider = modelId.trim().split("/")[0] ?? "";
  if (!provider) return "";
  const known = MODEL_PROVIDER_NAMES[provider.toLowerCase()];
  if (known) return known;
  return provider.split(/[-_]+/).filter(Boolean).map((part) => part[0]!.toUpperCase() + part.slice(1)).join(" ");
}

/** The readable name of a model: `minimax-combo-m3.1` becomes `MiniMax Combo M3.1`. */
export function humanModelName(modelId: string): string {
  const trimmed = modelId.trim();
  if (!trimmed) return "";
  const parts = trimmed.split("/").filter(Boolean);
  const tail = parts.length > 1 ? parts.slice(1).join(" / ") : parts[0] ?? trimmed;
  return tail.split(/[-_\s]+/).filter(Boolean).map((word) => MODEL_WORD_NAMES[word.toLowerCase()] ?? word).join(" ");
}

/** The route of a model in words: `OmniRoute · MiniMax Combo M3.1`. */
export function modelRouteTitle(modelId: string): string {
  const provider = humanProviderName(modelId);
  const model = humanModelName(modelId);
  if (provider && model) return `${provider} · ${model}`;
  return provider || model || modelId;
}

/** True when the project is one of the closed projects of the rule of the owner. */
export function isRestrictedProject(project: string): boolean {
  return isRestrictedProjectPath(project);
}

/* ---------- Вердикт сервера о маршруте ---------- */

/** What the panel asks the server about one route of one project. */
export type LeafVerdictRequest = { project: string; harness: string; modelIds: string[] };

/**
 * Ask the server about the routes of the closed projects.
 *
 * The panel cannot tell whether a launch will be revoked: the rule of the owner
 * is about the provider behind the route, and only the node that holds the proof
 * of the route knows it. The panel therefore asks the server and shows what it
 * answers. The answer holds the word of the verdict and nothing else — the
 * provider behind the route never leaves the node that proved it.
 */
export function useModelLaunchVerdicts(requests: LeafVerdictRequest[]): { verdicts: LeafVerdictMap; pending: boolean } {
  const [verdicts, setVerdicts] = React.useState<LeafVerdictMap>({});
  const [pending, setPending] = React.useState(false);
  const key = requests
    .map((request) => `${request.project}\u0000${request.harness}\u0000${request.modelIds.join(",")}`)
    .join("\u0001");
  React.useEffect(() => {
    if (requests.length === 0) {
      setVerdicts({});
      setPending(false);
      return;
    }
    let cancelled = false;
    setPending(true);
    void (async () => {
      const next: LeafVerdictMap = {};
      await Promise.all(requests.map(async (request) => {
        if (request.modelIds.length === 0) return;
        try {
          const query = `harness=${encodeURIComponent(request.harness)}&cwd=${encodeURIComponent(request.project)}&modelIds=${encodeURIComponent(request.modelIds.join(","))}`;
          const response = await fetch(`/api/model-launch-verdict?${query}`, { cache: "no-store" });
          if (!response.ok) return;
          const result = await response.json() as { verdicts?: Record<string, LeafVerdictEntry> };
          const answers = result.verdicts ?? {};
          next[request.project] = { ...(next[request.project] ?? {}), ...answers };
        } catch {
          // A silent server leaves the verdict unknown, never allowed.
        }
      }));
      if (cancelled) return;
      setVerdicts(next);
      setPending(false);
    })();
    return () => { cancelled = true; };
  }, [key]);
  return { verdicts, pending };
}

/**
 * Write the model of one harness of a route.
 *
 * The one-click actions of the card and of the editor call it: the id lands in
 * the route of that harness only, and the models of the other harnesses stay
 * exactly as they were.
 */
export function setRouteModel(route: ProjectLaunchRoute, harness: string, model: string): ProjectLaunchRoute {
  return updateProjectRouteModel(route, harness, model);
}

/** The check of one model route of a project. */
export type ModelRouteCheck = {
  harness: string;
  model: string;
  state: "blocked" | "unconfirmed" | "ok";
  reason: string;
  action: string;
  /** The whole verdict of the model: what the owner sees and what to press. */
  verdict: ModelVerdict;
  /** The id that works instead, when this one does not. */
  working?: string;
};

/**
 * The check of the models of a route against the rules that decide a launch.
 *
 * Three things are checked, in the order of the rules themselves: the rule of
 * the owner (codex, claude and anthropic are closed for the closed projects),
 * the two lists of the project, and the list of the models the environment
 * confirms. The lists of the project are the same ones the gate of the launch
 * uses, so the reason the panel shows is the reason the launch refuses.
 *
 * The verdict of the server about the route decides the last word for a closed
 * project: the panel never promises a route the server did not confirm.
 */
export function checkProjectModelRoutes(
  project: string,
  route: ProjectLaunchRoute,
  policy: LaunchPolicy,
  confirmed: Record<string, string[]>,
  leafVerdicts?: Record<string, LeafVerdictEntry>,
): ModelRouteCheck[] {
  const restricted = isRestrictedProject(project);
  return route.harnesses.map((harness) => {
    const model = (route.models?.[harness] ?? policy.models[harness] ?? "").trim();
    const list = confirmed[harness] ?? [];
    const candidates = modelCandidates(harness, { policyModels: policy.models, confirmed: list, current: model });
    // The button writes the route the server confirmed. While the server has
    // not answered, the panel keeps the route of the environment, so the screen
    // does not go empty.
    const approved = approvedModelId(candidates, leafVerdicts);
    const working = leafVerdicts
      ? approved
      : workingModelId(harness, { policyModels: policy.models, confirmed: list });
    const verdict = modelVerdict({
      harness,
      model,
      confirmed: list,
      allowedModels: route.allowedModels,
      deniedModels: route.deniedModels,
      restricted,
      workingModel: working,
      leafVerdict: leafVerdicts?.[model],
    });
    if (verdict.kind === "missing") {
      return { harness, model: "", state: "ok", reason: "", action: "", verdict, working };
    }
    if (verdict.kind === "closed" || verdict.kind === "denied" || verdict.kind === "notAllowed"
      || verdict.kind === "unverified" || verdict.kind === "refused") {
      return { harness, model, state: "blocked", reason: verdict.reason, action: verdict.action, verdict, working };
    }
    if (verdict.kind === "unconfirmed") {
      return {
        harness,
        model,
        state: restricted ? "blocked" : "unconfirmed",
        reason: verdict.reason,
        action: verdict.action,
        verdict,
        working,
      };
    }
    return { harness, model, state: "ok", reason: "", action: "", verdict, working };
  });
}

/* ---------- Состояние применения: иконка и слово ---------- */

/**
 * The state of a project across the machines of the fleet.
 *
 * The words are fixed, so the card does not change its story between two
 * loads. A machine that answered and runs the project took the route. A machine
 * that did not answer is named in the only unknown sentence of the screen:
 * «не удалось спросить узел 88». A machine that answered and does not run the
 * project is a plain fact and not an unknown.
 */
export function projectApplicationState(nodes: ProjectNodeState[]): ProjectStateView {
  const total = nodes.length;
  const accepted = nodes.filter((node) => node.answered && node.applies).length;
  const silent = nodes.filter((node) => !node.answered);
  if (total === 0) {
    return { icon: "?", label: "Неизвестно", detail: "не удалось получить список узлов флота", tone: "unknown" };
  }
  if (silent.length > 0) {
    if (accepted > 0) {
      return {
        icon: "◐",
        label: "Применено частично",
        detail: `${accepted} из ${total} узлов приняли, ${silent.length} не ответили`,
        tone: "partial",
      };
    }
    return { icon: "?", label: "Неизвестно", detail: `не удалось спросить ${silentNodes(silent)}`, tone: "unknown" };
  }
  if (accepted > 0) {
    return {
      icon: "✓",
      label: "Применено",
      detail: `${accepted} ${plural(accepted, "узел принял маршрут", "узла приняли маршрут", "узлов приняли маршрут")}`,
      tone: "done",
    };
  }
  return { icon: "○", label: "Не запущено", detail: "ни один узел не показывает этот проект", tone: "idle" };
}

/**
 * The machines that did not answer, in one phrase.
 *
 * The screen names them, so the owner sees which node to look at: «узел 88»
 * for one machine and «узлы 44 и 88» for several.
 */
export function silentNodes(nodes: ProjectNodeState[]): string {
  const names = nodes.map((node) => nodeShortName(node));
  if (names.length === 0) return "узлы флота";
  if (names.length === 1) return `узел ${names[0]}`;
  return `узлы ${names.slice(0, -1).join(", ")} и ${names[names.length - 1]}`;
}

/** The short name of a machine for one phrase: «88» instead of «Сервер 88». */
function nodeShortName(node: ProjectNodeState): string {
  const label = (node.label || node.hostId || "").trim();
  const short = label.replace(/^Сервер\s+/i, "").trim();
  return short || node.hostId || "флота";
}

/* ---------- Данные флота ---------- */

/**
 * The working directories of the live sessions, as known project paths.
 *
 * The list only helps the operator pick a path; the path field stays editable
 * by hand for a project that has no live session yet. The scratch copies of a
 * project (worktrees, caches, temporary worktrees) are not project folders, so
 * they are not offered.
 */
export function useKnownProjectPaths(): ChatFolderFact[] | undefined {
  const [chats, setChats] = React.useState<ChatFolderFact[]>();
  React.useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        // The list of the sessions is huge without a limit, so the screen
        // always asks for a bounded part of it.
        const response = await fetch("/api/sessions?quick=1&limit=100");
        if (!response.ok) throw new Error("sessions unavailable");
        const result = await response.json() as { sessions?: Array<{ cwd?: string; lastActivityAt?: string | number }> };
        if (cancelled) return;
        setChats((result.sessions ?? [])
          .filter((session) => typeof session.cwd === "string" && isRealProjectPath(session.cwd))
          .map((session) => ({ cwd: normalizePath(session.cwd as string), lastActivity: typeof session.lastActivityAt === "number" ? new Date(session.lastActivityAt).toISOString() : session.lastActivityAt ?? "" })));
      } catch {
        if (!cancelled) setChats(undefined);
      }
    })();
    return () => { cancelled = true; };
  }, []);
  return chats;
}

/**
 * How fresh the knowledge of the fleet is.
 *
 * `loading` means the answer is on the way, `ready` that it came, `failed`
 * that it did not. The screen shows the word instead of an empty cell, so a
 * slow answer never looks like a project without a machine.
 */
export type FleetFactsState = "loading" | "ready" | "failed";

/** What the row of a project knows about the fleet right now. */
export type FleetRowState = { hosts: FleetFactsState; sessions: FleetFactsState };

/**
 * One answer of the fleet, read from the panel.
 *
 * A node that does not answer is not an error of the screen: the answer is
 * simply unknown, and the screen says so in words.
 */
async function readFleetJson<T>(path: string): Promise<T | undefined> {
  try {
    const response = await fetch(path, { cache: "no-store" });
    if (!response.ok) return undefined;
    return await response.json() as T;
  } catch {
    return undefined;
  }
}

/**
 * The machines of the fleet and the sessions they run.
 *
 * The panel already knows both lists: `/api/fleet/hosts` names the machines and
 * `/api/fleet/sessions` says where every session runs and when it was last
 * active. The answer of the sessions is slow, so the screen does not wait for
 * it: the rows of the projects are drawn from the policy right away, and the
 * machine and the freshness arrive later, in the cells that wait for them.
 *
 * The screen can ask for a fresh answer: `refresh()` re-reads both lists and
 * remembers the moment of the answer, so the card can say when it last spoke
 * to the nodes.
 */
export function useFleetFacts() {
  const [hosts, setHosts] = React.useState<FleetHostFact[]>([]);
  const [sessions, setSessions] = React.useState<FleetSessionFact[]>([]);
  const [hostsState, setHostsState] = React.useState<FleetFactsState>("loading");
  const [sessionsState, setSessionsState] = React.useState<FleetFactsState>("loading");
  const [refreshedAt, setRefreshedAt] = React.useState("");
  const [refreshing, setRefreshing] = React.useState(false);
  const alive = React.useRef(true);
  React.useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const read = React.useCallback(async (options: { refresh?: boolean } = {}): Promise<void> => {
    // The server keeps the answer of the fleet for a minute, so a manual
    // refresh asks it for a fresh read of the nodes. Without that the button
    // would only show the same old answer again.
    const hostsPath = options.refresh ? "/api/fleet/hosts?refresh=1" : "/api/fleet/hosts";
    const [hostResult, sessionResult] = await Promise.all([
      readFleetJson<{ hosts?: Array<{ hostId?: string; label?: string; state?: string; reason?: string }> }>(hostsPath),
      readFleetJson<{ sessions?: Array<{ address?: { hostId?: string }; project?: { launchCwd?: string | null }; lastActivity?: string; model?: string }> }>("/api/fleet/sessions"),
    ]);
    if (!alive.current) return;
    const nextHosts: FleetHostFact[] = (hostResult?.hosts ?? [])
      .filter((host): host is { hostId: string; label?: string; state?: string; reason?: string } => typeof host.hostId === "string" && host.hostId.length > 0)
      .map((host) => ({ hostId: host.hostId, label: host.label ?? host.hostId, state: host.state ?? "unavailable", reason: host.reason }));
    const nextSessions: FleetSessionFact[] = (sessionResult?.sessions ?? [])
      .map((session) => ({
        hostId: session.address?.hostId ?? "",
        launchCwd: typeof session.project?.launchCwd === "string" ? session.project.launchCwd : "",
        lastActivity: typeof session.lastActivity === "string" ? session.lastActivity : "",
        model: typeof session.model === "string" ? session.model : "",
      }))
      .filter((session) => session.hostId.length > 0);
    setHosts(nextHosts);
    setSessions(nextSessions);
    setHostsState(hostResult ? "ready" : "failed");
    setSessionsState(sessionResult ? "ready" : "failed");
    setRefreshedAt(new Date().toISOString());
  }, []);
  React.useEffect(() => {
    void read();
  }, [read]);
  /** Re-read the state of the nodes and remember the moment of the answer. */
  const refresh = React.useCallback(async (): Promise<void> => {
    setRefreshing(true);
    try {
      await read({ refresh: true });
    } finally {
      if (alive.current) setRefreshing(false);
    }
  }, [read]);
  return { hosts, sessions, hostsState, sessionsState, refreshedAt, refreshing, refresh };
}

/**
 * The moment of the last answer of the fleet, in the words of the owner.
 *
 * The panel shows the time of Moscow, so the moment means the same thing on
 * every machine of the fleet: «Обновлено в 05:12 МСК».
 */
export function refreshMomentLabel(iso: string): string {
  const time = Date.parse(iso);
  if (!Number.isFinite(time)) return "";
  const clock = new Date(time).toLocaleTimeString("ru-RU", {
    timeZone: "Europe/Moscow",
    hour: "2-digit",
    minute: "2-digit",
  });
  return `Обновлено в ${clock} МСК`;
}

/**
 * The rows of the list: one entry per project with the machine, the freshness
 * and the state of the project on every machine of the fleet.
 */
export function buildProjectEntries(
  routes: Array<[string, ProjectLaunchRoute]>,
  hosts: FleetHostFact[],
  sessions: FleetSessionFact[],
): ProjectEntry[] {
  return routes.map(([project, route]) => {
    const facts = sessions
      .filter((session) => session.launchCwd && pathInsideProject(project, session.launchCwd))
      .sort((left, right) => activityValue(right.lastActivity) - activityValue(left.lastActivity));
    const hostId = facts[0]?.hostId ?? "";
    const host = hosts.find((item) => item.hostId === hostId);
    const nodeStates: ProjectNodeState[] = hosts.map((item) => ({
      hostId: item.hostId,
      label: machineName(item),
      answered: item.state === "ready",
      applies: facts.some((fact) => fact.hostId === item.hostId),
    }));
    const counts = projectRuleCounts(route);
    return {
      project,
      route,
      name: projectName(project, route),
      aliases: (route.aliases ?? []).map((alias) => alias.trim()).filter(Boolean),
      hostId,
      hostLabel: hostId ? machineName({ hostId, label: host?.label ?? hostId }) : "",
      lastActivity: facts[0]?.lastActivity ?? "",
      environmentCount: counts.environments,
      modelCount: counts.modelRules,
      chatCount: facts.length,
      nodeStates,
    };
  });
}

/* ---------- Форма моделей ---------- */

/**
 * What the rule of the project holds.
 *
 * The counter of the card is built from this and from nothing else: the
 * environments of the route and the entries of the two lists of models. It says
 * the truth about the rule and does not change by itself between two loads.
 */
export function projectRuleCounts(route: ProjectLaunchRoute): { environments: number; modelRules: number } {
  const rules = new Set([...(route.allowedModels ?? []), ...(route.deniedModels ?? [])]
    .map((entry) => entry.trim())
    .filter(Boolean));
  return { environments: route.harnesses.length, modelRules: rules.size };
}

/** The counter of the card in words: «2 среды · 7 правил моделей». */
export function projectCountsLabel(counts: { environments: number; modelRules: number }): string {
  return `${counts.environments} ${plural(counts.environments, "среда", "среды", "сред")} · ${counts.modelRules} ${plural(counts.modelRules, "правило моделей", "правила моделей", "правил моделей")}`;
}

/**
 * The readable name of one entry of a list of models.
 *
 * A list holds rules and not only models: «*» is any model, and «codex/*» is
 * the catalog of one environment. The owner reads the rule in words, and the
 * exact id stays under it.
 */
export function humanListEntry(entry: string): string {
  const trimmed = entry.trim();
  if (!trimmed) return "";
  if (trimmed === "*") return "Любая модель";
  const slash = trimmed.indexOf("/");
  if (slash > 0) {
    const provider = humanProviderName(trimmed.slice(0, slash));
    const rest = trimmed.slice(slash + 1);
    const tail = rest === "*" ? "*" : humanModelName(rest);
    return `Каталог среды: ${provider}${tail === "*" ? " *" : ` · ${tail}`}`;
  }
  // A pattern without a provider: the star is a part of the name of the
  // family, so it is read apart from it.
  const star = trimmed.endsWith("*");
  const base = star ? trimmed.slice(0, -1) : trimmed;
  const name = base ? humanModelName(base) : "";
  if (!star) return name;
  return name ? `${name} *` : "*";
}

/**
 * One model list of a project: the allowed or the denied models.
 *
 * The list is filled from the model catalog of the harnesses of the route and
 * accepts any model id by hand, so a model that is not in the catalog can be
 * named as well. Every model is shown with its readable name next to its id,
 * and the result of an add or a remove is announced right under the field.
 */
function ProjectModelList({
  project,
  route,
  field,
  title,
  caption,
  hint,
  suggestions,
  knownIds,
  statusOf,
  disabled,
  onChange,
}: {
  project: string;
  route: ProjectLaunchRoute;
  field: "allowedModels" | "deniedModels";
  title: string;
  /** The short caption of the concept: what the list is for. */
  caption: string;
  hint: string;
  suggestions: string[];
  /** Every model id the environments of the route confirm. */
  knownIds: string[];
  /** The short status of a model for the list of the suggestions. */
  statusOf: (model: string) => string;
  disabled?: boolean;
  onChange: (next: ProjectLaunchRoute) => void;
}) {
  const [value, setValue] = React.useState("");
  const [notice, setNotice] = React.useState("");
  const models = route[field] ?? [];
  const listId = `projects-${field}-${project}`.replace(/[^a-zA-Z0-9_-]/g, "-");
  const allowed = field === "allowedModels";
  const add = () => {
    const model = value.trim();
    if (!model) return;
    onChange(updateProjectRouteModelList(route, field, model));
    setValue("");
    setNotice(`Модель ${model} добавлена в список «${title}».`);
  };
  const remove = (model: string) => {
    onChange(removeProjectRouteModelList(route, field, model));
    setNotice(`Модель ${model} убрана из списка «${title}».`);
  };
  const unused = allowed && knownIds.length > 0 ? unusedListEntries(models, knownIds) : [];
  const typed = value.trim();
  const typedMatches = !typed || typed === "*" || knownIds.length === 0
    || knownIds.some((id) => modelMatchesEntry(id, typed));
  const typedWarning = typed && !typedMatches
    ? allowed
      ? `«${typed}» не совпадёт ни с одной моделью среды: впишите id модели или нажмите «Разрешить все модели» — запишется «*», это любая модель.`
      : `«${typed}» не совпадёт ни с одной моделью среды: запрет не сработает. Впишите id модели или шаблон с «*» в конце.`
    : "";
  return <div className={`projects-field projects-model-field${allowed ? "" : " projects-model-field-denied"}`}>
    <span className="projects-field-label">
      <span className={`projects-model-badge ${allowed ? "projects-model-badge-allowed" : "projects-model-badge-denied"}`} aria-hidden="true">{allowed ? "✓" : "✕"}</span>
      {title}
    </span>
    <p className="projects-concept-caption">{caption}</p>
    <ul className="projects-model-list" aria-label={`${title} для проекта ${project}`}>
      {models.length === 0
        ? <li className="projects-model-empty">{allowed ? "Пустой список разрешённых — без ограничений." : "Пустой список запрещённых — запретов нет."}</li>
        : models.map((model) => <li className={`projects-model-item${allowed ? "" : " projects-model-item-denied"}`} key={model}>
          <input className="projects-rule-switch" type="checkbox" role="switch" checked
            aria-label="Включить правило модели"
            disabled={disabled} onChange={() => remove(model)} />
          <span className="projects-model-entry">
            <span className="projects-model-entry-name">{humanListEntry(model)}</span>
            <code className="projects-model-entry-id">{model}</code>
          </span>
          <button type="button" aria-label={`Убрать модель ${model} из списка «${title}» проекта ${project}`}
            disabled={disabled} onClick={() => remove(model)}>Убрать</button>
        </li>)}
    </ul>
    {unused.length > 0 && <p className="projects-model-warn" role="status">{`В списке «${title}» есть запись, которой не соответствует ни одна модель среды: ${unused.map((entry) => `«${entry}»`).join(", ")}. Такая запись не разрешает ничего: гейт сравнивает id точно, с «*» только в конце. Нажмите «Разрешить все модели», и запишется «*» — любая модель.`}</p>}
    <div className="projects-model-add">
      <label htmlFor={listId}>{`${title} · добавить модель`}</label>
      <input id={listId} type="text" list={`${listId}-options`} value={value} maxLength={256}
        placeholder="model id" aria-label={`${title} для проекта ${project}: добавить модель`}
        disabled={disabled} onChange={(event) => setValue(event.target.value)}
        onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); add(); } }} />
      <datalist id={`${listId}-options`}>{suggestions.map((model) => <option value={model} key={model}>{`${modelRouteTitle(model)} — ${statusOf(model)}`}</option>)}</datalist>
      <button type="button" aria-label={`Добавить модель в список «${title}» проекта ${project}`}
        disabled={disabled || !value.trim()} onClick={add}>Добавить</button>
    </div>
    <small className="projects-help">{hint}</small>
    {typedWarning && <p className="projects-model-warn" role="status">{typedWarning}</p>}
    <div className="projects-model-actions">
      {allowed && <button type="button" aria-label={`Разрешить все модели проекта ${project}`} disabled={disabled}
        onClick={() => {
          onChange({ ...route, allowedModels: ["*"] });
          setNotice("В список «Разрешённые модели» записано «*» — любая модель.");
        }}>Разрешить все модели</button>}
      <button type="button" aria-label={`Очистить список «${title}» проекта ${project}`} disabled={disabled || models.length === 0}
        onClick={() => {
          onChange({ ...route, [field]: [] });
          setNotice(`Список «${title}» очищен.`);
        }}>Очистить список</button>
    </div>
    <p className="projects-model-notice" role="status">{notice}</p>
  </div>;
}

/**
 * The per-project model policy of one route.
 *
 * The empty allowed list means no restriction at all. A model that is denied
 * is never used in the project, even when it is the effective model of a
 * harness of the route: that harness simply stops being used.
 */

/**
 * The five words about a model, with the short caption of each.
 *
 * The screen shows all five, so it says what every one of them means. The
 * captions are short on purpose: they sit next to the field they name.
 */
export const MODEL_CONCEPT_CAPTIONS = {
  allowed: "Разрешённые модели — что проект может запускать",
  denied: "Запрещённые модели — что проект не может запускать никогда",
  effective: "Итоговая модель — что заработает на самом деле",
} as const;

/** How the five words about a model follow each other, in one sentence. */
export const MODEL_CONCEPT_RELATION = "Модель проекта (или общая модель среды, если своей нет) проходит через списки «Разрешённые модели» и «Запрещённые модели» — то, что осталось, и есть итоговая модель.";

export function ProjectModelPolicyEditor({
  project,
  route,
  policy,
  runtimes,
  modelOptions,
  checks,
  leafVerdicts,
  disabled,
  onChange,
}: {
  project: string;
  route: ProjectLaunchRoute;
  commonRoute: CommonProjectRules;
  policy: LaunchPolicy;
  runtimes: LaunchRuntimeOption[];
  modelOptions: Record<string, string[]>;
  checks?: ModelRouteCheck[];
  /** The verdict of the server about the routes of this project. */
  leafVerdicts?: Record<string, LeafVerdictEntry>;
  disabled?: boolean;
  onChange: (next: ProjectLaunchRoute) => void;
}) {
  const catalog = useHarnessModelCatalog(route.harnesses);
  const [allowSelectedNotice, setAllowSelectedNotice] = React.useState("");
  const suggestions = [...new Set(route.harnesses.flatMap((harness) => [
    ...(catalog[harness] ?? []),
    ...(modelOptions[harness] ?? []),
  ]))].sort((left, right) => left.localeCompare(right));
  const allowedModels = route.allowedModels ?? [];
  const deniedModels = route.deniedModels ?? [];
  const conflicts = conflictingModelEntries(allowedModels, deniedModels);
  const knownIds = [...new Set(route.harnesses.flatMap((harness) => catalog[harness] ?? []))];
  const restricted = isRestrictedProject(project);
  /** The short status of a model in the list of the suggestions. */
  const statusOf = (model: string): string => {
    if (restricted && hasRestrictedProviderToken(model)) return MODEL_STATUS_WORDS.closed;
    if (!knownIds.includes(model)) return MODEL_STATUS_WORDS.unconfirmed;
    if (restricted) {
      // A closed project is decided by the server, so the word here is the word
      // of the server. Without an answer the panel says nothing about work.
      const leaf = leafVerdicts?.[model];
      if (!leaf) return MODEL_STATUS_WORDS.unverified;
      if (leaf.verdict === "allowed") return MODEL_STATUS_WORDS.works;
      if (leaf.verdict === "denied") return MODEL_STATUS_WORDS.closed;
      return MODEL_STATUS_WORDS.unverified;
    }
    return MODEL_STATUS_WORDS.works;
  };

  return <fieldset className="projects-fieldset" id={`projects-models-${project}`} disabled={disabled}>
    <legend>Списки моделей</legend>
    <p className="hint">{MODEL_CONCEPT_RELATION}</p>
    <ProjectModelList project={project} route={route} field="allowedModels" title="Разрешённые модели"
      caption={MODEL_CONCEPT_CAPTIONS.allowed}
      hint="Что может запускаться в проекте. Пустой список разрешённых — без ограничений: работает общая модель среды. Шаблон «*» разрешает всё, например minimax-*."
      suggestions={suggestions} knownIds={knownIds} statusOf={statusOf} disabled={disabled} onChange={onChange} />
    <ProjectModelList project={project} route={route} field="deniedModels" title="Запрещённые модели"
      caption={MODEL_CONCEPT_CAPTIONS.denied}
      hint="Что никогда не запускается в проекте. Запрет сильнее разрешения: запрещённая модель не используется, даже если она указана в разрешённых."
      suggestions={suggestions} knownIds={knownIds} statusOf={statusOf} disabled={disabled} onChange={onChange} />
    <ProjectModelPriorities project={project} route={route} policy={policy} catalog={catalog}
      disabled={disabled} onChange={onChange} />
    {conflicts.length > 0 && <p className="autopilot-error" role="alert">{`Модель «${conflicts[0]}» указана и как разрешённая, и как запрещённая. Уберите её из одного из списков, иначе правила не сохранятся.`}</p>}
    <div className="projects-field">
      <span className="projects-field-label">Итоговая модель по средам</span>
      <p className="projects-concept-caption">{MODEL_CONCEPT_CAPTIONS.effective}</p>
      <ul className="projects-model-list" aria-label={`Итоговая модель по средам проекта ${project}`}>
        {route.harnesses.map((harness) => {
          const effective = route.models?.[harness] ?? policy.models[harness] ?? "";
          const leaf = effective ? leafVerdicts?.[effective] : undefined;
          const label = effective
            ? modelRouteLabel({
              modelId: effective,
              confirmed: catalog[harness] ?? [],
              launch: leaf ? { verdict: leaf.verdict, reason: leaf.reason } : undefined,
            })
            : undefined;
          const violation = routeModelViolation(route, effective);
          const selectedDenied = deniedModels.some((entry) => modelMatchesEntry(effective, entry));
          const selectedAllowed = allowedModels.some((entry) => modelMatchesEntry(effective, entry));
          const check = checks?.find((item) => item.harness === harness);
          const answer = catalog[harness];
          const list = answer ?? [];
          const candidates = modelCandidates(harness, { policyModels: policy.models, confirmed: list, current: effective });
          const approved = approvedModelId(candidates, leafVerdicts);
          const working = leafVerdicts
            ? approved
            : workingModelId(harness, { policyModels: policy.models, confirmed: list });
          const verdict = modelVerdict({
            harness,
            model: effective,
            confirmed: list,
            allowedModels,
            deniedModels,
            restricted,
            workingModel: working,
            leafVerdict: leaf,
          });
          // The answer of the environment is on the way: the screen says so
          // instead of blaming the model before anyone asked the environment.
          // One fact — one word. The state of the environment is the word of the
          // catalog of OpenCode (рабочая / устаревшая / не верифицирована) and it is shown
          // once, in its own block. The chip of the verdict speaks about the
          // lists of the project and the rule of the owner, so it stays for the
          // verdicts of the policy and steps aside for the state of the
          // environment.
          const environmentKind = verdict.kind === "works" || verdict.kind === "unconfirmed";
          // The verdict of the server about the route is on the way too: the
          // screen says so instead of promising that the route works.
          const status = answer === undefined
            ? { label: "проверяем…", tone: "unknown" as const }
            : routeStatusLabel({ restricted, leaf, verdict });
          return <li className={`projects-model-item projects-effective projects-model-status-${status.tone}`} key={harness}>
            <span className="projects-effective-environment">
              <span className="projects-model-caption">Среда</span>
              <strong>{labelFor(harness, runtimes)}</strong>
            </span>
            <span className="projects-effective-model">
              <span className="projects-model-caption">Модель</span>
              <code>{effective || "модель не задана"}</code>
              {effective && <small className="projects-model-route">{modelRouteTitle(effective)}</small>}
              {(!environmentKind || !label) && <span className={`projects-status projects-status-${status.tone}`} role="status">{status.label}</span>}
            </span>
            {label && <span className={`projects-model-state projects-model-state-${label.tone}`}>
              <span className="projects-model-caption">Состояние</span>
              <strong>{label.state}</strong>
              <small className="projects-model-state-reason">{label.reason}</small>
            </span>}
            {violation === "denied" && <span className="projects-model-warn" role="status">Модель запрещена в этом проекте: среда перестанет использоваться.</span>}
            {violation === "not_allowed" && <span className="projects-model-warn" role="status">Модель не разрешена в этом проекте: среда перестанет использоваться.</span>}
            {check?.state === "unconfirmed" && !label && <span className="projects-model-warn" role="status">{check.reason}.</span>}
            {verdict.kind === "closed" && <span className="projects-model-warn" role="status">{verdict.detail}</span>}
            {(verdict.kind === "unverified" || verdict.kind === "refused") && <span className="projects-model-warn" role="status">{verdict.detail}</span>}
            {effective && allowedModels.length > 0 && !selectedAllowed && !selectedDenied && <span className="projects-model-actions">
              <button type="button" aria-label={`Добавить выбранную модель ${effective} в разрешённые для проекта ${project}`}
                disabled={disabled} onClick={() => {
                  onChange(updateProjectRouteModelList(route, "allowedModels", effective));
                  setAllowSelectedNotice(`В разрешённые модели проекта добавлен точный id ${effective}. Выбранная модель не изменена.`);
                }}>Разрешить выбранную модель</button>
              <small>Это меняет только список разрешённых моделей проекта. Неподтверждённая модель по-прежнему требует отдельной проверки.</small>
            </span>}
            {working && working !== effective && (!restricted || leafVerdicts !== undefined) && <span className="projects-model-actions">
              <button type="button" aria-label={`Поставить рабочую модель ${working} для среды ${labelFor(harness, runtimes)} в проекте ${project}`}
                disabled={disabled} onClick={() => onChange(setRouteModel(route, harness, working))}>Поставить рабочую модель</button>
            </span>}
          </li>;
        })}
        {route.harnesses.length === 0 && <li className="projects-model-empty" aria-hidden="true">Не включено ни одной среды.</li>}
      </ul>
      {allowSelectedNotice && <p className="projects-model-notice" role="status">{allowSelectedNotice}</p>}
    </div>
  </fieldset>;
}

/* ---------- Карточка проекта ---------- */

/** One project: a row that opens its environments, models and limit. */
export function ProjectRoutesEditor({
  project,
  name,
  sub,
  own,
  hasRule,
  route,
  policy,
  runtimes,
  modelOptions,
  available,
  checks,
  leafVerdicts,
  blocked,
  open,
  onOpenChange,
  disabled,
  onChange,
  onParallelChange,
  parallel,
  parallelSaving,
  commonRoute,
  onReset,
  onRemove,
}: {
  project: string;
  name: string;
  /** The muted line: chats and the last activity. */
  sub: string;
  /** True when the project differs from the common rules. */
  own: boolean;
  /** True when the project has a saved rule of its own. */
  hasRule: boolean;
  route: ProjectLaunchRoute;
  policy: LaunchPolicy;
  runtimes: LaunchRuntimeOption[];
  modelOptions: Record<string, string[]>;
  /** The environments the common rules allow. */
  available: string[];
  checks?: ModelRouteCheck[];
  leafVerdicts?: Record<string, LeafVerdictEntry>;
  blocked?: React.ReactNode;
  open: boolean;
  onOpenChange: (next: boolean) => void;
  disabled?: boolean;
  onChange: (next: ProjectLaunchRoute) => void;
  onParallelChange: (parallel?: number) => void;
  parallel: number;
  parallelSaving?: boolean;
  commonRoute: CommonProjectRules;
  onReset: () => void;
  onRemove: () => void;
}) {
  const environments = [...route.harnesses, ...available.filter((harness) => !route.harnesses.includes(harness))];
  return <details className="projects-row" open={open} onToggle={(event) => onOpenChange(event.currentTarget.open)}>
    <summary>
      <span className="projects-row-text"><strong>{name}</strong>{sub && <span className="row-sub">{sub}</span>}</span>
      {own && <span className="projects-own">свои правила</span>}
    </summary>
    {open && <div className="projects-row-body">
      {blocked}
      <fieldset className="projects-group" disabled={disabled} aria-label={`Среды проекта ${name}`}>
        {environments.map((harness) => {
          const on = route.harnesses.includes(harness);
          const index = route.harnesses.indexOf(harness);
          const label = labelFor(harness, runtimes);
          return <div className="projects-env" key={harness}>
            <label className="projects-env-name">
              <input type="checkbox" role="switch" className="switch" checked={on} aria-label={`${label} в проекте ${name}`}
                onChange={() => onChange(on ? removeProjectRouteHarness(route, harness) : { ...route, harnesses: [...route.harnesses, harness] })} />
              <strong>{label}</strong>
            </label>
            {on && <input id={routeInputId(project, harness)} type="text" maxLength={256} list={`${routeInputId(project, harness)}-models`}
              value={route.models?.[harness] ?? ""} placeholder={policy.models[harness] ? `как в общих правилах: ${policy.models[harness]}` : "Укажите модель"}
              aria-label={`Модель ${label} для проекта ${name}`}
              onChange={(event) => onChange(updateProjectRouteModel(route, harness, event.target.value))} />}
            <datalist id={`${routeInputId(project, harness)}-models`}>{(modelOptions[harness] ?? []).map((model) => <option value={model} key={model}>{modelRouteTitle(model)}</option>)}</datalist>
            {on && route.harnesses.length > 1 && <span className="projects-env-order">
              <button type="button" aria-label={`${label} раньше`} disabled={index === 0}
                onClick={() => onChange(moveProjectRouteHarness(route, harness, -1))}>↑</button>
              <button type="button" aria-label={`${label} позже`} disabled={index === route.harnesses.length - 1}
                onClick={() => onChange(moveProjectRouteHarness(route, harness, 1))}>↓</button>
            </span>}
          </div>;
        })}
        {route.harnesses.length === 0 && <p className="hint" role="status">Включите хотя бы одну среду, иначе изменения не сохранятся.</p>}
      </fieldset>
      <label className="field projects-parallel">Сколько дел одновременно
        <input aria-label={`Сколько дел одновременно: ${name}`} type="number" min="1" step="1" defaultValue={parallel}
          disabled={disabled || parallelSaving} onBlur={(event) => {
            const value = event.currentTarget.valueAsNumber;
            if (Number.isInteger(value) && value >= 1 && value !== parallel) onParallelChange(value);
            event.currentTarget.value = String(value >= 1 ? value : parallel);
          }} />
      </label>
      {own && <button type="button" className="btn projects-reset" disabled={disabled} onClick={onReset}>Вернуть общие правила</button>}
      <details className="projects-more">
        <summary>Подробности</summary>
        <p className="hint">Папка: <code>{project}</code></p>
        <label className="field">Другие имена проекта
          <input type="text" value={(route.aliases ?? []).join(", ")} placeholder="tg-commentator, autotelegramviews"
            aria-label={`Другие имена проекта ${name}`} disabled={disabled}
            onChange={(event) => {
              const aliases = event.target.value.split(",").map((alias) => alias.trim()).filter(Boolean);
              onChange(aliases.length > 0 ? { ...route, aliases } : { ...route, aliases: undefined });
            }} />
          <span className="hint">Через запятую. Так дело может назвать проект вместо папки.</span>
        </label>
        <ProjectModelPolicyEditor project={project} route={route} commonRoute={commonRoute} policy={policy} runtimes={runtimes}
          modelOptions={modelOptions} checks={checks} leafVerdicts={leafVerdicts} disabled={disabled} onChange={onChange} />
        {hasRule && <button type="button" className="btn danger" disabled={disabled} onClick={onRemove}>Удалить свои правила</button>}
      </details>
    </div>}
  </details>;
}

/**
 * The card of a block: what is blocked, why, and what to press.
 *
 * The block is a check of the panel before the launch: the model of the route
 * is compared with the models the environment confirms and with the two lists
 * of the project. It is not a record of an observed refusal of the guard of the
 * OpenCode integration — that guard answers on its own, and the panel has no
 * feed of it.
 */
export function BlockedModelNotice({
  project,
  check,
  confirmed,
  leafVerdicts,
  onSetModel,
  onAllowModel,
  onOpenModels,
}: {
  project: string;
  check: ModelRouteCheck;
  confirmed: string[];
  /** The verdict of the server about the routes of this project. */
  leafVerdicts?: Record<string, LeafVerdictEntry>;
  onSetModel: (model: string) => void;
  onAllowModel: () => void;
  onOpenModels: () => void;
}) {
  const [routeOpen, setRouteOpen] = React.useState(false);
  const verdict = check.verdict;
  const title = verdict.kind === "closed"
    ? `Модель ${check.model} закрыта правилом владельца — запуск на ней не пройдёт`
    : verdict.kind === "denied"
      ? `Модель ${check.model} запрещена в списке проекта — запуск на ней не пройдёт`
      : verdict.kind === "notAllowed"
        ? `Модель ${check.model} не разрешена в проекте — запуск на ней не пройдёт`
        : verdict.kind === "unverified"
            ? `Сервер пока не подтвердил модель ${check.model}`
            : verdict.kind === "refused"
              ? `Модель ${check.model} закрыта правилом владельца — запуск не пройдёт`
              : `Модель ${check.model} среда не подтверждает — запуск на ней не пройдёт`;
  const working = check.working ?? "";
  return <div className="projects-blocked" role="alert">
    <p className="projects-blocked-title"><span aria-hidden="true">⛔</span> {title}</p>
    <p className="projects-blocked-note">Пастух сверяет модель со списком моделей среды и со списками проекта, а у закрытого проекта ещё спрашивает сервер. Это проверка до запуска, а не запись о случившемся отказе.</p>
    <dl className="projects-blocked-facts">
      <div><dt>Модель</dt><dd><code>{check.model}</code><small>{modelRouteTitle(check.model)}</small></dd></div>
      <div><dt>Проект</dt><dd>{project}</dd></div>
      <div><dt>Причина</dt><dd>{check.reason}</dd></div>
      <div><dt>Что делать</dt><dd>{verdict.kind === "unverified" ? "Модель уже прошла проверку списка разрешений проекта. Сервер не смог определить, кто стоит за моделью. Разрешение модели повторно не требуется: нужна проверка соединения и состава комбо. Выбранная модель не изменена." : check.action || "Откройте списки моделей и проверьте выбранную модель."}</dd></div>
    </dl>
    <div className="projects-blocked-actions">
      {verdict.kind === "notAllowed" && <button type="button" className="primary-button"
        aria-label={`Разрешить выбранную модель ${check.model} в проекте ${project}`}
        onClick={onAllowModel}>Разрешить выбранную модель</button>}
      {working && <button type="button" className="quiet-button"
        aria-label={`Поставить рабочую модель ${working} в проекте ${project}`}
        onClick={() => onSetModel(working)}>Выбрать другую модель</button>}
      <button type="button" className="quiet-button" onClick={onOpenModels}>Открыть списки моделей</button>
      <button type="button" className="quiet-button" aria-expanded={routeOpen}
        onClick={() => setRouteOpen((value) => !value)}>Показать подтверждённые модели</button>
    </div>
    {verdict.kind === "notAllowed" && <p className="projects-blocked-hint">Кнопка добавит точный id <code>{check.model}</code> в форму разрешённых моделей проекта. Затем сохраните изменения. Выбранная модель не изменится; проверка среды остаётся отдельным условием.</p>}
    {working && <p className="projects-blocked-hint">Альтернативная подтверждённая модель: <code>{working}</code>. Её выбор изменит модель в форме проекта; изменение применяется после сохранения.</p>}
    {routeOpen && <div className="projects-blocked-route">
      <p>Среда подтверждает эти модели:</p>
      {confirmed.length === 0
        ? <p className="projects-help">Список моделей среды пуст — среда не подтвердила ни одной модели.</p>
        : <ul>{confirmed.map((model) => {
          const leaf = leafVerdicts?.[model];
          // A closed project is decided by the server: without its answer the
          // panel says that the route is not checked, and offers nothing.
          const waiting = isRestrictedProject(project) && !leaf;
          const status = modelVerdict({ harness: check.harness, model, confirmed, restricted: isRestrictedProject(project), leafVerdict: leaf });
          return <li key={model}>
            <span className="projects-blocked-route-entry">
              <code>{model}</code>
              <small>{modelRouteTitle(model)}</small>
              <span className={`projects-status projects-status-${status.tone}`}>{waiting ? MODEL_STATUS_WORDS.unverified : status.label}</span>
            </span>
            {status.kind === "works" && !waiting && <button type="button" aria-label={`Поставить модель ${model} в проекте ${project}`}
              onClick={() => onSetModel(model)}>Поставить</button>}
          </li>;
        })}</ul>}
    </div>}
  </div>;
}

/* ---------- Страница проектов ---------- */

/**
 * The first-class Projects screen.
 *
 * It edits only the project routes of the BezHarness launch policy. The model of
 * the incident model and the global allowlist stay in the launch settings,
 * so this page never changes either of them.
 *
 * The list is collapsed: one row per project with the name, the machine, the
 * counts and the time of the last change. The body of a row opens on demand.
 */
export function ProjectsSettings({ onOpenLaunchSettings }: { onOpenLaunchSettings?: () => void } = {}) {
  const draft = useLaunchPolicyDraft({ merge: mergeProjectRoutes });
  const { runtimes, modelOptions } = useRuntimeModels();
  const policy = draft.policy;
  const loading = draft.phase === "loading";
  const loadError = draft.loadError;
  const saving = draft.saving;
  const [newProject, setNewProject] = React.useState("");
  const [adding, setAdding] = React.useState(false);
  const [query, setQuery] = React.useState("");
  const [openCards, setOpenCards] = React.useState<Record<string, boolean>>({});
  const [scrollTo, setScrollTo] = React.useState<string | null>(null);
  const workerParallel = useProjectParallelSettings();
  const knownChats = useKnownProjectPaths(), chats = knownChats ?? [];

  const routes = Object.entries(policy.projectRoutes ?? {});
  const allowed = policy.allowedHarnesses;
  const available = allowed.length > 0 ? allowed : runtimes.map(({ id }) => id);
  const rows = projectRows({
    ruleFolders: routes.map(([project]) => project),
    lists: workerParallel.lists,
    chats,
    aliases: Object.fromEntries(routes.map(([project, route]) => [normalizePath(project), route.aliases ?? []])),
  });
  const needle = query.trim().toLowerCase();
  const visible = needle ? rows.filter((row) => `${row.name} ${row.project}`.toLowerCase().includes(needle)) : rows;
  const harnesses = [...new Set([...available, ...routes.flatMap(([, route]) => route.harnesses)])];
  const confirmed = useHarnessModelCatalog(harnesses);
  // The closed projects are decided by the server: the panel asks it about
  // every rule it shows and writes the answer, never a guess of its own.
  const verdictRequests = routes.flatMap(([project, route]): LeafVerdictRequest[] => {
    if (!isRestrictedProject(project) || !route.harnesses.includes("opencode")) return [];
    const current = (route.models?.opencode ?? policy.models.opencode ?? "").trim();
    const modelIds = modelCandidates("opencode", { policyModels: policy.models, confirmed: confirmed.opencode ?? [], current });
    return modelIds.length > 0 ? [{ project, harness: "opencode", modelIds }] : [];
  });
  const { verdicts: leafVerdicts } = useModelLaunchVerdicts(verdictRequests);
  const valid = routes.every(([project, route]) =>
    project.startsWith("/") && route.harnesses.length > 0
    && route.harnesses.every((harness) => allowed.length === 0 || allowed.includes(harness))
    && route.harnesses.every((harness) => {
      const model = route.models?.[harness] ?? policy.models[harness];
      return Boolean(model?.trim()) && model.length <= 256;
    })
    // A model that is allowed and denied at the same time is ambiguous.
    && conflictingModelEntries(route.allowedModels, route.deniedModels).length === 0
    && (route.allowedModels ?? []).every((model) => model.trim().length > 0 && model.length <= 256)
    && (route.deniedModels ?? []).every((model) => model.trim().length > 0 && model.length <= 256));
  const unsaved = draft.dirty.length > 0;

  React.useEffect(() => {
    if (!scrollTo) return;
    document.getElementById(`projects-models-${scrollTo}`)?.scrollIntoView({ behavior: "smooth", block: "center" });
    setScrollTo(null);
  }, [scrollTo, openCards]);

  const routeOf = (project: string): ProjectLaunchRoute | undefined =>
    routes.find(([key]) => normalizePath(key) === project)?.[1];
  const keyOf = (project: string) => routes.find(([key]) => normalizePath(key) === project)?.[0] ?? project;
  const setRoute = (project: string, next: ProjectLaunchRoute | undefined) => {
    const all = { ...(policy.projectRoutes ?? {}) };
    if (next) all[keyOf(project)] = next;
    else delete all[keyOf(project)];
    draft.edit({ ...policy, projectRoutes: all }, "projectRoutes");
  };
  const commonRoute: CommonProjectRules = { harnesses: available, models: policy.models, fallbackModels: policy.fallbackModels };
  const editable = !saving && !loadError && !loading;
  const openRow = (project: string) => setOpenCards((current) => ({ ...current, [project]: true }));

  return <section className="projects-page" aria-label="Проекты">
    {loadError && <p className="notice bad" role="alert">{draft.phase === "invalid"
      ? `Файл с правилами проектов повреждён, поэтому их пока нельзя менять: ${loadError.replace(/[.\s]+$/, "")}.`
      : projectsLoadNotice(loadError)}</p>}
    <input className="projects-search" type="search" value={query} placeholder="Найти проект"
      aria-label="Найти проект по названию или папке" onChange={(event) => setQuery(event.target.value)} />
    <ul className="rows projects-rows">
      <li>
        <details className="projects-row">
          <summary>
            <span className="projects-row-text"><strong>Общие правила</strong>
              <span className="row-sub">{commonRulesText(available.map((harness) => labelFor(harness, runtimes)), workerParallel.common)}</span></span>
          </summary>
          <div className="projects-row-body">
            <p className="hint">Действуют в каждом проекте, где не заданы свои.</p>
            {available.map((harness) => <p className="projects-common-model" key={harness}>
              <strong>{labelFor(harness, runtimes)}</strong> <span className="row-sub">модель: {policy.models[harness] || "не задана"}</span>
            </p>)}
            <p className="row-sub">Разбор сбоев: {incidentModelRoute(policy) || "модель не задана"}</p>
            {onOpenLaunchSettings && <button type="button" className="btn" onClick={onOpenLaunchSettings}>Изменить общие правила</button>}
          </div>
        </details>
      </li>
      {visible.map((row) => {
        const saved = routeOf(row.project);
        const route = saved ?? { harnesses: [...available] };
        const parallelKey = row.lists[0] ?? row.project;
        const own = (saved ? projectHasOwnRules(saved, commonRoute) : false) || workerParallel.hasOwn(parallelKey);
        const projectVerdicts = leafVerdicts[keyOf(row.project)];
        const checks = saved ? checkProjectModelRoutes(row.project, saved, policy, confirmed, projectVerdicts) : [];
        const blocked = checks.find((check) => check.state === "blocked");
        return <li key={row.project}>
          <ProjectRoutesEditor
            project={row.project}
            name={row.name}
            sub={projectRowSub(row.chatCount, row.lastActivity ? relativeTime(row.lastActivity) : "", knownChats !== undefined)}
            own={own}
            hasRule={Boolean(saved)}
            route={route}
            commonRoute={commonRoute}
            policy={policy}
            runtimes={runtimes}
            modelOptions={modelOptions}
            available={available}
            checks={checks}
            leafVerdicts={projectVerdicts}
            blocked={blocked && <BlockedModelNotice project={row.project} check={blocked} confirmed={confirmed[blocked.harness] ?? []}
              leafVerdicts={projectVerdicts}
              onSetModel={(model) => setRoute(row.project, setRouteModel(route, blocked.harness, model))}
              onAllowModel={() => { setRoute(row.project, updateProjectRouteModelList(route, "allowedModels", blocked.model)); setScrollTo(row.project); }}
              onOpenModels={() => setScrollTo(row.project)} />}
            open={Boolean(openCards[row.project])}
            onOpenChange={(next) => setOpenCards((current) => ({ ...current, [row.project]: next }))}
            disabled={!editable}
            onChange={(next) => setRoute(row.project, next)}
            parallel={workerParallel.parallel(parallelKey)}
            parallelSaving={workerParallel.saving}
            onParallelChange={(value) => workerParallel.update(parallelKey, value)}
            onReset={() => { if (saved) setRoute(row.project, resetProjectRules(saved, commonRoute)); workerParallel.reset(parallelKey); }}
            onRemove={() => setRoute(row.project, undefined)} />
        </li>;
      })}
      {visible.length === 0 && <li className="row-sub">{rows.length === 0 ? "Пастух пока не видел ни одного проекта." : "Ничего не найдено: проверьте название или папку."}</li>}
    </ul>
    {adding ? <div className="card projects-add">
      <label className="field">Папка проекта
        <input type="text" value={newProject} placeholder="/home/user/project" list="projects-known-folders"
          aria-label="Папка нового проекта" disabled={!editable} onChange={(event) => setNewProject(event.target.value)} />
        <datalist id="projects-known-folders">{[...new Set(chats.map((chat) => chat.cwd))].sort().map((path) => <option value={path} key={path} />)}</datalist>
        <span className="hint">Полный путь к папке на машине.</span>
      </label>
      <div className="projects-add-actions">
        <button type="button" className="btn" disabled={!editable || !normalizeProjectKey(newProject).startsWith("/")}
          onClick={() => {
            const key = normalizeProjectKey(newProject);
            if (!key.startsWith("/")) return;
            setRoute(normalizePath(key), { harnesses: [...available] });
            openRow(normalizePath(key));
            setNewProject("");
            setAdding(false);
          }}>Добавить</button>
        <button type="button" className="btn" onClick={() => setAdding(false)}>Отмена</button>
      </div>
    </div> : <button type="button" className="btn projects-add-open" onClick={() => setAdding(true)}>Добавить проект</button>}
    {draft.conflict && draft.conflicts.length === 0 && <p className="notice bad" role="alert">Правила изменились в другой вкладке. Ваши правки остались в форме и не отправлены.{" "}
      <button type="button" className="btn" disabled={saving} onClick={() => void draft.resolveConflict()}>Обновить и применить заново</button>
    </p>}
    {draft.conflicts.length > 0 && <p className="notice bad" role="alert">{`Проект${draft.conflicts.length > 1 ? "ы" : ""} ${draft.conflicts.join(", ")} изменились в другой вкладке. Ваша версия осталась в форме, но не сохранена.`}{" "}
      <button type="button" className="btn" disabled={saving} onClick={() => void draft.reload()}>Перезагрузить и отбросить правки</button>
    </p>}
    {draft.saveError && <p className="notice bad" role="alert">{`Не сохранено: ${explainModelListError(draft.saveError)}`}</p>}
    {unsaved && !valid && <p className="notice wait" role="alert">Проверьте среды и модели: у каждого проекта должна быть включена среда с моделью.</p>}
    {(unsaved || draft.saved) && <div className="projects-save">
      <span role="status">{unsaved ? "Есть несохранённые изменения. Они применятся к новым чатам." : "Сохранено"}</span>
      {unsaved && <button type="button" className="btn main" disabled={!valid || !editable} onClick={() => void draft.save()}>{saving ? "Сохраняем…" : "Сохранить"}</button>}
    </div>}
  </section>;
}
