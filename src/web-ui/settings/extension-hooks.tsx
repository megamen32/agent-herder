import * as React from "react";
import { createApi } from "../codex-navigation.js";
import { HooksRuntimeSwitch } from "../hooks-runtime-switch.js";
import { HooksSection } from "../hooks-section.js";
import "./extension-hooks.css";

type LastRun = { at: string; fault: string | null };
type Part = { id: string; title: string; description: string; enabled: boolean; events?: string[]; lastRun: LastRun | null };
type Parts = { machine: string; parts: Part[]; warnings: string[] };
type Receipt = { ok: boolean; id: string; enabled: boolean };
type Approval = "confirmed" | "not_confirmed" | "no_approval_needed" | "unknown";
type Installation = "unknown" | "missing" | "disabled" | "needs_approval" | "needs_update" | "confirmed" | "no_approval_needed";
type Foreign = { event: string; owner: string | null; approval: Approval };
type Place = {
  machine: string; harness: string; instance: string;
  inventory: { installation: Installation; foreign: Foreign[]; incomplete: boolean } | null;
};

const copy: Record<string, string> = {
  "hidden-keys": "Скрывает ключи в ответах инструментов и подставляет их обратно перед вызовом, когда они нужны.",
  "turn-end": "В конце хода один раз уточняет, что осталось сделать по открытому пункту.",
  "account-rule": "При новом сообщении проверяет, разрешено ли этому аккаунту работать с проектом.",
  "loop-guard": "После каждых 25 вызовов без сообщения пользователя просит коротко отчитаться.",
  "memory-brief": "В начале чата добавляет краткую сводку памяти проекта и общих заметок."
};
const approved: Record<Approval, string> = {
  confirmed: "Подтверждён",
  not_confirmed: "Не подтверждён",
  no_approval_needed: "Подтверждение не нужно",
  unknown: "Подтверждение неизвестно",
};
const events: Record<string, string> = {
  sessionstart: "Начало чата", sessionend: "Завершение чата", userpromptsubmit: "Новое сообщение",
  pretooluse: "Перед вызовом инструмента", posttooluse: "После вызова инструмента",
  posttoolusefailure: "После сбоя инструмента", subagentstart: "Запуск помощника",
  subagentstop: "Завершение помощника", stop: "Конец хода", notification: "Оповещение",
  permissionrequest: "Запрос разрешения", precompact: "Перед сокращением истории",
};
const timing: Record<string, string> = {
  sessionstart: "в начале чата", sessionend: "при завершении чата", userpromptsubmit: "при новом сообщении",
  pretooluse: "перед вызовом инструмента", posttooluse: "после вызова инструмента",
  subagentstart: "при запуске помощника", subagentstop: "при завершении помощника", stop: "в конце хода",
};
const api = createApi();

export function partRunView(part: Part, time: Intl.DateTimeFormat) {
  const run = part.lastRun;
  const stamp = run?.at ? Date.parse(run.at) : NaN;
  const triggers = (part.events ?? []).map(event => timing[event.toLowerCase()]).filter(Boolean);
  const external = triggers.length ? part.description.trim().replace(/[.!?]+$/, "") + " — " + triggers.join(", ") + "." : part.description;
  return {
    description: Object.hasOwn(copy, part.id) ? copy[part.id] : external,
    when: Number.isFinite(stamp) ? time.format(stamp) : run ? "Время неизвестно" : "Ещё не запускался",
    status: run ? run.fault === null ? "Без сбоя" : "Со сбоем" : null,
    tone: run?.fault === null ? "ok" : "bad",
  };
}

export function installationView(installation: Installation | undefined, harness: string) {
  const codex = harness === "codex";
  const install = codex
    ? "Откройте плагины в Codex, выберите «agent-herder», нажмите «Установить», затем подтвердите хук в /hooks."
    : "Откройте /plugin в Claude Code, выберите «agent-herder» и нажмите «Установить».";
  switch (installation) {
    case "confirmed": return { tone: "ok", text: "Установлен и подтверждён" };
    case "no_approval_needed": return { tone: "ok", text: "Установлен, подтверждение не нужно" };
    case "needs_approval": return { tone: "wait", text: "Установлен, не подтверждён",
      action: "Откройте /hooks в Codex и подтвердите все события пастуха." };
    case "needs_update": return { tone: "wait", text: "Установлен, нужна новая версия",
      action: codex ? "Обновите «agent-herder» в плагинах Codex, затем подтвердите хук в /hooks."
        : "Откройте /plugin в Claude Code, выберите «agent-herder» и нажмите «Обновить»." };
    case "disabled": return { tone: "wait", text: "Установлен, но выключен",
      action: codex ? "Включите «agent-herder» в плагинах Codex и подтвердите хук в /hooks."
        : "Откройте /plugin в Claude Code, выберите «agent-herder» и нажмите «Включить»." };
    case "missing": return { tone: "wait", text: "Не установлен или не включён", action: install };
    default: return { tone: "wait", text: "Не удалось проверить", action: "Нажмите «Обновить сведения»." };
  }
}

export function foreignView(places: Place[]) {
  return places.flatMap(place => (place.inventory?.foreign ?? []).map(hook => ({
    event: events[hook.event.toLowerCase()] ?? "Другое событие",
    owner: hook.owner?.split("@")[0] || "Своя запись",
    place: place.machine + " · " + (place.harness === "codex" ? "Codex" : "Claude Code"),
    approval: approved[hook.approval],
  })));
}

export function hasPartReceipt(reply: Receipt | undefined, id: string, enabled: boolean) {
  return reply?.ok === true && reply.id === id && reply.enabled === enabled;
}

async function readParts() {
  const result = await api<Parts>("/api/hooks/parts");
  if (!Array.isArray(result?.parts)) throw new Error("Missing hook parts");
  return result;
}

async function readPlaces() {
  const result = await api<{ places: Place[] }>("/api/extensions/hooks");
  if (!Array.isArray(result?.places)) throw new Error("Missing hook installations");
  return result.places;
}

export function ExtensionHooks() {
  const [parts, setParts] = React.useState<Parts>();
  const [places, setPlaces] = React.useState<Place[]>();
  const [partsIssue, setPartsIssue] = React.useState("");
  const [placesIssue, setPlacesIssue] = React.useState(false);
  const [loadingParts, setLoadingParts] = React.useState(true);
  const [loadingPlaces, setLoadingPlaces] = React.useState(true);
  const [pending, setPending] = React.useState<string>();
  const [unchecked, setUnchecked] = React.useState(false);
  const [legacyOpen, setLegacyOpen] = React.useState(false);
  const working = React.useRef(false);
  const time = React.useMemo(() => new Intl.DateTimeFormat("ru", { dateStyle: "short", timeStyle: "short" }), []);

  const refresh = React.useCallback(() => {
    if (working.current) return;
    working.current = true;
    setLoadingParts(true);
    setLoadingPlaces(true);
    void readParts().then(data => {
      setParts(data); setPartsIssue(""); setUnchecked(false);
    }, () => {
      setPartsIssue("Не удалось прочитать состояние частей."); setUnchecked(true);
    }).finally(() => { setLoadingParts(false); working.current = false; });
    void readPlaces().then(data => {
      setPlaces(data); setPlacesIssue(false);
    }, () => {
      setPlacesIssue(true);
    }).finally(() => setLoadingPlaces(false));
  }, []);
  React.useEffect(refresh, [refresh]);

  const change = async (part: Part) => {
    if (working.current || unchecked) return;
    working.current = true;
    setPending(part.id);
    setPartsIssue("");
    const enabled = !part.enabled;
    try {
      const reply = await api<Receipt>(`/api/hooks/parts/${encodeURIComponent(part.id)}`, {
        method: "POST", body: JSON.stringify({ source: "owner", enabled }),
      }).catch(() => undefined);
      if (hasPartReceipt(reply, part.id, enabled)) {
        setParts(previous => previous && {
          ...previous, parts: previous.parts.map(row => row.id === part.id ? { ...row, enabled } : row),
        });
      } else {
        // A missing receipt is resolved by a read, not by resending the write.
        const observed = await readParts().catch(() => undefined);
        if (observed) {
          setParts(observed);
          if (observed.parts.find(row => row.id === part.id)?.enabled !== enabled) {
            setPartsIssue(`Не удалось переключить «${part.title}».`);
          }
        } else {
          setUnchecked(true);
          setPartsIssue(`Не удалось проверить «${part.title}». Обновите сведения перед следующим изменением.`);
        }
      }
    } finally {
      working.current = false;
      setPending(undefined);
    }
  };

  const foreign = foreignView(places ?? []);
  return <section className="extension-stack" id="extension-hooks" aria-label="Хуки">
    <section className="card hook-card">
      <div className="hook-card-head">
        <div>
          <h2 className="section-title">Хуки пастуха</h2>
          <p className="hint">{parts?.machine ? `Части на машине «${parts.machine}».` : "Части на машине пастуха."} Изменения действуют со следующего события.</p>
        </div>
        <button type="button" className="btn" disabled={loadingParts || loadingPlaces || pending !== undefined} onClick={refresh}>Обновить сведения</button>
      </div>
      {partsIssue && <p className="notice bad" role="status">{partsIssue}</p>}
      {!!parts?.warnings?.length && <p className="notice wait">Не все настройки частей удалось прочитать.</p>}
      {!parts && loadingParts && <p className="notice" role="status">Загружаем части…</p>}
      {parts?.parts.length ? <ul className="rows">
        {parts.parts.map(part => {
          const run = partRunView(part, time);
          return <li key={part.id} data-extension-state={part.enabled ? "on" : "off"}>
            <div className="row-top">
              <strong>{part.title}</strong>
              <button type="button" className="btn" aria-label={`Переключить «${part.title}»`} aria-pressed={part.enabled}
                disabled={loadingParts || unchecked || pending !== undefined} onClick={() => void change(part)}>
                <span className="extension-switch" aria-hidden="true" />
                {pending === part.id ? "Сохраняем…" : part.enabled ? "Включено" : "Выключено"}
              </button>
            </div>
            <div className="row-sub">{run.description}</div>
            <div className="row-sub hook-run">
              <span>{part.lastRun ? "Последний запуск: " : ""}{run.when}</span>
              {run.status && <span className={`state ${run.tone}`}>{run.status}</span>}
            </div>
          </li>;
        })}
      </ul> : parts && <p className="empty">На этой машине пока нет частей хука.</p>}
    </section>
    <section className="card hook-card">
      <h2 className="section-title">Установка и подтверждение</h2>
      {placesIssue && <p className="notice bad" role="status">Не удалось обновить сведения о машинах.</p>}
      {loadingPlaces && !places && <p className="notice" role="status">Проверяем машины и среды…</p>}
      {places?.length ? <ul className="rows">
        {places.map(place => {
          const view = installationView(place.inventory?.installation, place.harness);
          const multiple = places.some(other => other !== place && other.machine === place.machine && other.harness === place.harness);
          return <li key={JSON.stringify([place.machine, place.harness, place.instance])}>
            <div className="row-top hook-place">
              <strong>{place.machine} · {place.harness === "codex" ? "Codex" : "Claude Code"}{multiple ? ` · ${place.instance}` : ""}</strong>
              <span className={`state ${view.tone}`}>{view.text}</span>
            </div>
            {view.action && <div className="row-sub">{view.action}</div>}
          </li>;
        })}
      </ul> : places && <p className="empty">Нет подключённых машин с Codex или Claude Code.</p>}
      <details className="hook-details">
        <summary>Сторонние хуки{foreign.length ? ` (${foreign.length})` : ""}</summary>
        {(placesIssue || !places || places.some(place => !place.inventory || place.inventory.incomplete)) &&
          <p className="notice wait">Список может быть неполным: не все сведения доступны.</p>}
        {foreign.length ? <ul className="rows">
          {foreign.map((hook, index) => <li key={index}>
            <div className="row-top hook-place">
              <strong>{hook.owner} · {hook.event}</strong><span className="row-sub">{hook.approval}</span>
            </div>
            <div className="row-sub">{hook.place}</div>
          </li>)}
        </ul> : places && !placesIssue && places.every(place => place.inventory && !place.inventory.incomplete) &&
          <p className="empty">В доступных средах сторонних хуков не найдено.</p>}
      </details>
    </section>
    <details className="hook-details" onToggle={event => setLegacyOpen(event.currentTarget.open)}>
      <summary>Подробности: общие запреты и старые события</summary>
      {legacyOpen && <div className="extension-stack"><HooksRuntimeSwitch /><HooksSection /></div>}
    </details>
  </section>;
}
