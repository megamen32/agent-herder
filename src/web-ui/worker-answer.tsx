import * as React from "react";

const outcomes = { done: "Готово", waits: "Ожидает", not_done: "Не завершено" } as const;
const checks = new Set(["tests", "compiled", "no_code", "nothing"]);
const keys = new Set(["outcome", "result", "pr", "checked"]);
const githubPull = /^https:\/\/github\.com\/[A-Za-z0-9_-]+\/[A-Za-z0-9_.-]+\/pull\/[1-9][0-9]*$/;

type Answer = { outcome: keyof typeof outcomes; result: string; pr?: string };

export function parseWorkerAnswer(text: string): Answer | undefined {
  const trimmed = text.trim();
  const fenced = /^```(?:json)?[ \t]*\r?\n([\s\S]*?)\r?\n```$/i.exec(trimmed);
  if (!fenced && !trimmed.startsWith("{")) return;
  let value: unknown;
  try { value = JSON.parse(fenced?.[1] ?? trimmed); } catch { return; }
  if (!value || typeof value !== "object" || Array.isArray(value)) return;
  const { outcome, result, pr, checked } = value as Record<string, unknown>;
  if (outcome !== "done" && outcome !== "waits" && outcome !== "not_done") return;
  if (typeof result !== "string" || !result.trim() || Object.keys(value).some(key => !keys.has(key))) return;
  if ("checked" in value && (typeof checked !== "string" || !checks.has(checked))) return;
  if ("pr" in value && typeof pr !== "string") return;
  return { outcome, result, pr: typeof pr === "string" && githubPull.test(pr) ? pr : undefined };
}

export function WorkerAnswer({ answer }: { answer: Answer }) {
  return <section aria-label="Ответ исполнителя">
    <strong>{outcomes[answer.outcome]}</strong>
    {answer.pr && <> · <a href={answer.pr} target="_blank" rel="noreferrer">PR #{answer.pr.split("/").at(-1)}</a></>}
    <p style={{ whiteSpace: "pre-wrap" }}>{answer.result}</p>
  </section>;
}
