import * as React from "react";
import type {SessionListSettings} from "./session-list.js";

/**
 * The chat list page decides here what it shows and which words it uses.
 * Components in session-sidebar.tsx only draw the answers.
 */

/** Какой срез сессий показывает список. */
export type SessionStatusFilter = "working" | "waiting" | "all";

export type SessionQuickFilterCounts = {
  /** Сессии, которые сейчас работают или ждут ввода. */
  working: number;
  /** Сессии, которые стоят и готовы принять задачу. */
  waiting: number;
  /** Сколько сессий каждой среды в загруженном списке. */
  byHarness: { harness: string; count: number }[];
  /** Сколько сессий загружено всего. */
  total: number;
};

/** Короткая подпись среды. */
export function harnessLabel(harness: string): string {
  const known: Record<string, string> = {
    codex: "Codex", zcode: "ZCode", opencode: "OpenCode", "minimax-code": "MiniMax Code", chatgpt: "ChatGPT",
    zai: "Z.ai", "browser-chat": "Старые чаты браузера", hermes: "Hermes", fastagent: "Fast Agent", qoder: "Qoder",
    claude: "Claude", "claude-web": "Claude Web", "codex-cloud": "Codex Cloud",
  };
  return known[harness] || harness;
}

/** The period the counts on the chips belong to. */
export function chatPeriodLabel(scope: string): string {
  return scope === "recent" ? "За сутки" : scope === "running" ? "Сейчас" : "За всё время";
}

const ID_LIKE = [
  /^(ses|sess|session|thread|chat|run)[_:-]/i,
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i,
  /^(?=.*\d)[A-Za-z0-9_-]{20,}$/,
];
const PATH_LIKE = [/^(\/|~\/|\.\/)/, /^[\w.-]+\/[\w./-]*$/];

function machineLike(title: string, id: string): boolean {
  const text = title.trim();
  return !text || text === id || ID_LIKE.some(rule => rule.test(text)) || (!/\s/.test(text) && PATH_LIKE.some(rule => rule.test(text)));
}

function firstWords(text: string, limit = 48): string {
  const clean = text.replace(/\s+/g, " ").trim();
  if (clean.length <= limit) return clean;
  const cut = clean.slice(0, limit + 1);
  const space = cut.lastIndexOf(" ");
  return `${(space > 20 ? cut.slice(0, space) : clean.slice(0, limit)).replace(/[\s,.;:–-]+$/, "")}…`;
}

/** The name a person sees: never a path, an id or nothing. */
export function chatListTitle(session: {id: string; title?: string; lastMessage?: string; meta?: Record<string, unknown>}): string {
  // A comment for machines is no title, and of a file before the words its name is enough.
  const title = (session.title ?? "").replace(/<!--.*?-->/gs, "").trim().replace(/^(?:~|\.)?\/\S*\/([^\s/]+)(?=\s+\S)/, "$1");
  if (!machineLike(title, session.id)) return title;
  const goal = typeof session.meta?.activityGoal === "string" ? session.meta.activityGoal : "";
  const task = [goal, session.lastMessage ?? ""].map(text => text.trim()).find(text => text && !machineLike(text, session.id));
  return task ? firstWords(task) : "Чат без названия";
}

export type ChatRowState = {tone: "ok" | "wait" | "bad"; word: string};

/** A dot and a word only when the chat works, waits or broke. */
export function chatRowState(input: {statusClass: string; status: string; needsPermission?: boolean}): ChatRowState | undefined {
  if (input.needsPermission) return {tone: "wait", word: "Ждёт вашего решения"};
  if (input.statusClass === "running") return {tone: "ok", word: "Работает"};
  if (input.statusClass === "waiting") return {tone: "wait", word: input.status === "waiting" ? "Ждёт выбора" : "Ждёт ответа"};
  if (input.statusClass === "idle") return {tone: "wait", word: "Ждёт задачи"};
  if (input.statusClass === "error") return {tone: "bad", word: "Ошибка"};
  return undefined;
}

const SORT_WORDS: Record<string, string> = {title: "по названию", created: "по дате создания", harness: "по среде", cwd: "по папке", status: "по состоянию"};

/** Active filters in plain words; the period is said next to the chips. */
export function chatFilterSummary(input: {settings: SessionListSettings; searchQuery: string; quickStatus?: SessionStatusFilter; hosts: readonly {hostId: string; label: string}[]}): string[] {
  const {settings} = input;
  const host = settings.hostId ? input.hosts.find(item => item.hostId === settings.hostId)?.label ?? "одна машина" : "";
  const folder = (path: string) => path ? `папка ${path.replace(/\/+$/, "").split("/").pop() || path}` : "";
  const query = input.searchQuery.trim();
  return [
    host, settings.harness ? harnessLabel(settings.harness) : "", folder(settings.cwd),
    settings.project ? `проект ${settings.project.replace(/\/+$/, "").split("/").pop()}` : "",
    query ? `«${query}»` : "",
    input.quickStatus === "waiting" ? "Ждут" : input.quickStatus === "working" ? "Работают" : "",
    settings.startedBy === "agents" ? "чаты агентов" : "",
    settings.showAll ? "" : "без завершённых",
    settings.sort !== "activity" ? SORT_WORDS[settings.sort] ?? "" : "",
  ].filter(Boolean);
}

/** «Показать ещё» says how many chats are still behind it. */
export function moreChatsLabel(shown: number, total: number | undefined): string | undefined {
  if (total === undefined || total <= shown) return undefined;
  return `Показать ещё · осталось ${total - shown}`;
}

type ListAnswer = {total: number; warming: boolean; partial?: boolean; options: {harnesses: readonly string[]}};
/** Right after a restart no agent has answered yet: that is a list on its way, not an empty one. */
export function listStillComing(page: ListAnswer | undefined): boolean {
  return !page || (!page.total && (page.warming || (page.partial === true && !page.options.harnesses.length)));
}

const LIVE = new Set(["running", "needs_input", "waiting", "idle"]);
/** The start page offers up to three chats that work or wait now. */
export function welcomeChats<T extends {session: {status: string; needsPermission?: boolean}}>(entries: readonly T[]): T[] {
  return entries.filter(entry => entry.session.needsPermission || LIVE.has(entry.session.status)).slice(0, 3);
}

/** The muted line under the title of an open chat. */
export function chatHeadLine(input: {state: string; agent: string; machine: string}): string {
  return [input.state, input.agent ? harnessLabel(input.agent) : "", input.machine].filter(Boolean).join(" · ");
}

/** Only a chosen chat that vanished from the list is closed; nothing is opened on its own. */
export function shouldClearSelection(activeKey: string | undefined, deepLinkKey: string | undefined, visibleKeys: readonly string[]): boolean {
  return Boolean(activeKey && activeKey !== deepLinkKey && !visibleKeys.includes(activeKey));
}

/** A pressed chip pressed again turns the state filter off. */
export function nextQuickStatus(current: SessionStatusFilter, clicked: SessionStatusFilter): SessionStatusFilter {
  return current === clicked ? "all" : clicked;
}

export type SessionQuickFiltersProps = {
  counts: SessionQuickFilterCounts;
  status: SessionStatusFilter;
  period: string;
  onStatusChange: (status: SessionStatusFilter) => void;
};

/** One row of state chips; the period says what the numbers count. */
export function SessionQuickFilters({counts, status, period, onStatusChange}: SessionQuickFiltersProps) {
  const chips: {key: SessionStatusFilter; label: string; count?: number; pressed: boolean}[] = [
    {key: "working", label: "Работают", count: counts.working, pressed: status === "working"},
    {key: "waiting", label: "Ждут", count: counts.waiting, pressed: status === "waiting"},
  ];
  return <div className="session-quick-filters" role="group" aria-label={`Состояние чатов, ${period.toLowerCase()}`}>
    <span className="chat-chip-period">{period}</span>
    {chips.map(chip => <button key={chip.key} type="button" className={`session-quick-chip${chip.pressed ? " pressed" : ""}`}
      aria-pressed={chip.pressed} onClick={() => onStatusChange(nextQuickStatus(status, chip.key))}
      title={chip.pressed ? "Показать все чаты" : `Показать только: ${chip.label.toLowerCase()}`}>
      <span>{chip.label}</span>{chip.count !== undefined && <b>{chip.count}</b>}
    </button>)}
  </div>;
}
