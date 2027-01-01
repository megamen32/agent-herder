import * as React from "react";
import { executionFromGraph, type WorkflowExecution } from "./workflow-api.js";
import { WorkflowRunTrace } from "./workflow-screen.js";

export function workflowChatCommand(text: string): { runId?: string } | undefined {
  const [command, id, extra] = text.trim().split(/\s+/);
  if (command !== "/workflow") return undefined;
  return id && !extra && id !== "." && id !== ".." ? { runId: id } : {};
}

export function WorkflowChatResult({ runId, onClose }: { runId?: string; onClose: () => void }) {
  const [result, setResult] = React.useState<WorkflowExecution>();
  const [warning, setWarning] = React.useState<string>();
  React.useEffect(() => {
    if (!runId) return;
    const stream = new EventSource(`/api/workflow-runs/${encodeURIComponent(runId)}/graph/stream`);
    stream.onmessage = ({ data }) => {
      try {
        setResult(executionFromGraph(runId, JSON.parse(data)));
        setWarning(undefined);
      } catch {
        setWarning("Не удалось прочитать обновление графа.");
      }
    };
    stream.onerror = () => setWarning(stream.readyState === EventSource.CLOSED
      ? "Граф недоступен. Проверьте ID запуска и вход в пастуха."
      : "Связь прервалась. Жду новых данных…");
    return () => stream.close();
  }, [runId]);
  return <section className="workflow-chat-result" aria-label="Граф запуска в чате">
    <button type="button" className="quiet-button" onClick={onClose}>Закрыть граф</button>
    {!runId ? <p>Введите <code>/workflow ID</code>. ID запуска указан на странице «Процессы».</p>
      : <>{warning && <p role="status">{warning}{result && " Показан последний полученный граф."}</p>}
        {result ? <><h3>{result.workflowName || result.id}</h3><WorkflowRunTrace execution={result} /></>
          : !warning && <p role="status">Загружаю граф запуска…</p>}</>}
  </section>;
}
