import * as React from "react";
import { LOGS_PAGE_HREF, LOGS_NEW_TAB_LABEL, LogsPage } from "./logs-console.js";
import { UNFINISHED_PAGE_HREF, UnfinishedPage } from "./session-metadata.js";

export { LOGS_PAGE_HREF, LOGS_NEW_TAB_LABEL } from "./logs-console.js";

/** Страницы со своим адресом, которые не поднимают рабочее место с чатами. */
export function standalonePage(search: string): React.ReactElement | null {
  switch (new URLSearchParams(search).get("page")) {
    case "logs": return <LogsPage />;
    case "unfinished": return <UnfinishedPage />;
    default: return null;
  }
}

type NavigationProps = {
  active: "chat" | "jobs" | "workflows" | "statistics" | "machines" | "search" | "projects" | "settings" | "logs";
  chatsOpen: boolean;
  menuOpen: boolean;
  onSettings: () => void;
  onChat: () => void;
  onNew: () => void;
  onJobs: () => void;
  onWorkflows: () => void;
  onStatistics: () => void;
  onMachines: () => void;
  onSearch: () => void;
  onProjects: () => void;
  onMenu: () => void;
};

const paths = {
  chat: "M3 10 12 3l9 7v10H15v-6H9v6H3Z",
  new: "M12 5v14M5 12h14",
  jobs: "M8 4H5v17h14V4h-3M8 3h8v4H8ZM8 12h8M8 16h5",
  workflows: "M5 5h5v5H5ZM14 5h5v5h-5ZM9 15h6v5H9ZM10 7.5h4M16.5 10v3.5H12M7.5 10v3.5H12",
  unfinished: "M12 3a9 9 0 1 0 9 9M12 7v5l3 2M16 4h5v5",
  statistics: "M4 20V12M10 20V4M16 20V9M22 20H2",
  machines: "M3 4h18v12H3ZM8 21h8M12 16v5",
  search: "M10.5 3a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15ZM16 16l5 5",
  projects: "M3 6h7v6H3ZM14 6h7v6h-7ZM3 16h7v4H3ZM14 16h7v4h-7Z",
  settings: "M4 6h16M4 12h16M4 18h16M8 3v6M16 9v6M10 15v6",
  logs: "M4 4h16v12H4ZM8 20h8M12 16v4M7 8h10M7 12h6",
  menu: "M4 6h16M4 12h16M4 18h16",
};

// Каждому разделу — свой адрес (?page=<раздел>): ссылку можно открыть в новой
// вкладке или в отдельном окне, а адресная строка всегда отражает экран.
const pageHref = (page: "chat" | "projects" | "machines" | "search" | "jobs" | "workflows" | "statistics" | "logs" | "settings"): string => {
  const url = new URL(window.location.href);
  if (page === "chat") url.searchParams.delete("page"); else url.searchParams.set("page", page);
  url.hash = "";
  return `${url.pathname}${url.search}`;
};

export function CodexNavigation(props: NavigationProps) {
  const items: Array<{ id: keyof typeof paths; label: string; shortLabel?: string; action: () => void; href?: string }> = [
    { id: "chat", label: "Чаты", action: props.onChat, href: pageHref("chat") },
    { id: "new", label: "Новый чат", action: props.onNew },
    { id: "projects", label: "Проекты", action: props.onProjects, href: pageHref("projects") },
    { id: "machines", label: "Машины", action: props.onMachines, href: pageHref("machines") },
    { id: "search", label: "Поиск", action: props.onSearch, href: pageHref("search") },
    { id: "jobs", label: "Запланированные задачи", shortLabel: "Задачи", action: props.onJobs, href: pageHref("jobs") },
    { id: "workflows", label: "Рабочие процессы", shortLabel: "Процессы", action: props.onWorkflows, href: pageHref("workflows") },
    { id: "unfinished", label: "Начато, но не закончено", shortLabel: "Не закончено", action: () => window.location.assign(UNFINISHED_PAGE_HREF), href: UNFINISHED_PAGE_HREF },
    { id: "statistics", label: "Статистика", action: props.onStatistics, href: pageHref("statistics") },
    { id: "logs", label: LOGS_NEW_TAB_LABEL, shortLabel: "Логи", action: () => window.open(LOGS_PAGE_HREF, "_blank", "noopener"), href: LOGS_PAGE_HREF },
    { id: "settings", label: "Настройки", action: props.onSettings, href: pageHref("settings") },
    { id: "menu", label: "Ещё", action: props.onMenu },
  ];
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
  return <><nav className="codex-navigation" aria-label="Основная навигация">
    <div className="codex-navigation-items">{items.map((item) => {
      const selected = item.id === "chat"
        ? props.active === "chat" && props.chatsOpen
        : item.id === "menu"
          ? props.menuOpen
          : item.id === props.active;
      const className = `nav-item-${item.id} ${item.id === "menu" ? "nav-menu-toggle " : ""}${selected ? "active" : ""}`;
      const icon = <svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d={paths[item.id]} /></svg>;
      const label = <span className="nav-label">{item.shortLabel ?? item.label}</span>;
      const href = item.href;
      if (href === undefined) return <button key={item.id} type="button" title={item.label} aria-label={item.label} aria-controls={item.id === "chat" ? "herder-chat-list" : undefined} aria-expanded={item.id === "chat" ? props.chatsOpen : item.id === "menu" ? props.menuOpen : undefined} aria-pressed={item.id === "menu" ? undefined : selected} className={className} onClick={item.action}>{icon}{label}</button>;
      if (item.id === "logs") return <a key={item.id} href={href} target="_blank" rel="noopener" title={item.label} aria-label={item.label} className={className}>{icon}{label}</a>;
      // Настоящая ссылка: обычный клик переключает экран без перезагрузки,
      // а средний клик / «открыть в новой вкладке» открывает раздел по адресу.
      return <a key={item.id} href={href} title={item.label} aria-label={item.label} aria-controls={item.id === "chat" ? "herder-chat-list" : undefined} aria-expanded={item.id === "chat" ? props.chatsOpen : undefined} aria-current={selected ? "page" : undefined} className={className} onClick={(event) => { if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return; event.preventDefault(); item.action(); }}>{icon}{label}</a>;
    })}</div>
    <button type="button" className="command-trigger" aria-label="Палитра команд" aria-keyshortcuts="Meta+K Control+K" title="Палитра команд (⌘K / Ctrl+K)" onClick={openCommands}>
      <span aria-hidden="true">⌘</span><span className="nav-label">Команды</span>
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
