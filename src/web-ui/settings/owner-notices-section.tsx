import React from "react";

/** What the owner sets for notices; read by herder on every look, no restart. */
type NoticeSettings = {
  questions: boolean;
  finished: boolean;
  agent_minutes: number;
  quiet_minutes: number;
  finished_without: string[];
  channels: Record<string, boolean>;
  extra_wait_seconds: number;
};
const PATH = "/api/owner-notices/settings";
const CHANNELS: [string, string][] = [["web_push", "Уведомления в браузере (телефон и компьютер)"]];
/** A foreign or half answer must not take the settings page down. */
export const readSettings = (v: Partial<NoticeSettings> | null): NoticeSettings | null =>
  v && typeof v.questions === "boolean" && typeof v.finished === "boolean" && Array.isArray(v.finished_without)
    ? {...v, channels: v.channels ?? {}} as NoticeSettings : null;

export function OwnerNoticesSection() {
  const [value, setValue] = React.useState<NoticeSettings | null>(null);
  const [status, setStatus] = React.useState("");
  React.useEffect(() => {
    let active = true;
    fetch(PATH, {cache: "no-store", credentials: "same-origin"})
      .then(r => r.ok ? r.json() : Promise.reject(Error(String(r.status))))
      .then(v => {
        const read = readSettings(v);
        if (!read) throw Error("settings");
        if (active) setValue(read);
      })
      .catch(() => { if (active) setStatus("Настройки уведомлений сейчас недоступны."); });
    return () => { active = false; };
  }, []);
  const save = async (next: NoticeSettings) => {
    setValue(next);
    setStatus("Сохраняю…");
    try {
      const r = await fetch(PATH, {method: "POST", credentials: "same-origin", headers: {"content-type": "application/json"}, body: JSON.stringify(next)});
      setStatus(r.ok ? "Сохранено. Действует сразу." : "Не сохранилось. Проверьте числа и попробуйте ещё раз.");
    } catch { setStatus("Не сохранилось: нет связи с пастухом."); }
  };
  if (!value) return status ? <section className="herder-settings-block" aria-label="Уведомления"><h3>Уведомления</h3><p>{status}</p></section> : null;
  const number = (key: "agent_minutes" | "quiet_minutes", label: string, hint: string) =>
    <label className="herder-settings-row">{label}
      <input type="number" min={0} max={key === "agent_minutes" ? 10080 : 1440} defaultValue={value[key]}
        onBlur={e => { const n = Math.max(0, Number(e.target.value) || 0); if (n !== value[key]) void save({...value, [key]: n}); }}/>
      <small>{hint}</small>
    </label>;
  return <section className="herder-settings-block" aria-label="Уведомления">
    <h3>Уведомления</h3>
    <label className="herder-settings-row"><input type="checkbox" checked={value.questions}
      onChange={e => void save({...value, questions: e.target.checked})}/> Сообщать о вопросах агентов</label>
    <label className="herder-settings-row"><input type="checkbox" checked={value.finished}
      onChange={e => void save({...value, finished: e.target.checked})}/> Сообщать, когда ваша сессия закончила работу</label>
    {number("agent_minutes", "Вопрос из сессии агента — через, минут", "Сначала отвечает агент, который её запустил. Если за это время никто не ответил, придёт уведомление.")}
    {number("quiet_minutes", "Сессия закончила — после тишины, минут", "Столько сессия должна молчать после ответа, чтобы считаться законченной.")}
    <label className="herder-settings-row">Без уведомления о конце (через запятую)
      <input type="text" defaultValue={value.finished_without.join(", ")}
        onBlur={e => {
          const names = e.target.value.split(",").map(s => s.trim()).filter(Boolean);
          if (names.join() !== value.finished_without.join()) void save({...value, finished_without: names});
        }}/>
      <small>Например, claude-web: приложение Claude само сообщает о конце.</small>
    </label>
    <fieldset className="herder-settings-row"><legend>Куда присылать</legend>
      {CHANNELS.map(([name, label]) => <label key={name}><input type="checkbox" checked={value.channels[name] ?? true}
        onChange={e => void save({...value, channels: {...value.channels, [name]: e.target.checked}})}/> {label}</label>)}
    </fieldset>
    {status && <p role="status">{status}</p>}
  </section>;
}
