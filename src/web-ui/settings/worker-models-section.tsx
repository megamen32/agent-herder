import * as React from "react";
import { emptyProject, fromText, SIZES, toText, type ListsText, type ProjectText, type Size, type WorkerModels, type WorkerModelsText } from "./worker-models.js";

const URL = "/api/settings/worker-models";
const MEANING: Record<Size, string> = { S: "поиск, правка по образцу", M: "понятная работа", L: "трудное или неясное" };
type Answer = { models: WorkerModels; problem?: string | null; error?: string };

async function ask(init?: RequestInit): Promise<Answer> {
  const response = await fetch(URL, init);
  const answer = await response.json().catch(() => ({})) as Answer;
  if (!response.ok) throw new Error(answer.error ?? "Настройка моделей недоступна.");
  return answer;
}

function Lists({ of, value, empty, onChange }: { of: string; value: ListsText; empty: string; onChange: (value: ListsText) => void }) {
  return <div className="worker-models-grid">{SIZES.map((size) => <label key={size}>
    <span><strong>{size}</strong><small>{MEANING[size]}</small></span>
    <textarea rows={5} aria-label={`${of}, размер ${size}`} placeholder={empty} value={value[size]} onChange={(event) => onChange({ ...value, [size]: event.target.value })} />
  </label>)}</div>;
}

export function WorkerModelsSection() {
  const [draft, setDraft] = React.useState<WorkerModelsText>();
  const [busy, setBusy] = React.useState(false);
  const [notice, setNotice] = React.useState("");
  const [error, setError] = React.useState("");
  const run = async (init: RequestInit | undefined, done: string) => {
    setBusy(true); setError(""); setNotice("");
    try {
      const answer = await ask(init);
      setDraft(toText(answer.models));
      setNotice(answer.problem ? `Файл настройки не читается, показаны обычные списки: ${answer.problem}` : done);
    } catch (cause) { setError((cause as Error).message); }
    finally { setBusy(false); }
  };
  React.useEffect(() => { void run(undefined, ""); }, []);
  const save = () => draft && void run({ method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify(fromText(draft)) }, "Сохранено, действует сразу.");
  const setProject = (index: number, project: ProjectText | undefined) => setDraft((old) => old && { ...old, projects: old.projects.flatMap((kept, at) => at !== index ? [kept] : project ? [project] : []) });
  return <section aria-label="Модели по размеру дела">
    <h2>Модели по размеру дела</h2>
    <p>Кому отдавать дела из общего списка. По одной модели в строке, первая пробуется первой.</p>
    {draft && <>
      <Lists of="Все проекты" value={draft.sizes} empty="обычный список" onChange={(sizes) => setDraft({ ...draft, sizes })} />
      {draft.projects.map((project, index) => <fieldset className="settings-group" key={index}>
        <legend>{project.name || "Новый проект"}</legend>
        <div className="context-options runtime-settings-grid">
          <label><span><strong>Проект</strong><small>Тема списка дел, обычно имя папки.</small></span><input value={project.name} onChange={(event) => setProject(index, { ...project, name: event.target.value })} /></label>
          <label><span><strong>Не использовать</strong><small>Части названий через запятую, например GPT.</small></span><input value={project.without} onChange={(event) => setProject(index, { ...project, without: event.target.value })} /></label>
        </div>
        <Lists of={project.name || "Новый проект"} value={project.sizes} empty="как у всех" onChange={(sizes) => setProject(index, { ...project, sizes })} />
        <button type="button" className="quiet-button" onClick={() => setProject(index, undefined)}>Убрать проект</button>
      </fieldset>)}
      <button type="button" className="quiet-button" onClick={() => setDraft({ ...draft, projects: [...draft.projects, emptyProject()] })}>Добавить проект</button>
      <button type="button" className="primary-button" disabled={busy} onClick={save}>{busy ? "Сохраняю…" : "Сохранить модели"}</button>
    </>}
    {notice && <p role="status">{notice}</p>}{error && <p role="alert">{error}</p>}
  </section>;
}
