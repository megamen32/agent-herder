import * as React from "react";
import { UNFINISHED_PAGE_HREF } from "./session-metadata.js";

/** Recognize an explicit /goal command without matching ordinary text. */
export function parseComposerGoal(text: string): string | null {
  const match = /^\/goal(?:\s+([\s\S]*))?$/u.exec(text.trim());
  return match ? (match[1] ?? "") : null;
}

/** The supervisor documents /goal for OpenCode and ChatGPT only. */
export function supportsComposerGoal(harness: string | undefined): boolean {
  return harness === "opencode" || harness === "chatgpt";
}

export function composerGoalDecision(text: string, harness: string | undefined, allowed: boolean): "ordinary" | "send" | "local" {
  const body = parseComposerGoal(text);
  if (body === null) return "ordinary";
  // Native supervisor separates the command with a space or line break, not a tab.
  return allowed && supportsComposerGoal(harness) && !!body.trim() && /^\/goal[ \r\n]/u.test(text.trim()) ? "send" : "local";
}

export function prefillComposerGoal(text: string): string {
  return parseComposerGoal(text) !== null ? text : "/goal " + text;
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
    {commandUnavailable ? "Команда /goal требует текст и поддерживаемую сессию; сообщение не отправлено. " : "Цели и дела: "}
    <UnfinishedGoalLink />
  </p>;
}
