import React from "react";
import { WorkerLevelPreview, type Preview } from "./worker-level-preview.js";
import { CodingRatingLine, CodingRatingOverride, type CodingRating } from "./coding-rating.js";
import { humanModelName, LimitBar, type LimitMark } from "../quota-panel.js";

const endpoint = "/api/settings/worker-models";
const titles = { S: "Рутина", M: "Понятная работа", L: "Сложная работа" };
type Size = keyof typeof titles;
type Levels = (string | string[])[];
type Lists = Partial<Record<Size, Levels>>;

type Project = { sizes: Lists; equalPercent?: number; folder?: string; handOut?: boolean; planner?: boolean; parallel?: number; without?: string[]; onlyAccounts?: string[]; exceptAccounts?: string[]; parts?: string[] };
// A place names an instance or members of the mail (Dots that take work by letter), never both.
type Place = { instance?: string; model?: string; members?: string[] };
type Models = {
  accounts?: Record<string, Record<string, string>>;
  accountProviders?: Record<string, Record<string, string>>;
  accountPlaces?: Record<string, string[]>;
  accountParallel?: Record<string, number>;
  sizes: Lists; equalPercent?: number; off?: string[]; parallel?: number; archiveAfterMinutes?: number; planner?: boolean; byMark?: boolean;
  accountPlans?: Record<string, string>; planSizes?: Record<string, Record<string, number>>;
  projects: Record<string, Project>; places: Record<string, Place>;
  notes?: Record<string, string>;
  codingRatingOverrides?: Record<string, number>;
  ladder?: { measure?: boolean; models: string[][]; known?: Record<string, Record<string, [number, number]>> };
};
type Account = { unavailable?: Limit["accountUnavailable"]; name?: string; reported: boolean; options: string[]; weekLeft?: number; weekReset?: number; weekMark?: LimitMark };
type Limit = { accountUnavailable?: "auth" | "no_active_plan" | "insufficient_balance" | null; remainingPercent: number; window: string; resetAt?: number; itemPercent?: number; estimated?: boolean; weekEstimated?: boolean; accounts?: Record<string, Account> };
type Strength = { rank: number; of: number; effort?: string | null; ours?: string | null };
type KnownProjects = Record<string, { folder?: string | null; openSized: number }>;
type Props = { routing?: Record<string, Partial<Record<Size, Preview>>>; knownProjects?: KnownProjects; models: Models; limits: Record<string, Limit>; strength?: Record<string, Strength>; coding?: CodingRating; change: (next: Models) => void };

export function move(list: string[], from: number, to: number) {
  if (from === to || from < 0 || from >= list.length || to < 0 || to >= list.length) return list;
  const next = list.slice();
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
}
export const add = (list: string[], name: string) => list.includes(name) ? list : [...list, name];
export const remove = (list: string[], name: string) => list.filter(item => item !== name);
export const toggle = (list: string[], name: string) => list.includes(name) ? remove(list, name) : add(list, name);

export function available(models: Models, list: string[]) {
  const sets = [models, ...Object.values(models.projects)];
  const names = sets.flatMap(({ sizes }) => Object.values(sizes).flat(2));
  return [...new Set([...Object.keys(models.places), ...names])].filter(name => !list.includes(name)).sort();
}

export function limitText(limit?: Limit) {
  if (!limit || !Number.isFinite(limit.remainingPercent)) return "лимит неизвестен";
  const period = limit.window === "weekly" ? " на неделю" : limit.window === "session" ? " на сессию" : "";
  const share = limit.itemPercent?.toLocaleString("ru", { maximumSignificantDigits: 2 });
  const unknown = Object.values(limit.accounts ?? {}).some(account => !account.name);
  return `осталось ${limit.remainingPercent.toLocaleString("ru", { maximumFractionDigits: 2 })} %${period}` +
    (limit.weekEstimated ? " · недельный остаток примерный" : "") +
    (unknown ? " · тариф неизвестен" : "") +
    (share ? ` · одно дело ≈ ${share} % недели${limit.estimated ? " (по цене)" : ""}` : "");
}

const efforts: Record<string, string> = { low: "Low", medium: "Medium", high: "High", xhigh: "xHigh", max: "Max" };

export function strengthText({ rank, of, effort, ours }: Strength) {
  const differs = effort && ours && effort !== ours;
  return `Сила: ${rank}-е место из ${of}` + (differs ? ` (замер на ${efforts[effort] ?? effort}, у нас ${efforts[ours] ?? ours})` : "");
}

type Meter = { fill?: number; text: string; tone?: LimitMark["tone"] };

/** Strength as a bar on one scale for all rows: the first place fills it, the last one leaves almost nothing. */
export function strengthMeter(strength?: Strength): Meter {
  if (!strength || !(strength.of > 0)) return { text: "нет оценки" };
  const { rank, of } = strength;
  return { fill: Math.min(100, Math.max(1, Math.round((of - rank + 1) / of * 100))), text: `${rank}-е место` };
}

/** What is left of the limit as a bar, and for how many items the week lasts. */
export function leftMeter(limit?: Limit): Meter {
  if (!limit || !Number.isFinite(limit.remainingPercent)) return { text: "неизвестно", tone: "neutral" };
  const fill = Math.min(100, Math.max(0, Math.round(limit.remainingPercent)));
  const items = limit.window === "weekly" && limit.itemPercent ? limit.remainingPercent / limit.itemPercent : 0;
  return {
    fill, tone: fill <= 5 ? "red" : fill <= 20 ? "amber" : "neutral",
    text: `${fill} %${limit.window === "session" ? " сессии" : ""}` +
      (items >= 1 ? `, ≈ ${items.toLocaleString("ru", { maximumSignificantDigits: 2 }).replace(/\s/g, " ")} дел` : ""),
  };
}

function MeterRow({ label, meter, full }: { label: string; meter: Meter; full: string }) {
  return <span className={`model-meter tone-${meter.tone ?? "neutral"}`} role="img" aria-label={full} title={full}>
    <span>{label}</span>
    <span className={meter.fill === undefined ? "model-meter-track model-meter-none" : "model-meter-track"}>
      {meter.fill !== undefined && <span className="limit-bar-fill" style={{ width: `${meter.fill}%` }} />}
    </span>
    <span>{meter.text}</span>
  </span>;
}

const placeless = "Дела не получает: не указано, где запускать";

/** True when a model has no place to run and no note that explains why. */
export function needsPlace(models: Pick<Models, "places" | "notes">, name: string): boolean {
  return !Object.hasOwn(models.places, name) && !models.notes?.[name];
}

/** What a list calls a model: its short name with the version that its place runs, «GPT Sol» is «GPT-6.2 Sol». A name of the owner's own stays. */
export function versionedName(models: Pick<Models, "places">, name: string): string {
  const full = humanModelName(models.places[name]?.model ?? "");
  const words = (text: string) => text.toLowerCase().split(/[\s-]+/);
  return words(name).every(word => words(full).includes(word)) ? full : name;
}

/** Open the field where the place of a model is named, after it is drawn. */
function focusPlace(name: string) {
  setTimeout(() => {
    const input = document.getElementById(`worker-place-${name}`);
    for (let node = input?.parentElement; node; node = node.parentElement) if (node instanceof HTMLDetailsElement) node.open = true;
    input?.scrollIntoView({ block: "center" });
    input?.focus();
  });
}

export function Cards({ models, limits, strength = {}, coding, routing, change, project }: Props & { project?: string }) {
  const own: Project | undefined = project === undefined ? undefined : models.projects[project] ?? { sizes: {} };
  const off = models.off ?? [];
  return <div className="worker-models-grid">{(Object.keys(titles) as Size[]).map(size => {
    const override = own?.sizes[size];
    const levels = override ?? models.sizes[size] ?? [];
    const list = levels.flat();
    const preview = (routing?.[project ?? ""] ?? routing?.[""])?.[size];
    function reorder(from: number, to: number) {
      const moved = move(list, from, to);
      if (moved !== list) update(moved);
    }
    const choices = available(models, list);
    function update(next?: Levels) {
      if (next === levels) return;
      const sizes = { ...(own ?? models).sizes };
      if (next?.length) sizes[size] = next;
      else delete sizes[size];
      change(own && project !== undefined
        ? { ...models, projects: { ...models.projects, [project]: { ...own, sizes } } }
        : { ...models, sizes });
    }
    return <div className="worker-card" key={size}>
      <strong><small>{size}</small> {titles[size]}</strong>
      {own && (override ? <button type="button" onClick={() => update()}>Вернуть общий список</button> : <small>как у всех</small>)}
      {preview && <WorkerLevelPreview plan={preview} />}
      <ol>{list.map((name, index) => {
        const limit = projectLimit(models, own, limits, name);
        return <li key={name} className={off.includes(name) ? "worker-off" : undefined}>
        <button type="button" className="worker-grip" aria-label={`Переместить ${name}`} title="Перетащите или нажмите ↑ либо ↓"
          onKeyDown={event => {
            if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
            event.preventDefault();
            reorder(index, index + (event.key === "ArrowUp" ? -1 : 1));
          }}
          onPointerDown={event => {
            if (event.button === 0) event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerMove={event => {
            const grip = event.currentTarget;
            if (!grip.hasPointerCapture(event.pointerId)) return;
            for (const row of grip.closest("ol")!.children) {
              const rect = row.getBoundingClientRect();
              row.toggleAttribute("data-drop", event.clientY >= rect.top && event.clientY < rect.bottom);
            }
          }}
          onLostPointerCapture={event => {
            for (const row of event.currentTarget.closest("ol")!.children) row.removeAttribute("data-drop");
          }}
          onPointerUp={event => {
            const grip = event.currentTarget;
            if (!grip.hasPointerCapture(event.pointerId)) return;
            const rows = Array.from(grip.closest("ol")!.children);
            const target = rows.findIndex(row => event.clientY < row.getBoundingClientRect().bottom);
            reorder(index, target < 0 ? rows.length - 1 : target);
          }}>⠿</button>
        <span>{index + 1}. {versionedName(models, name)}
          {Object.hasOwn(models.places, name) ? null : needsPlace(models, name) ? <small>{placeless} <button type="button" className="worker-place-set"
            onClick={() => { change({ ...models, places: { ...models.places, [name]: { instance: "" } } }); focusPlace(name); }}>Указать</button></small>
            : <small>{models.notes?.[name]}</small>}
        </span>
        <input type="checkbox" role="switch" aria-label={`${name} во всех списках`} title="Во всех списках"
          checked={!off.includes(name)} onChange={() => change({ ...models, off: toggle(off, name) })} />
        <details className="worker-options"><summary aria-label={`Действия: ${name}`}>⋯</summary>
          {strength[name] && <small>{strengthText(strength[name])}</small>}
          {limit && <small>{limitText(limit)}</small>}
          <button type="button" aria-label={`Убрать ${name}`} onClick={() => update(remove(list, name))}>× Убрать</button>
        </details>
        {Object.hasOwn(models.places, name) && <div className="model-meters">
          <MeterRow label="Сила" meter={strengthMeter(strength[name])}
            full={strength[name] ? strengthText(strength[name]) : "Силу этой модели ещё не измеряли"} />
          {coding && <CodingRatingLine rating={coding} name={name} />}
          {limit && <MeterRow label="Осталось" meter={leftMeter(limit)} full={limitText(limit)} />}
        </div>}
      </li>;
      })}</ol>
      <select aria-label={`Добавить модель: ${titles[size]}`} value="" disabled={!choices.length}
        onChange={event => update([...list, event.target.value])}>
        <option value="" disabled>Добавить модель</option>
        {choices.map(name => <option key={name} value={name}>{versionedName(models, name)}</option>)}
      </select>
    </div>;
  })}</div>;
}

function AddName({ label, taken, create }: { label: string; taken: object; create: (name: string) => void }) {
  const [value, setValue] = React.useState("");
  const name = value.trim();
  return <div className="worker-line">
    <input aria-label={label} placeholder="Название" value={value} onChange={event => setValue(event.target.value)} />
    <button type="button" disabled={!name || Object.hasOwn(taken, name)} onClick={() => { create(name); setValue(""); }}>{label}</button>
  </div>;
}

/** One row per subscription, called by what the owner sees elsewhere: the family of its models and the account's own name. */
export function accountRows(limits: Record<string, Limit>, limited: string[]): { id: string; title: string; account?: Account }[] {
  const seen = new Map<string, { account?: Account; families: Set<string>; aliases: Set<string> }>();
  for (const id of limited) seen.set(id, { families: new Set(), aliases: new Set() });
  for (const [key, limit] of Object.entries(limits)) {
    const [alias, name] = key.includes("/") ? [key.slice(0, key.indexOf("/")), key.slice(key.indexOf("/") + 1)] : ["", key];
    for (const [id, account] of Object.entries(limit.accounts ?? {})) {
      const row = seen.get(id) ?? { families: new Set<string>(), aliases: new Set<string>() };
      row.account = { ...account, unavailable: limit.accountUnavailable ?? row.account?.unavailable };
      if (name) row.families.add(name.split(" ")[0]);
      if (alias) row.aliases.add(alias);
      seen.set(id, row);
    }
  }
  return Array.from(seen, ([id, { account, families, aliases }]) =>
    ({ id, account, title: [...families, ...aliases].join(" ") || id }))
    .sort((a, b) => a.title.localeCompare(b.title));
}

/** `gpt/pro100` as the owner says it. */
export const accountTitle = (account: string) => {
  const [service, ...name] = account.split("/");
  const known: Record<string, string> = { gpt: "GPT", claude: "Claude", glm: "GLM" };
  return [known[service] ?? service, ...name].join(" ");
};

const service = (account: string) => account.split("/")[0];
const permits = (project: Project | undefined, account: string) => {
  const only = (project?.onlyAccounts ?? []).filter(name => service(name) === service(account));
  return !project?.exceptAccounts?.includes(account) && (!only.length || only.includes(account));
};

/** The limit of the account a project takes for this model: the usual one, else the first it permits. */
export function projectLimit(models: Models, project: Project | undefined, limits: Record<string, Limit>, name: string): Limit | undefined {
  const { model = "", instance = "" } = models.places[name] ?? {};
  const start = `${instance}/${model.split("/")[0]}`;
  const usual = Object.entries(models.accountPlaces ?? {}).find(([, places]) => places.includes(start))?.[0];
  if (!usual || permits(project, usual)) return limits[name];
  const other = Object.keys(models.accounts ?? {}).find(alias => limits[`${alias}/${name}`] && permits(project, `${service(usual)}/${alias}`));
  return other ? limits[`${other}/${name}`] : limits[name];
}

/** The rule of one service as a value of the select, and back. */
const ruleOf = (project: Project, name: string) => {
  const own = (list?: string[]) => (list ?? []).filter(account => service(account) === name);
  const only = own(project.onlyAccounts), except = own(project.exceptAccounts);
  return only.length ? `only:${only.join(",")}` : except.length ? `except:${except.join(",")}` : "";
};
export function withRule(project: Project, name: string, rule: string): Partial<Project> {
  const others = (list?: string[]) => (list ?? []).filter(account => service(account) !== name);
  const [kind, accounts = ""] = rule.split(":");
  const filled = (list: string[]) => list.length ? list : undefined;
  const chosen = (wanted: string) => kind === wanted ? accounts.split(",") : [];
  return { onlyAccounts: filled([...others(project.onlyAccounts), ...chosen("only")]),
    exceptAccounts: filled([...others(project.exceptAccounts), ...chosen("except")]) };
}
const ruleText = (rule: string) => {
  const [kind, accounts = ""] = rule.split(":");
  const names = accounts.split(",").map(account => account.split("/").slice(1).join("/")).join(", ");
  return kind === "only" ? `только ${names}` : kind === "except" ? `любой, кроме ${names}` : "любой, пастух выбирает по лимиту";
};

function accountRules({ name, project, accounts, update }: { name: string; project: Project; accounts: string[]; update: (patch: Partial<Project>) => void }) {
  const known = [...new Set([...accounts, ...project.onlyAccounts ?? [], ...project.exceptAccounts ?? []])];
  const services = [...new Set(known.map(service))].filter(name => known.filter(account => service(account) === name).length > 1);
  if (!known.length) return null;
  return <div className="worker-line">
    {services.map(kind => {
      const own = known.filter(account => service(account) === kind), rule = ruleOf(project, kind);
      const rules = [...new Set(["", ...own.map(account => `only:${account}`), ...own.map(account => `except:${account}`), rule])];
      const title = `Аккаунт ${accountTitle(kind)}`;
      return <label key={kind}>{title}<select aria-label={`${title}: ${name}`} value={rule}
        onChange={event => update(withRule(project, kind, event.target.value))}>
        {rules.map(rule => <option key={rule} value={rule}>{ruleText(rule)}</option>)}
      </select></label>;
    })}
    <label>Входит в проект<input aria-label={`Входит в проект: ${name}`} placeholder="Папки и репозитории через запятую"
      defaultValue={project.parts?.join(", ") ?? ""}
      onChange={event => update({ parts: event.target.value.split(",").map(item => item.trim()).filter(Boolean) })} /></label>
    {services.some(kind => ruleOf(project, kind)) && <small>Действует во всех программах: с другим аккаунтом чат не создастся и сообщение не уйдёт.</small>}
  </div>;
}

export function Editor(props: Props) {
  const { models, change, knownProjects = {} } = props;
  const { projects, places } = models;
  const all = { ...knownProjects, ...projects };
  const accounts = accountRows(props.limits, [
    ...Object.keys(models.accountParallel ?? {}),
    ...Object.keys(models.accounts ?? {}),
  ]);
  return <>
    <Cards {...props} />
    {accounts.length > 0 && <section className="card">
      <h3>Аккаунты</h3>
      {accounts.map(({ id, title, account }) => {
        const plan = account?.name || models.accountPlans?.[id];
        return <div key={id} className="worker-line">
          <strong>{title}</strong>
          {plan && <span>Тариф: {plan}</span>}
          {account?.weekLeft != null
            ? <LimitBar window={{ ...(account.weekMark ?? { usedPercent: 100 - account.weekLeft }), name: "Неделя", resetAt: account.weekReset }} />
            : account?.unavailable ? <span>Не получает дела: {{
              auth: "провайдер отклонил ключ", no_active_plan: "нет действующей подписки", insufficient_balance: "недостаточно средств",
            }[account.unavailable]}</span> : <span>Остаток неизвестен</span>}
          <label>Одновременно дел <input type="number" min="1" step="1" placeholder="Без ограничения"
            aria-label={`Одновременно дел: ${title}`} defaultValue={models.accountParallel?.[id] ?? ""}
            onChange={event => {
              const input = event.target;
              if (!input.validity.valid) return;
              const accountParallel = { ...models.accountParallel };
              if (input.value) accountParallel[id] = input.valueAsNumber;
              else delete accountParallel[id];
              change({ ...models, accountParallel });
            }} onBlur={event => { event.target.value = String(models.accountParallel?.[id] ?? ""); }} /></label>
        </div>;
      })}
    </section>}
    <details className="card"><summary>Настройки проектов и архива</summary>
    <label>Допуск равенства моделей, % <input type="number" min="0" max="100" step="1" defaultValue={models.equalPercent ?? ""} placeholder="10"
      aria-label="Общий допуск равенства моделей"
      onChange={event => {
        const input = event.target;
        if (input.validity.valid) change({ ...models, equalPercent: input.value ? input.valueAsNumber : undefined });
      }} onBlur={event => { event.target.value = String(models.equalPercent ?? ""); }} /></label>
    <label>Убирать законченные чаты в архив: <select aria-label="Убирать законченные чаты в архив"
      value={models.archiveAfterMinutes ?? 0}
      onChange={event => change({ ...models, archiveAfterMinutes: Number(event.target.value) })}>
      <option value={0}>никогда</option><option value={60}>через 1 час</option>
      <option value={360}>через 6 часов</option><option value={1440}>через сутки</option>
    </select></label>
    <label><input type="checkbox" role="switch" checked={models.planner !== false}
      onChange={event => change({ ...models, planner: event.target.checked })} /> Пастух сам ведёт план</label>
    <label><input type="checkbox" role="switch" aria-label="Раздавать дела по отметке лимита" checked={models.byMark !== false}
      onChange={event => change({ ...models, byMark: event.target.checked ? undefined : false })} /> Раздавать дела по отметке лимита</label>
    <small>Чем дальше аккаунт отстаёт от отметки времени на неделе, тем больше дел идёт одновременно. За отметкой дела идут по одному, срочные начинаются сразу.</small>
    {models.ladder && <>
      <label><input type="checkbox" role="switch" aria-label="Измерять модели на делах" checked={!!models.ladder.measure}
        onChange={event => change({ ...models, ladder: { ...models.ladder!, measure: event.target.checked } })} /> Измерять модели на делах</label>
      <small>Дело начинает самая простая модель: сначала наименьшее усилие, потом наибольшее, на следующих делах середина. Выключено: дело сразу получает ступень, которая уже справлялась. Порядок: {models.ladder.models.map(efforts => efforts.join(" → ")).join(", ")}.</small>
    </>}
    <h3>Проекты</h3>
    {Object.keys(all).map(name => {
      const project: Project = projects[name] ?? { sizes: {} };
      const found = knownProjects[name];
      const update = (patch: Partial<Project>) => change({ ...models, projects: { ...projects, [name]: { ...project, ...patch } } });
      const ready = project.folder?.trim() || found?.folder;
      return <div className="worker-card" key={name}>
        <div className="worker-line"><strong>{name}</strong>
          <small>Открытых дел с размером: {found?.openSized ?? 0}</small>
          <label><input type="checkbox" role="switch" aria-label={`Раздавать дела: ${name}`}
            checked={project.handOut !== false} onChange={event => update({ handOut: event.target.checked })} /> Раздавать дела</label>
          <label><input type="checkbox" role="switch" aria-label={`Пастух сам ведёт план: ${name}`}
            checked={project.planner ?? models.planner ?? true} onChange={event => update({ planner: event.target.checked === (models.planner ?? true) ? undefined : event.target.checked })} /> Пастух сам ведёт план</label>
          {!ready && <small>Пока папка не указана, дела не раздаются.</small>}
        </div>
        {accountRules({ name, project, accounts: Object.keys(models.accountPlaces ?? {}), update })}
        <details><summary>Свои модели</summary>
          <div className="worker-line">
            <label>Папка<input aria-label={`Папка: ${name}`} value={project.folder ?? ""} placeholder={found?.folder ?? ""}
              onChange={event => update({ folder: event.target.value })} /></label>
            <label>Одновременно дел<input aria-label={`Одновременно дел: ${name}`} type="number" min="1"
              placeholder={String(models.parallel ?? 5)} defaultValue={project.parallel ?? ""}
              onChange={event => {
                const input = event.target;
                if (input.validity.valid) update({ parallel: input.value ? input.valueAsNumber : undefined });
              }} onBlur={event => { event.target.value = String(project.parallel ?? ""); }} /></label>
            <label>Допуск равенства моделей, % <input type="number" min="0" max="100" step="1"
              aria-label={`Допуск равенства моделей: ${name}`} defaultValue={project.equalPercent ?? ""} placeholder={String(models.equalPercent ?? 10)}
              onChange={event => {
                const input = event.target;
                if (input.validity.valid) update({ equalPercent: input.value ? input.valueAsNumber : undefined });
              }} onBlur={event => { event.target.value = String(project.equalPercent ?? ""); }} /></label>
            <label>Не использовать<input placeholder="Названия через запятую" defaultValue={project.without?.join(", ") ?? ""}
              onChange={event => update({ without: event.target.value.split(",").map(item => item.trim()).filter(Boolean) })} /></label>
          </div>
          <Cards {...props} project={name} />
        </details>
      </div>;
    })}
    <AddName label="Добавить проект" taken={all} create={name => change({ ...models, projects: { ...projects, [name]: { sizes: {} } } })} />
    <label>{models.byMark === false ? "Одновременно дел в проекте" : "Одновременно дел на модели без лимита"} <input type="number" min="1" defaultValue={models.parallel ?? 5}
      onChange={event => { if (event.target.validity.valid && event.target.value) change({ ...models, parallel: event.target.valueAsNumber }); }}
      onBlur={event => { event.target.value = String(models.parallel ?? 5); }} /></label>
    <details><summary>Где запускать</summary>
      {Object.entries(places).map(([name, place]) => <div key={name} className="worker-line">
        <strong>{versionedName(models, name)}</strong>
        {props.coding && <CodingRatingLine rating={props.coding} name={name} />}
        {props.coding?.places[name]?.model && <CodingRatingOverride name={name}
          model={props.coding.places[name].model!} overrides={models.codingRatingOverrides}
          onChange={codingRatingOverrides => change({ ...models, codingRatingOverrides })} />}
        {!place.members?.length && (["instance", "model"] as const).map(field => <label key={field}>{field === "instance" ? "Экземпляр" : "Модель"}
          <input id={field === "instance" ? `worker-place-${name}` : undefined} value={place[field] ?? ""} onChange={event => change({ ...models, places: {
            ...places, [name]: { ...place, [field]: event.target.value },
          } })} />
        </label>)}
        {!place.instance && <label>Участники почты
          <input aria-label={`Участники почты: ${name}`} placeholder="pro100-dot, maha-dot" defaultValue={place.members?.join(", ") ?? ""}
            onChange={event => change({ ...models, places: { ...places, [name]: {
              members: event.target.value.split(",").map(member => member.trim()).filter(Boolean) } } })} />
        </label>}
        {Object.entries(props.limits[name]?.accounts ?? {}).map(([id, account], index) => account.reported
          ? <small key={id}>Тариф: {account.name}</small> : <label key={id}>
          Тариф аккаунта {index + 1}
          <select aria-label={`Тариф ${name}: ${index + 1}`}
            value={models.accountPlans?.[id] ?? ""}
            onChange={event => change({ ...models, accountPlans: { ...models.accountPlans, [id]: event.target.value } })}>
            <option value="">Неизвестен (×1)</option>
            {account.options.map(option => <option key={option}>{option}</option>)}
          </select>
        </label>)}
        <button type="button" aria-label={`Удалить место запуска ${name}`} onClick={() => {
          const next = { ...places };
          delete next[name];
          change({ ...models, places: next });
        }}>×</button>
      </div>)}
      {available(models, Object.keys(places)).map(name => <div key={name} className="worker-line">
        <strong>{name}</strong>
        <label>Заметка<input aria-label={`Заметка: ${name}`} maxLength={200} placeholder={placeless}
          value={models.notes?.[name] ?? ""} onChange={event => change({ ...models, notes: { ...models.notes, [name]: event.target.value } })} /></label>
      </div>)}
      <AddName label="Добавить место запуска" taken={places} create={name => change({ ...models, places: { ...places, [name]: { instance: "" } } })} />
    </details>
    </details>
  </>;
}

type State = "idle" | "saving" | "saved" | "failed";

// Serialize writes so a slow response cannot overwrite a newer edit.
export function autosave(put: (draft: Models) => Promise<void>, status: (state: State) => void) {
  let timer: ReturnType<typeof setTimeout>;
  let sequence = 0;
  let pending = Promise.resolve();
  return (draft: Models) => {
    const version = ++sequence;
    clearTimeout(timer);
    status("saving");
    timer = setTimeout(() => {
      pending = pending.then(async () => {
        if (version !== sequence) return;
        try {
          await put(draft);
          if (version === sequence) status("saved");
        } catch {
          if (version === sequence) status("failed");
        }
      });
    }, 400);
  };
}

export function SaveStatus({ state, retry }: { state: State; retry: () => void }) {
  return <div role="status">{state === "failed" ? <>Не удалось сохранить. <button type="button" onClick={retry}>Повторить</button></>
    : state === "saved" ? "Сохранено" : state === "saving" ? "Сохраняю…" : null}</div>;
}

async function request(init?: RequestInit): Promise<{ knownProjects?: KnownProjects; models: Models; problem?: string }> {
  const response = await fetch(endpoint, init);
  const answer = await response.json();
  if (!response.ok || !answer.models) throw new Error("Настройка моделей недоступна.");
  return answer;
}

export function WorkerModelsSection() {
  const [knownProjects, setKnownProjects] = React.useState<KnownProjects>({});
  const [models, setModels] = React.useState<Models>();
  const [limits, setLimits] = React.useState<Props["limits"]>({});
  const [routing, setRouting] = React.useState<Props["routing"]>({});
  const [strength, setStrength] = React.useState<Props["strength"]>({});
  const [codingAnswer, setCodingAnswer] = React.useState<{ draft: Models; rating: CodingRating }>();
  const [problem, setProblem] = React.useState<string>();
  const [state, setState] = React.useState<State>("idle");
  const [save] = React.useState(() => autosave(async draft => {
    const answer = await request({ method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify(draft) });
    setProblem(answer.problem);
  }, setState));
  React.useEffect(() => {
    let active = true;
    void request().then(answer => {
      if (active) { setKnownProjects(answer.knownProjects ?? {}); setModels(answer.models); setProblem(answer.problem); }
    }).catch(() => { if (active) setProblem("Не удалось загрузить модели."); });
    return () => { active = false; };
  }, []);
  // Again after each save: another model in a place has another limit and strength.
  const settled = !!models && (state === "idle" || state === "saved");
  React.useEffect(() => {
    if (!settled || !models) return;
    const controller = new AbortController();
    const update = () => fetch(`${endpoint}/limits`, { signal: controller.signal }).then(async response => {
      if (!response.ok) return;
      const answer = await response.json();
      if (controller.signal.aborted) return;
      setLimits(answer.limits ?? {});
      setRouting(answer.routing ?? {});
      setStrength(answer.strength ?? {});
      if (answer.codingRating) setCodingAnswer({ draft: models, rating: answer.codingRating });
    }).catch(() => {});
    void update();
    const timer = setInterval(() => void update(), 180_000);
    return () => { controller.abort(); clearInterval(timer); };
  }, [models, settled]);
  const coding = settled && codingAnswer?.draft === models ? codingAnswer?.rating : undefined;
  return <section className="worker-models" aria-label="Кому раздавать дела">
    <p className="hint">Пастух сам строит уровни силы. Порядок в списке задаёт места без оценки или лимита; перетащите их за ручку или нажмите ↑ и ↓. Изменения сохраняются автоматически.</p>
    <details><summary>Как выбирается модель</summary>
    <p>Для уровней берётся <a href="https://llmbenchmark.ai/rankings/vibe-coding" target="_blank" rel="noreferrer">Vibe Coding Index (0–100)</a> или оценка из настроек, не баллы Arena. Модели сравниваются с сильнейшей в своём уровне. Из равных идёт та, у которой больше запаса до отметки времени; допуск 0% сохраняет строгий порядок по силе.</p>
    <p>Расход указан примерно: работа вне OpenCode завышает оценку. Переключатель включает или выключает модель во всех списках.</p>
    </details>
    {problem && (state === "idle" || state === "saved") && <p role="alert">{problem}</p>}
    {coding?.problem && <p role="status">{coding.problem} {coding.date
      ? `Показываем сохранённую копию от ${coding.date}.` : "Сохранённой копии пока нет."}</p>}
    {models && <>
      <SaveStatus state={state} retry={() => save(models)} />
      <Editor knownProjects={knownProjects} models={models} limits={limits} strength={strength} coding={coding} routing={routing} change={next => { setModels(next); save(next); }} />
    </>}
  </section>;
}

type Half = { items: number; trouble: number; minutes: number };
type Lesson = { key: string; text: string | null; source: string | null; with: Half; without: Half; verdict: string };

const verdicts: Record<string, string> = {
  early: "Дел пока мало, вывод делать рано.",
  helps: "Помогает.",
  harms: "Мешает, урок пора снять.",
  no_difference: "Разницы нет, урок можно снять.",
};

export function halfText({ items, trouble, minutes }: Half) {
  if (!items) return "законченных дел пока нет";
  return `законченных дел ${items}, с трудностями ${trouble} (${Math.round(trouble / items * 100)} %), обычно ${minutes} мин`;
}

/** The items that went without trouble as a bar: longer is better, and both halves share one scale. */
export function halfMeter({ items, trouble }: Half): Meter {
  if (!items) return { text: "дел пока нет" };
  const fill = Math.round((items - trouble) / items * 100);
  return { fill, text: `${fill} % гладко` };
}

export function Lessons({ lessons }: { lessons: Lesson[] }) {
  if (!lessons.length) return <p>Уроков пока нет.</p>;
  return <>{lessons.map(lesson => <div className="worker-card" key={lesson.key}>
    <strong>{lesson.source ?? lesson.key}</strong>
    <div className="model-meters">
      <MeterRow label="С уроком" meter={halfMeter(lesson.with)} full={`С уроком: ${halfText(lesson.with)}`} />
      <MeterRow label="Без урока" meter={halfMeter(lesson.without)} full={`Без урока: ${halfText(lesson.without)}`} />
    </div>
    <div>{verdicts[lesson.verdict] ?? lesson.verdict}</div>
    {lesson.text ? <details><summary>Подробности</summary>
      <small>С уроком: {halfText(lesson.with)}</small><small>Без урока: {halfText(lesson.without)}</small>
      <small>Текст урока для агента: {lesson.text}</small></details>
      : <small>Урок снят, новым делам его не дают.</small>}
  </div>)}</>;
}

export function LessonsSection() {
  const [lessons, setLessons] = React.useState<Lesson[]>();
  const [failed, setFailed] = React.useState(false);
  React.useEffect(() => {
    let active = true;
    void fetch(`${endpoint}/lessons`).then(async response => {
      const answer = await response.json();
      if (!response.ok || !Array.isArray(answer.lessons)) throw new Error("no lessons");
      if (active) setLessons(answer.lessons);
    }).catch(() => { if (active) setFailed(true); });
    return () => { active = false; };
  }, []);
  return <section className="worker-models" aria-label="Опыт прошлых дел">
    <h2>Опыт прошлых дел</h2>
    <p>Половина дел получает урок, половина идёт без него. Длиннее полоска: больше дел прошло гладко, без повторных просьб.</p>
    {failed ? <p role="alert">Не удалось загрузить уроки.</p> : lessons && <Lessons lessons={lessons} />}
  </section>;
}
