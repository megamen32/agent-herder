import * as React from "react";
import { commonFields, folded, oneTapField, outcome, questionText, type HumanQuestion, type Outcome } from "./human-question-inbox-model.mjs";

export type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
export type Answered = {title: string; text: string};
type Inbox = {questions: unknown; partial?: boolean; failed_sources?: string[]};
type Read = (inbox: Inbox) => void;

/** Reads the questions now, every `every` ms while the page is looked at, and on return to it. */
export function usePolled(read: () => Promise<void>, every: number) {
  React.useEffect(() => {
    const update = () => { if (!document.hidden) void read(); };
    void read();
    const timer = window.setInterval(update, every);
    document.addEventListener("visibilitychange", update);
    return () => { window.clearInterval(timer); document.removeEventListener("visibilitychange", update); };
  }, [read, every]);
}
export const readInbox = async (request: Request, take: Read) => take(await request<Inbox>("/api/human-questions", {cache: "no-store"}));

/** What is left of an answered question: one row. */
export function AnsweredRow({title, text}: Answered) {
  return <p role="status" className="question-result"><span>{title}</span> <strong>✓ {text}</strong></p>;
}

/** The options of one question. The pressed one is marked at once and the rest
 * step back; a refusal brings them back with the error right under them. */
export function QuestionForm({q, request, disabled, here, onAnswered}: {
  q: HumanQuestion; request: Request; disabled: boolean;
  /** Shown inside the very chat that asks. */
  here?: boolean;
  onAnswered: (id: string, answered: Answered) => void;
}) {
  const all = commonFields(q);
  const tap = oneTapField(q);
  const [choices, setChoices] = React.useState<Record<string, string[]>>({});
  const [text, setText] = React.useState<Record<string, string>>({});
  const [sending, setSending] = React.useState(false);
  const [error, setError] = React.useState("");
  const busy = React.useRef(false);
  if (!all.length) return <><p className="question-text">{questionText(q)}</p>
    <p className="question-hint">{here ? "Ответьте обычным сообщением в этом чате." : "Ответить можно в самом чате."}</p></>;
  const values = (id: string) => [...(choices[id] ?? []), ...(text[id]?.trim() ? [text[id]] : [])];
  const fields = all.filter(f => !f.when || f.when.every(c => values(c.key).includes(c.value) === (c.op === "eq")));
  const complete = fields.every(f => f.required === false || values(f.id).length > 0) && fields.some(f => values(f.id).length > 0);
  const send = async (answers: Record<string, string[]>) => {
    if (busy.current || disabled) return;
    busy.current = true;
    setSending(true);
    setError("");
    const result: Outcome = await request<{status: string}>("/api/human-questions/reply", {method: "POST", body: JSON.stringify({id: q.id, answers})})
      .then(reply => outcome(reply.status), () => outcome("unconfirmed"));
    if (result.done) onAnswered(q.id, folded(q, answers, result));
    else setError(result.text);
    busy.current = false;
    setSending(false);
  };
  const submit = () => {
    if (complete) void send(Object.fromEntries(fields.filter(f => values(f.id).length).map(f => [f.id, values(f.id)])));
  };
  const pick = (id: string, multi: boolean, label: string, on: boolean) => {
    if (!multi) setText(old => ({...old, [id]: ""}));
    setChoices(old => {
      const other = multi ? (old[id] ?? []).filter(v => v !== label) : [];
      return {...old, [id]: on ? [...other, label] : other};
    });
  };
  const write = (id: string, multi: boolean, value: string) => {
    if (!multi) setChoices(old => ({...old, [id]: []}));
    setText(old => ({...old, [id]: value}));
  };
  const step = (on: boolean) => sending ? (on ? " question-picked" : " question-back") : "";
  const own = text[tap?.id ?? ""]?.trim();
  return <form aria-busy={sending} onSubmit={event => { event.preventDefault(); submit(); }}>
    {fields.map(f => <fieldset key={f.id} className="question-field" disabled={disabled || sending}>
      <legend>{f.question}</legend>
      {f.description && <p>{f.description}</p>}
      <div className="question-taps">{f.options.map(({label, description}) => {
        const on = choices[f.id]?.includes(label) ?? false;
        const words = <><span>{sending && on && "✓ "}{label}</span>{description && <small>{description}</small>}</>;
        return tap
          ? <button type="button" key={label} className={"question-tap" + step(on)}
              onClick={() => { pick(f.id, false, label, true); void send({[f.id]: [label]}); }}>{words}</button>
          : <label key={label} className={"question-tap question-choice" + step(on)}>
              <input type={f.multi ? "checkbox" : "radio"} name={`${q.id}:${f.id}`} checked={on}
                onChange={event => pick(f.id, f.multi, label, event.target.checked)}/>
              <span className="question-words">{words}</span></label>;
      })}</div>
      {f.allow_free_text && <label className={"question-own" + step(!!text[f.id]?.trim())}>Свой ответ
        <textarea maxLength={4096} rows={2} value={text[f.id] ?? ""} onChange={event => write(f.id, f.multi, event.target.value)}/></label>}
    </fieldset>)}
    {(!tap || own) && <button type="submit" className="btn main" disabled={disabled || sending || !complete}>Ответить</button>}
    {error && <p role="alert" className="question-error">{error}</p>}
  </form>;
}
