import React from "react";

/**
 * What the node of the herder really has.
 *
 * The section reads the routes that already exist: the catalog of the models
 * of a harness, the hosts of the fleet and the sessions of the fleet. It
 * starts nothing: a read of a catalog and a read of a list are reads.
 *
 * When a route does not answer, the section says why and offers the action
 * that is possible here — instead of an empty state that looks like a
 * finished answer.
 */

export const MODELS_ENDPOINT = "/api/models";
export const FLEET_HOSTS_ENDPOINT = "/api/fleet/hosts";
export const FLEET_SESSIONS_ENDPOINT = "/api/fleet/sessions";

export type RuntimeModels = { ok: boolean; harness: string; models: string[]; error?: string };
export type RuntimeFleet = { ok: boolean; hosts: string[]; sessions: number; error?: string };

/** The models of a harness, as the catalog answers them. */
export function modelsOf(body: unknown): string[] {
  if (Array.isArray(body)) {
    return body.map((item) => {
      if (typeof item === "string") return item;
      if (item && typeof item === "object") {
        const record = item as Record<string, unknown>;
        const id = record.id ?? record.model ?? record.name;
        if (typeof id === "string") return id;
      }
      return String(item);
    });
  }
  if (body && typeof body === "object") {
    const record = body as Record<string, unknown>;
    for (const key of ["models", "items", "data"]) {
      if (Array.isArray(record[key])) return modelsOf(record[key]);
    }
  }
  return [];
}

/** The hosts of the fleet, as the route answers them. */
export function hostsOf(body: unknown): string[] {
  if (!body || typeof body !== "object") return [];
  const record = body as Record<string, unknown>;
  const hosts = record.hosts;
  if (!Array.isArray(hosts)) return [];
  return hosts.map((host) => {
    if (typeof host === "string") return host;
    if (host && typeof host === "object") {
      const item = host as Record<string, unknown>;
      const name = item.hostId ?? item.host ?? item.id ?? item.name;
      return typeof name === "string" ? name : "узел без имени";
    }
    return "узел без имени";
  });
}

/** The number of the sessions of the fleet, as the route answers them. */
export function sessionsOf(body: unknown): number {
  if (!body || typeof body !== "object") return 0;
  const record = body as Record<string, unknown>;
  if (Array.isArray(record.sessions)) return record.sessions.length;
  if (typeof record.total === "number") return record.total;
  if (typeof record.sessionCount === "number") return record.sessionCount;
  return 0;
}

export function RuntimeSection(): React.ReactElement {
  const [harness, setHarness] = React.useState("opencode");
  const [models, setModels] = React.useState<RuntimeModels | null>(null);
  const [fleet, setFleet] = React.useState<RuntimeFleet | null>(null);
  const [busy, setBusy] = React.useState(false);

  const readModels = async (): Promise<void> => {
    setBusy(true);
    try {
      const response = await fetch(`${MODELS_ENDPOINT}?harness=${encodeURIComponent(harness.trim())}`);
      const text = await response.text();
      let body: unknown = {};
      try {
        body = text ? JSON.parse(text) : {};
      } catch {
        body = {};
      }
      if (!response.ok) {
        const reason = (body as { error?: string }).error ?? `сервер ответил ${response.status}`;
        setModels({ ok: false, harness: harness.trim(), models: [], error: reason });
        return;
      }
      setModels({ ok: true, harness: harness.trim(), models: modelsOf(body) });
    } catch (cause) {
      setModels({ ok: false, harness: harness.trim(), models: [], error: (cause as Error).message });
    } finally {
      setBusy(false);
    }
  };

  const readFleet = async (): Promise<void> => {
    setBusy(true);
    try {
      const hostsResponse = await fetch(FLEET_HOSTS_ENDPOINT);
      const hostsText = await hostsResponse.text();
      let hostsBody: unknown = {};
      try {
        hostsBody = hostsText ? JSON.parse(hostsText) : {};
      } catch {
        hostsBody = {};
      }
      if (!hostsResponse.ok) {
        const reason = (hostsBody as { error?: string }).error ?? `сервер ответил ${hostsResponse.status}`;
        setFleet({ ok: false, hosts: [], sessions: 0, error: reason });
        return;
      }
      const sessionsResponse = await fetch(`${FLEET_SESSIONS_ENDPOINT}?limit=50`);
      const sessionsText = await sessionsResponse.text();
      let sessionsBody: unknown = {};
      try {
        sessionsBody = sessionsText ? JSON.parse(sessionsText) : {};
      } catch {
        sessionsBody = {};
      }
      if (!sessionsResponse.ok) {
        const reason = (sessionsBody as { error?: string }).error ?? `сервер ответил ${sessionsResponse.status}`;
        setFleet({ ok: false, hosts: hostsOf(hostsBody), sessions: 0, error: reason });
        return;
      }
      setFleet({ ok: true, hosts: hostsOf(hostsBody), sessions: sessionsOf(sessionsBody) });
    } catch (cause) {
      setFleet({ ok: false, hosts: [], sessions: 0, error: (cause as Error).message });
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="herder-settings-block" aria-label="Модели и узлы">
      <h2>Модели и узлы</h2>
      <p className="herder-settings-hint">
        Каталог моделей среды и состояние флота. Чтение каталога и списка не запускает ни одного исполнителя.
      </p>

      <div className="herder-settings-row">
        <label className="herder-settings-field">
          <span>Среда исполнения</span>
          <input
            value={harness}
            onChange={(event) => setHarness(event.target.value)}
            placeholder="opencode"
            aria-label="Среда исполнения для каталога моделей"
          />
        </label>
      </div>
      <div className="herder-settings-actions">
        <button type="button" className="herder-settings-button" onClick={() => { void readModels(); }} disabled={busy}>
          Показать модели среды
        </button>
        <button type="button" className="herder-settings-button" onClick={() => { void readFleet(); }} disabled={busy}>
          Показать узлы и сессии флота
        </button>
      </div>

      {models ? (
        models.ok ? (
          models.models.length ? (
            <table className="herder-settings-table">
              <thead>
                <tr><th>Модель</th><th>Среда</th></tr>
              </thead>
              <tbody>
                {models.models.map((model) => (
                  <tr key={model}><td><code>{model}</code></td><td>{models.harness}</td></tr>
                ))}
              </tbody>
            </table>
          ) : (
            <p className="herder-settings-hint">Среда {models.harness} не назвала ни одной модели.</p>
          )
        ) : (
          <p className="herder-settings-error" role="alert">Каталог моделей не прочитан: {models.error}</p>
        )
      ) : null}

      {fleet ? (
        fleet.ok ? (
          <>
            <p className="herder-settings-state-line" role="status">
              Узлов в флоте: {fleet.hosts.length}. Сессий в выборке флота: {fleet.sessions}.
            </p>
            {fleet.hosts.length ? (
              <table className="herder-settings-table">
                <thead>
                  <tr><th>Узел</th></tr>
                </thead>
                <tbody>
                  {fleet.hosts.map((host) => (
                    <tr key={host}><td>{host}</td></tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p className="herder-settings-hint">Флот не назвал ни одного узла.</p>
            )}
          </>
        ) : (
          <p className="herder-settings-error" role="alert">Флот не прочитан: {fleet.error}</p>
        )
      ) : null}
    </section>
  );
}

/* «Модели по размеру дела»: who gets a shared item of each size. */
/** The stored setting and the text people edit; pure. */
export const SIZES = ["S", "M", "L"] as const;
export type Size = (typeof SIZES)[number];
export type Lists = Partial<Record<Size, string[]>>;
export type WorkerModels = { sizes: Lists; projects: Record<string, { sizes: Lists; without: string[]; folder?: string }>; places: Record<string, { instance: string; model?: string }> };

/** One model per line. */
export type ListsText = Record<Size, string>;
export type ProjectText = { name: string; sizes: ListsText; without: string; folder: string };
/** `places`: a line `name = instance model` for each model herder can start. */
export type WorkerModelsText = { sizes: ListsText; projects: ProjectText[]; places: string };

const namesIn = (text: string, separator: RegExp) => text.split(separator).map((name) => name.trim()).filter(Boolean);
const listsText = (lists: Lists): ListsText => ({ S: (lists.S ?? []).join("\n"), M: (lists.M ?? []).join("\n"), L: (lists.L ?? []).join("\n") });
const listsFrom = (text: ListsText): Lists => Object.fromEntries(SIZES.map((size) => [size, namesIn(text[size], /\n/)] as const).filter(([, list]) => list.length));

export const emptyProject = (): ProjectText => ({ name: "", sizes: listsText({}), without: "", folder: "" });

export function toText(models: WorkerModels): WorkerModelsText {
  const projects = Object.entries(models.projects).map(([name, project]) => ({ name, sizes: listsText(project.sizes), without: project.without.join(", "), folder: project.folder ?? "" }));
  const places = Object.entries(models.places).map(([name, place]) => `${name} = ${place.instance}${place.model ? ` ${place.model}` : ""}`).join("\n");
  return { sizes: listsText(models.sizes), projects, places };
}

/** A project without a name is a row nobody filled in yet. */
export function fromText(text: WorkerModelsText): WorkerModels {
  const named = text.projects.filter((project) => project.name.trim());
  const projects = named.map((project) => [project.name.trim(), { sizes: listsFrom(project.sizes), without: namesIn(project.without, /[,\n]/), ...(project.folder.trim() ? { folder: project.folder.trim() } : {}) }] as const);
  const places = namesIn(text.places, /\n/).flatMap((line) => {
    const [, name, instance, model] = /^(.+?)\s*=\s*(\S+)\s*(.*)$/.exec(line) ?? [];
    return name && instance ? [[name, { instance, ...(model ? { model } : {}) }] as const] : [];
  });
  return { sizes: listsFrom(text.sizes), projects: Object.fromEntries(projects), places: Object.fromEntries(places) };
}


const WORKER_MODELS = "/api/settings/worker-models";
const MEANING: Record<Size, string> = { S: "поиск, правка по образцу", M: "понятная работа", L: "трудное или неясное" };
type WorkerModelsAnswer = { models: WorkerModels; problem?: string | null; error?: string };

async function askWorkerModels(init?: RequestInit): Promise<WorkerModelsAnswer> {
  const response = await fetch(WORKER_MODELS, init);
  const answer = await response.json().catch(() => ({})) as WorkerModelsAnswer;
  if (!response.ok) throw new Error(answer.error ?? "Настройка моделей недоступна.");
  return answer;
}

function SizeLists({ of, value, empty, onChange }: { of: string; value: ListsText; empty: string; onChange: (value: ListsText) => void }) {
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
      const answer = await askWorkerModels(init);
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
      <SizeLists of="Все проекты" value={draft.sizes} empty="обычный список" onChange={(sizes) => setDraft({ ...draft, sizes })} />
      {draft.projects.map((project, index) => <fieldset className="settings-group" key={index}>
        <legend>{project.name || "Новый проект"}</legend>
        <div className="context-options runtime-settings-grid">
          <label><span><strong>Проект</strong><small>Тема списка дел, обычно имя папки.</small></span><input value={project.name} onChange={(event) => setProject(index, { ...project, name: event.target.value })} /></label>
          <label><span><strong>Не использовать</strong><small>Части названий через запятую, например GPT.</small></span><input value={project.without} onChange={(event) => setProject(index, { ...project, without: event.target.value })} /></label>
          <label><span><strong>Папка</strong><small>Где исполнители начинают работу.</small></span><input value={project.folder} onChange={(event) => setProject(index, { ...project, folder: event.target.value })} /></label>
        </div>
        <SizeLists of={project.name || "Новый проект"} value={project.sizes} empty="как у всех" onChange={(sizes) => setProject(index, { ...project, sizes })} />
        <button type="button" className="quiet-button" onClick={() => setProject(index, undefined)}>Убрать проект</button>
      </fieldset>)}
      <div className="worker-models-grid"><label><span><strong>Где запускать</strong><small>Строка вида «GLM 5.4 = экземпляр модель». Модель без такой строки herder сам не запустит.</small></span>
        <textarea rows={5} aria-label="Где запускать модели" value={draft.places} onChange={(event) => setDraft({ ...draft, places: event.target.value })} /></label></div>
      <button type="button" className="quiet-button" onClick={() => setDraft({ ...draft, projects: [...draft.projects, emptyProject()] })}>Добавить проект</button>
      <button type="button" className="primary-button" disabled={busy} onClick={save}>{busy ? "Сохраняю…" : "Сохранить модели"}</button>
    </>}
    {notice && <p role="status">{notice}</p>}{error && <p role="alert">{error}</p>}
  </section>;
}
