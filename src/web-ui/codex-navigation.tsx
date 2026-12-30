import { workflowReadRetryDelay } from "./workflow-api.js";
import * as React from "react";
import "./resources-page.css";

/** Разделы сайта: название, пояснение и место в меню. Чистые данные, общие для меню и заголовков. */
export type SectionId = "chat" | "unfinished" | "questions" | "workflows" | "jobs" | "resources" | "search" | "machines" | "statistics" | "quota" | "logs" | "projects" | "settings";

export const SECTIONS: Record<SectionId, { label: string; lead: string }> = {
  chat: { label: "Чаты", lead: "Разговоры с агентами на всех машинах." },
  unfinished: { label: "Дела", lead: "Что делают агенты, что застряло и что ждёт вашего решения." },
  questions: { label: "Вопросы", lead: "Что агенты ждут от вас. Ответьте здесь или откройте исходную сессию." },
  workflows: { label: "Процессы", lead: "Сценарии, которые пастух запускает и доводит до конца сам." },
  jobs: { label: "Расписание", lead: "Что запустится само и что уже выполнено в фоне." },
  resources: { label: "Ресурсы", lead: "Что занято, кто ждёт и сколько памяти и ядер нужно сборкам." },
  search: { label: "Поиск", lead: "Находите нужные слова в разговорах с агентами." },
  machines: { label: "Машины", lead: "Где работают агенты и есть ли с ними связь." },
  statistics: { label: "Статистика", lead: "Сколько работали агенты, на каких моделях и как долго." },
  quota: { label: "Лимиты", lead: "Сколько осталось у подписок и на что ушло." },
  logs: { label: "Журнал", lead: "Что происходит внутри пастуха прямо сейчас." },
  projects: { label: "Проекты", lead: "Какие модели и среды можно запускать в каждом проекте." },
  settings: { label: "Настройки", lead: "Как пастух раздаёт дела и что ему разрешено." },
};

export type NavigationId = SectionId | "new" | "menu";
/** Порядок меню. Между группами отступ. */
/** Why a list did not load, in the words of the owner; empty when the server gave no reason a person can use. */
export const readProblem = (error: unknown): string => {
  const code = error instanceof Error ? error.message : String(error ?? "");
  if (code === "owner_sso_unavailable") return "Проверка входа не отвечает, попробуем ещё раз сами.";
  if (code === "owner_sso_required") return "Вход закончился: обновите страницу и войдите снова.";
  return /failed to fetch|networkerror|load failed/i.test(code) ? "Нет связи с пастухом, попробуем ещё раз сами." : "";
};

/** How long to wait before the same read again; nothing when it must not repeat: a write may already have happened. */
export const readAgainAfter = (method: string | undefined, error: string | undefined, attempt: number): number | undefined =>
  (method ?? "GET").toUpperCase() === "GET" ? workflowReadRetryDelay({ code: error }, attempt) : undefined;

/** Reads and writes of the panel. A full server refuses a read at once, so the page asks again instead of the person. */
export const createApi = (send: typeof fetch = (path, init) => fetch(path, init), wait = (ms: number) => new Promise<void>(done => setTimeout(done, ms))) =>
  async <T,>(path: string, init?: RequestInit): Promise<T> => {
    for (let attempt = 0; ; attempt++) {
      const response = await send(path, { ...init, headers: { "content-type": "application/json", ...(init?.headers || {}) } });
      if (response.ok) return response.json() as Promise<T>;
      const failure = await response.json().catch(() => undefined) as { error?: string } | undefined;
      const delay = init?.signal?.aborted ? undefined : readAgainAfter(init?.method, failure?.error, attempt);
      if (delay === undefined) throw new Error(failure?.error || `${response.status} ${response.statusText}`);
      await wait(delay);
    }
  };

export const NAVIGATION_GROUPS: readonly (readonly NavigationId[])[] = [
  ["new", "chat", "questions", "unfinished", "workflows", "jobs", "resources"],
  ["search", "machines", "statistics", "quota", "logs"],
  ["projects", "settings", "menu"],
];
/** На телефоне внизу помещаются пять кнопок, остальное открывает «Ещё». */
export const PHONE_NAVIGATION: readonly NavigationId[] = ["chat", "questions", "new", "unfinished", "menu"];
export const phoneMenuSections = (): SectionId[] =>
  NAVIGATION_GROUPS.flat().filter((id): id is SectionId => id in SECTIONS && !PHONE_NAVIGATION.includes(id));

export const PAGE_PATHS = {
  chat: "/",
  unfinished: "/unfinished",
  questions: "/questions",
  workflows: "/workflows",
  jobs: "/jobs",
  resources: "/resources",
  search: "/search",
  machines: "/machines",
  statistics: "/statistics",
  quota: "/limits",
  logs: "/logs",
  projects: "/projects",
  settings: "/settings",
  harnesses: "/harnesses",
  hooks: "/hooks",
  autopilot: "/autopilot",
  autocontinue: "/autocontinue",
  "launch-policy": "/launch-policy",
} as const satisfies Record<HerderPage, string>;

export const pagePath = (page: HerderPage): string => PAGE_PATHS[page];

/** Какой пункт меню подсветить для адреса страницы. */
export function sectionOfPage(page: string): SectionId {
  if (page in SECTIONS) return page as SectionId;
  return ["harnesses", "hooks"].includes(page) ? "settings" : "chat";
}
export const sectionHref = (id: SectionId, _path = "/"): string => pagePath(id);

export const SETTINGS_TABS = ["projects", "settings", "harnesses", "hooks"] as const;
export const AUTOMATION_PAGES = ["autocontinue", "autopilot", "launch-policy"] as const;
export type HerderPage = SectionId | (typeof SETTINGS_TABS)[number] | (typeof AUTOMATION_PAGES)[number];

export const pageFromSearch = (search: string): HerderPage => {
  const page = new URLSearchParams(search).get("page");
  return ["statistics","search","machines","projects","settings","harnesses","hooks","jobs","resources","workflows","unfinished","questions","autopilot","autocontinue","launch-policy","logs","quota"].includes(page || "") ? page as HerderPage : "chat";
};

export const pageFromLocation = (pathname: string, search: string): HerderPage => {
  if (pathname === "/") return pageFromSearch(search);
  const entry = (Object.entries(PAGE_PATHS) as [HerderPage, string][]).find(([, path]) => path === pathname);
  return entry?.[0] ?? "chat";
};
export const legacyPagePath = (search: string): string | undefined => {
  const page = pageFromSearch(search);
  return page === "chat" ? undefined : pagePath(page);
};

/** Что открыто на адресе страницы. Всегда открыт ровно один экран. */
export const screensOf = (page: HerderPage) => ({
  work: (["workflows", "unfinished", "logs", "questions", "resources"] as const).find(item => item === page),
  settingsTab: SETTINGS_TABS.find(item => item === page),
  automation: AUTOMATION_PAGES.find(item => item === page),
  search: page === "search", fleet: page === "machines", jobs: page === "jobs", statistics: page === "statistics", quota: page === "quota",
});

/** Заголовок экрана: одинаковый на всех страницах. Свои title и lead нужны только вложенным экранам. */
export function PageHead({ section, title, lead, children }: { section?: SectionId; title?: string; lead?: React.ReactNode; children?: React.ReactNode }) {
  const own = section && SECTIONS[section];
  const text = lead ?? own?.lead;
  return <header className="page-head">
    <div><h1>{title ?? own?.label}</h1>{text && <p>{text}</p>}</div>
    {children && <div className="page-actions">{children}</div>}
  </header>;
}

/** Экран раздела: своя прокрутка, общая ширина и заголовок. */
export function PageFrame({ section, label, children }: { section?: SectionId; label?: string; children: React.ReactNode }) {
  return <section className={`page-scroll${section ? ` page-${section}` : ""}`} aria-label={label ?? (section && SECTIONS[section].label)}>
    <div className="page">{section && <PageHead section={section} />}{children}</div>
  </section>;
}

type NavigationProps = {
  active: SectionId;
  chatsOpen: boolean;
  menuOpen: boolean;
  onSection: (id: SectionId) => void;
  onNew: () => void;
  onMenu: () => void;
};

const paths: Record<NavigationId, string> = {
  chat: "M4 5h16v11H11l-5 4v-4H4Z",
  questions: "M4 4h16v13H11l-5 4v-4H4ZM9 8a3 3 0 1 1 3 3v1M12 14h.01",
  new: "M12 5v14M5 12h14",
  jobs: "M4 6h16v14H4ZM4 10h16M8 3v5M16 3v5M12 13v3l2 1",
  resources: "M4 5h16v6H4ZM4 13h16v6H4ZM7 8h.01M7 16h.01",
  workflows: "M5 5h5v5H5ZM14 5h5v5h-5ZM9 15h6v5H9ZM10 7.5h4M16.5 10v3.5H12M7.5 10v3.5H12",
  unfinished: "M4 6l1.5 1.5L8 5M4 12.5 5.5 14 8 11.5M4 19l1.5 1.5L8 18M12 6.5h8M12 13h8M12 19.5h8",
  statistics: "M4 20V12M10 20V4M16 20V9M22 20H2",
  machines: "M3 4h18v12H3ZM8 21h8M12 16v5",
  search: "M10.5 3a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15ZM16 16l5 5",
  projects: "M3 6h7v6H3ZM14 6h7v6h-7ZM3 16h7v4H3ZM14 16h7v4h-7Z",
  settings: "M4 6h16M4 12h16M4 18h16M8 3v6M16 9v6M10 15v6",
  quota: "M4 18a8 8 0 1 1 16 0M12 18l4-6",
  logs: "M4 4h16v12H4ZM8 20h8M12 16v4M7 8h10M7 12h6",
  menu: "M4 6h16M4 12h16M4 18h16",
};

const labelOf = (id: NavigationId): string => id === "new" ? "Новый чат" : id === "menu" ? "Ещё" : SECTIONS[id].label;

export function CodexNavigation(props: NavigationProps) {
  const run = (id: NavigationId) => id === "new" ? props.onNew() : id === "menu" ? props.onMenu() : props.onSection(id);
  const items = NAVIGATION_GROUPS.flat().map(id => ({ id, label: labelOf(id), action: () => run(id) }));
  const dialog = React.useRef<HTMLDialogElement>(null);
  const [query, setQuery] = React.useState("");
  const matches = items.filter(item => item.label.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()));
  const openCommands = React.useCallback(() => {
    setQuery("");
    dialog.current?.showModal();
  }, []);
  React.useEffect(() => {
    const shortcut = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        if (dialog.current?.open) dialog.current.close();
        else openCommands();
      }
    };
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, [openCommands]);
  const runCommand = (action: () => void) => {
    dialog.current?.close();
    action();
  };
  const entry = (id: NavigationId, index: number, group: number) => {
    const label = labelOf(id);
    const selected = id === "menu" ? props.menuOpen : id === props.active && (id !== "chat" || props.chatsOpen);
    const className = `nav-item nav-item-${id}${id === "menu" ? " nav-menu-toggle" : ""}${group > 0 && index === 0 ? " nav-gap" : ""}${PHONE_NAVIGATION.includes(id) ? " nav-on-phone" : ""}${selected ? " active" : ""}`;
    const content = <><svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round"><path d={paths[id]} /></svg><span className="nav-label">{label}</span></>;
    const order = { "--phone-order": PHONE_NAVIGATION.indexOf(id) } as React.CSSProperties;
    if (id === "new" || id === "menu") return <button key={id} type="button" style={order} aria-expanded={id === "menu" ? props.menuOpen : undefined} className={className} onClick={() => run(id)}>{content}</button>;
    // Настоящая ссылка: обычный клик переключает экран без перезагрузки,
    // а средний клик / «открыть в новой вкладке» открывает раздел по адресу.
    return <a key={id} href={sectionHref(id, window.location.pathname)} style={order} aria-current={selected ? "page" : undefined} aria-controls={id === "chat" ? "herder-chat-list" : undefined} className={className}
      onClick={(event) => { if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return; event.preventDefault(); run(id); }}>{content}</a>;
  };
  return <><nav className="codex-navigation" aria-label="Основная навигация">
    <div className="nav-brand"><img src="/assets/herder-icon.svg" alt="" />Пастух</div>
    <div className="codex-navigation-items">{NAVIGATION_GROUPS.map((group, number) => group.map((id, index) => entry(id, index, number)))}</div>
    <button type="button" className="command-trigger" aria-label="Палитра команд" aria-keyshortcuts="Meta+K Control+K" title="Палитра команд (⌘K / Ctrl+K)" onClick={openCommands}>
      Перейти к… <kbd aria-hidden="true">⌘K</kbd>
    </button>
  </nav>
    <dialog ref={dialog} className="command-dialog" aria-label="Палитра команд"
      onClick={event => { if (event.target === dialog.current) dialog.current.close(); }}
      onKeyDown={event => {
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
        const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>(".command-results button"));
        if (!buttons.length) return;
        event.preventDefault();
        const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const next = event.key === "ArrowDown" ? index + 1 : index < 0 ? buttons.length - 1 : index - 1;
        buttons[(next + buttons.length) % buttons.length].focus();
      }}>
      <div className="command-search">
        <input autoFocus aria-label="Поиск команды" placeholder="Найти команду…" value={query} onChange={event => setQuery(event.target.value)}
          onKeyDown={event => { if (event.key === "Enter" && matches[0]) runCommand(matches[0].action); }} />
        <button type="button" aria-label="Закрыть палитру" onClick={() => dialog.current?.close()}>Esc</button>
      </div>
      <div className="command-results">{matches.map(item =>
        <button type="button" key={item.id} onClick={() => runCommand(item.action)}>{item.label}</button>
      )}{matches.length === 0 && <p role="status">Команд не найдено</p>}</div>
    </dialog></>;
}

type ResourceRow = {
  resource_ref: string;
  what?: string;
  status?: "running" | "waiting";
  holder?: string;
  waiting?: string;
  queue?: string[];
  unavailable?: boolean;
  since?: number;
  memory?: { expected_gb?: number; taken_gb?: number };
  cores?: { expected?: number; taken?: number };
};
type ResourceResponse = { resources?: ResourceRow[]; warnings?: string[] };
type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

const number = (value: number | undefined, digits = 1): string => typeof value === "number" ? value.toFixed(digits).replace(/\.0$/, "") : "—";
const since = (value: number | undefined): string => typeof value === "number"
  ? new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" }).format(new Date(value * 1000))
  : "—";

export function ResourcesPage({ request }: { request: Request }): React.ReactElement {
  const [rows, setRows] = React.useState<ResourceRow[]>([]);
  const [warnings, setWarnings] = React.useState<string[]>([]);
  const [error, setError] = React.useState<string>();
  const load = React.useCallback(async () => {
    try {
      const result = await request<ResourceResponse>("/api/resources");
      setRows(Array.isArray(result.resources) ? result.resources : []);
      setWarnings(Array.isArray(result.warnings) ? result.warnings : []);
      setError(undefined);
    } catch (cause) {
      setError((cause as Error).message);
    }
  }, [request]);
  React.useEffect(() => { void load(); }, [load]);

  return <div className="resources-page">
    <div className="resources-toolbar"><span>Общие ресурсы пастуха: кто работает и кто ждёт.</span><button type="button" className="quiet-button" onClick={() => void load()}>Обновить</button></div>
    {error ? <p role="alert" className="resources-message">Не удалось прочитать ресурсы: {error}</p> : null}
    {warnings.map((warning) => <p role="status" className="resources-message" key={warning}>{warning}</p>)}
    <div className="resources-grid">
      {rows.map((row) => {
        const status = row.status ?? (row.holder ? "running" : row.queue?.length ? "waiting" : "free");
        const state = row.unavailable ? "неизвестно" : status === "running" ? "занят" : status === "waiting" ? "ждёт" : "свободен";
        const waiters = row.waiting ?? row.queue?.join(", ");
        return <article className="resource-card" key={row.resource_ref}>
          <header><div><h2>{row.what || row.resource_ref}</h2><code>{row.resource_ref}</code></div><span className={`resource-state resource-state-${status}`}>{state}</span></header>
          {row.holder && <p className="resource-owner">Кто работает: {row.holder}</p>}
          {waiters && <p className="resource-owner">Кто ждёт: {waiters}</p>}
          {row.since !== undefined && <p className="resource-since">С {since(row.since)}</p>}
          {row.memory || row.cores ? <dl className="resource-facts">
            {row.memory && <><dt>Память (занято / ожидается)</dt><dd>{number(row.memory.taken_gb)} / {number(row.memory.expected_gb)} ГБ</dd></>}
            {row.cores && <><dt>Ядра (занято / ожидается)</dt><dd>{number(row.cores.taken)} / {number(row.cores.expected)}</dd></>}
          </dl> : null}
        </article>;
      })}
    </div>
    {!error && rows.length === 0 ? <p className="resources-message">Нет записей о ресурсах.</p> : null}
  </div>;
}
