import * as React from "react";
import { NAVIGATION_GROUPS, PHONE_NAVIGATION, SECTIONS, sectionHref, type NavigationId, type SectionId } from "./sections.js";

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
  new: "M12 5v14M5 12h14",
  jobs: "M4 6h16v14H4ZM4 10h16M8 3v5M16 3v5M12 13v3l2 1",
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
