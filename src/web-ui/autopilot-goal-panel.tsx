import * as React from "react";
import { UNFINISHED_PAGE_HREF } from "./session-metadata.js";

/** Keep an explicit /goal command local: it must never become a native prompt. */
export function parseComposerGoal(text: string): string | null {
  const match = /^\/goal(?:\s+([\s\S]*))?$/u.exec(text.trim());
  return match ? (match[1] ?? "") : null;
}

/** The Rust goal-control handlers are unavailable. This is a read-only link,
 * not a goal editor or a claim that the selected session has no goal.
 * Open separately so the current composer draft remains in the chat. */
export function UnfinishedGoalLink({ menuItem, onClick }: { menuItem?: boolean; onClick?: () => void } = {}) {
  return <a href={UNFINISHED_PAGE_HREF} target="_blank" rel="noopener" role={menuItem ? "menuitem" : undefined} onClick={onClick}>
    Незавершённая работа ↗
  </a>;
}

export function AutopilotGoalPanel({ commandUnavailable = false }: { commandUnavailable?: boolean } = {}) {
  return <p className="composer-goal-link" role="status">
    {commandUnavailable ? "Команда /goal недоступна; сообщение не отправлено. " : "Цели и дела: "}
    <UnfinishedGoalLink />
  </p>;
}
