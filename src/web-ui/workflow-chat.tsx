import * as React from "react";
import { createWorkflowClient, type WorkflowExecution } from "./workflow-api.js";
import { WorkflowRunTrace } from "./workflow-screen.js";

const client = createWorkflowClient();

export function workflowChatCommand(text: string): { runId?: string } | undefined {
  const [command, id, extra] = text.trim().split(/\s+/);
  if (command !== "/workflow") return undefined;
  return id && !extra && id !== "." && id !== ".." ? { runId: id } : {};
}

export function WorkflowChatResult({ runId, onClose }: { runId?: string; onClose: () => void }) {
  const [result, setResult] = React.useState<WorkflowExecution | string>();
  React.useEffect(() => {
    if (!runId) return;
    let active = true;
    void client.inspectRun(runId).then(
      execution => { if (active) setResult(execution); },
      error => { if (active) setResult(error instanceof Error ? error.message : String(error)); },
    );
    return () => { active = false; };
  }, [runId]);
  return <section className="workflow-chat-result" aria-label="Граф запуска в чате">
    <button type="button" className="quiet-button" onClick={onClose}>Закрыть граф</button>
    {!runId ? <p>Введите <code>/workflow ID</code>. ID запуска указан на странице «Процессы».</p>
      : typeof result === "string" ? <p role="alert">Не удалось загрузить запуск: {result}</p>
      : result ? <><h3>{result.workflowName || result.id}</h3><WorkflowRunTrace execution={result} /></>
      : <p role="status">Загружаю граф запуска…</p>}
  </section>;
}
