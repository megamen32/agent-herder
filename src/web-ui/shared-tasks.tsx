import React from "react";
import { relativeTimeRu } from "./session-list.js";

/** Общее дело темы: его кидают из любого чата, а агенты разбирают. */
export type SharedTask = {
  topic: string; id: string; text: string; state: string; at?: string; area?: string; assignee?: string;
  note?: string; check?: string; needsOwner?: boolean; left: number;
};
export type SharedTasksAnswer = { tasks: SharedTask[]; failed: string[] };

export const GROUPS = ["Нужен ты", "Застряло", "Никто не взял", "Чинят", "Готово за неделю"] as const;
export type Group = typeof GROUPS[number];

/** Куда попадает дело; отменённые владельцу не показываем. */
export function groupOf(task: SharedTask): Group | null {
  if (task.state === "cancelled") return null;
  if (task.state === "done") return "Готово за неделю";
  if (task.needsOwner) return "Нужен ты";
  if (task.state === "blocked") return "Застряло";
  return task.state === "open" ? "Никто не взял" : "Чинят";
}

export function groupTasks(tasks: readonly SharedTask[]): Array<{ group: Group; tasks: SharedTask[] }> {
  return GROUPS.map((group) => ({ group, tasks: tasks.filter((task) => groupOf(task) === group) })).filter((entry) => entry.tasks.length > 0);
}

/** Предложенное дело ещё не взято: имя без оговорки обмануло бы. */
export function whoText(task: SharedTask): string {
  if (!task.assignee) return "Исполнителя нет";
  return task.state === "open" ? `Предложено ${task.assignee}` : task.assignee;
}

export async function readSharedTasks(request: typeof fetch = fetch): Promise<SharedTasksAnswer> {
  const response = await request("/api/shared-tasks", { credentials: "same-origin", cache: "no-store", headers: { accept: "application/json" } });
  if (!response.ok) throw new Error(`shared_tasks_${response.status}`);
  return await response.json() as SharedTasksAnswer;
}

function TaskRow({ task }: { task: SharedTask }) {
  return <li className="unfinished-row">
    <div className="unfinished-row-head">
      <strong className="shared-task-text">{task.text}</strong>
      {task.at && <time dateTime={task.at} title={new Date(task.at).toLocaleString("ru-RU")}>{relativeTimeRu(task.at)}</time>}
    </div>
    <p className="unfinished-row-meta">
      <span>{whoText(task)}</span>
      {task.area && <span>{task.area}</span>}
      <span>{task.topic}</span>
      {task.left > 0 && <span>Осталось пунктов: {task.left}</span>}
    </p>
    {task.note && <p className="shared-task-note">{task.note}</p>}
  </li>;
}

export function SharedTasksList({ answer }: { answer: SharedTasksAnswer }) {
  const groups = groupTasks(answer.tasks);
  return <>
    {answer.failed.length > 0 && <p className="unfinished-degraded" role="status">Не прочитать темы: {answer.failed.join(", ")}.</p>}
    {groups.length === 0 && <p className="unfinished-empty">Дел нет. Напиши в любом чате «закинь в roadmap: …».</p>}
    {groups.map(({ group, tasks }) => <section key={group}>
      <h2 className="shared-task-group">{group} <small>{tasks.length}</small></h2>
      <ul className="unfinished-list">{tasks.map((task) => <TaskRow key={`${task.topic}/${task.id}`} task={task} />)}</ul>
    </section>)}
  </>;
}

export function SharedTasks(): React.ReactElement {
  const [answer, setAnswer] = React.useState<SharedTasksAnswer>();
  const [failed, setFailed] = React.useState(false);
  const load = React.useCallback(() => {
    setFailed(false);
    readSharedTasks().then(setAnswer, () => setFailed(true));
  }, []);
  React.useEffect(load, [load]);
  return <section className="shared-tasks" aria-label="Общий список дел">
    <header><h1>Общий список дел</h1></header>
    {failed && <p role="alert" className="unfinished-error">Список не загрузился. <button type="button" onClick={load}>Повторить</button></p>}
    {answer && <SharedTasksList answer={answer} />}
  </section>;
}
