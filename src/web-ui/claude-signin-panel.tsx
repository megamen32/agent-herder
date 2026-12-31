import React from "react";
import {
  attemptView,
  canStart,
  pollDelay,
  profileName,
  profileView,
  type SigninProfile,
} from "./claude-signin-model.mjs";
import { SwitchButton, useSwitchedOff } from "./switched-off.js";

const ENDPOINT = "/api/settings/claude-signin";

async function send(action: "start" | "code" | "cancel", body: Record<string, string>): Promise<string | null> {
  const response = await fetch(`${ENDPOINT}/${action}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
    cache: "no-store",
  });
  if (response.ok) return null;
  const answer = await response.json().catch(() => null) as { error?: string } | null;
  return answer?.error ?? "Пастух не принял запрос. Обновите страницу.";
}

function CodeForm({ id, link, onSent }: { id: string; link: string; onSent: (error: string | null) => void }) {
  const [code, setCode] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    setBusy(true);
    const error = await send("code", { id, code });
    // The code is not kept on the page after it is sent.
    setCode("");
    setBusy(false);
    onSent(error);
  };
  return <form className="claude-signin-code" onSubmit={submit}>
    <p className="hint">1. Откройте ссылку и войдите в нужный аккаунт Claude.</p>
    <a className="btn" href={link} target="_blank" rel="noopener noreferrer">Открыть страницу входа</a>
    <label className="field">2. Вставьте код, который покажет Claude
      <input type="text" value={code} onChange={event => setCode(event.target.value)} autoComplete="off" spellCheck={false} required />
    </label>
    <div className="claude-signin-actions">
      <button className="btn main" type="submit" disabled={busy || !code.trim()}>Отправить код</button>
      <button className="btn" type="button" onClick={() => void send("cancel", { id }).then(onSent)}>Отменить</button>
    </div>
  </form>;
}

function ProfileRow({ profile, now, onChange }: { profile: SigninProfile; now: number; onChange: (error: string | null) => void }) {
  const { state, limits, action } = profileView(profile, now);
  const step = attemptView(profile.attempt);
  const start = () => void send("start", { id: profile.id }).then(onChange);
  return <li>
    <div className="row-top">
      <strong>{profileName(profile.id)}</strong>
      <span className={`state ${state.tone}`}>{state.text}</span>
      <SwitchButton kind="account" id={`claude:${profile.id}`} />
    </div>
    {limits && <p className="row-sub">{limits.text}</p>}
    {limits?.last && <p className="row-sub">{limits.last}</p>}
    {step.step === "code" && <CodeForm id={profile.id} link={step.link} onSent={onChange} />}
    {(step.step === "starting" || step.step === "checking") && <p className="row-sub">{step.text}</p>}
    {step.step === "result" && <p className={`notice ${step.tone === "ok" ? "" : step.tone}`.trim()}>{step.text}</p>}
    {canStart(profile.attempt) && <div className="claude-signin-actions">
      <button className={`btn${action.main ? " main" : ""}`} type="button" onClick={start}>{action.text}</button>
    </div>}
  </li>;
}

/** «Вход в Claude»: the state of every Claude profile and a sign-in by link and code. */
export function ClaudeSigninPanel() {
  const [profiles, setProfiles] = React.useState<SigninProfile[] | null>(null);
  const [now, setNow] = React.useState(Date.now());
  const [error, setError] = React.useState<string | null>(null);
  const off = useSwitchedOff();
  const load = React.useCallback(async () => {
    try {
      const response = await fetch(ENDPOINT, { cache: "no-store" });
      if (!response.ok) throw new Error();
      const answer = await response.json() as { now: number; profiles: SigninProfile[] };
      setProfiles(answer.profiles);
      setNow(answer.now);
    } catch {
      setError("Не удалось узнать, где выполнен вход в Claude.");
    }
  }, []);
  // A profile switched off on the site leaves the card at once.
  React.useEffect(() => { void load(); }, [load, off]);
  const delay = profiles ? pollDelay(profiles) : 0;
  React.useEffect(() => {
    if (!delay) return;
    const timer = window.setInterval(() => void load(), delay);
    return () => window.clearInterval(timer);
  }, [delay, load]);
  const changed = (problem: string | null) => { setError(problem); void load(); };
  return <section className="card claude-signin" aria-label="Вход в Claude">
    <h2 className="section-title">Вход в Claude</h2>
    <p className="hint">Claude Code сам продлевает вход до срока, который указан у профиля. Входить заново нужно, только когда здесь написано «Нужно войти».</p>
    {error && <p className="notice bad">{error}</p>}
    {profiles && profiles.length === 0 && <p className="empty">Пастух не знает ни одного профиля Claude на этой машине.</p>}
    {profiles && profiles.length > 0 && <ul className="rows">
      {profiles.map(profile => <ProfileRow key={profile.id} profile={profile} now={now} onChange={changed} />)}
    </ul>}
  </section>;
}
