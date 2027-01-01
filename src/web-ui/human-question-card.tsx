import * as React from "react";
import { claudeWebLink, commonFields, folded, nativeReply, outcome, questionText,
  type CommonField, type HumanQuestion, type NativeDraft, type QuestionTurn } from "./human-question-inbox-model.mjs";
import { useOrdinaryReply, useQuestionDraft } from "./question-turn-delivery.js";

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

type Step = {id:string; question:string};
type StepProps = {
  fields:Step[]; missing:Step[]; required?:boolean; ready:boolean; disabled:boolean;
  sending:boolean; storageFailed:boolean; submit:() => void; children:(id:string) => React.ReactNode;
};

/** Shared keyboard/focus and skip behavior for native forms and ordinary chat replies. */
function QuestionSteps({fields, missing, required, ready, disabled, sending, storageFailed, submit, children}: StepProps) {
  const [at, setAt] = React.useState(0);
  const index = Math.min(at, fields.length - 1);
  const step = fields[index];
  const last = index === fields.length - 1;
  const fieldset = React.useRef<HTMLFieldSetElement>(null);
  const shouldFocus = React.useRef(false);
  React.useLayoutEffect(() => {
    if (!shouldFocus.current) return;
    shouldFocus.current = false;
    const frame = requestAnimationFrame(() => {
      (fieldset.current?.querySelector<HTMLElement>("textarea:not(:disabled), input:not(:disabled)") ?? fieldset.current)?.focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [step?.id]);
  if (!step) return null;
  const go = (to:number) => { shouldFocus.current = true; setAt(to); };
  return <form className="question-turn" aria-busy={sending} onSubmit={event => {
    event.preventDefault();
    if (last && ready && !disabled && !sending) submit();
  }}>
    {fields.length > 1 && <strong role="status">Вопрос {index + 1} из {fields.length}</strong>}
    <fieldset ref={fieldset} tabIndex={-1} key={step.id} className="question-field" disabled={disabled || sending}>
      <legend>{step.question}</legend>
      {children(step.id)}
    </fieldset>
    {last && missing.length > 0 && <p className="question-hint" role="status">
      {required ? "Заполните обязательные поля. " : ""}
      Без ответа: {missing.map(f => `№ ${fields.indexOf(f) + 1} «${f.question}»`).join("; ")}.
    </p>}
    {storageFailed && <p role="status">Браузер не сохраняет черновик после перезагрузки.</p>}
    <div className="question-nav">
      {index > 0 && <button type="button" className="quiet-button" onClick={() => go(index - 1)}>Назад</button>}
      {last
        ? <button key="send" type="submit" className="btn main" disabled={disabled || sending || !ready}>{sending ? "Отправляем…" : "Отправить"}</button>
        : <button key="next" type="button" className="btn main" onClick={event => {event.preventDefault(); go(index + 1);}}>Далее</button>}
    </div>
  </form>;
}

const emptyNative: NativeDraft & {pending?: boolean} = {choices:{}, text:{}};
function NativeQuestion({q, request, disabled, onAnswered, refresh}: {
  q:HumanQuestion; request:Request; disabled:boolean; onAnswered:QuestionProps["onAnswered"]; refresh:() => Promise<void>;
}) {
  const {value:draft, save, read, storageFailed} = useQuestionDraft(q.id, emptyNative);
  const [sending, setSending] = React.useState(false);
  const [error, setError] = React.useState("");
  const busy = React.useRef(false);
  const {visible, answers, missing} = nativeReply(commonFields(q), draft);
  const required = missing.some(f => f.required !== false);
  const send = async () => {
    if (busy.current || read().pending || disabled) return;
    busy.current = true;
    setSending(true);
    setError("");
    save({...draft, pending:true});
    try {
      const reply = await request<{status:string}>("/api/human-questions/reply", {
        method:"POST", body:JSON.stringify({id:q.id, answers}), signal:AbortSignal.timeout(35_000)
      });
      const result = outcome(reply.status);
      if (result.done) {
        save({...emptyNative, pending:true});
        onAnswered(q.id, folded(q, answers, result));
      } else void refresh();
    } catch (e) {
      // This route emits 400 only for invalid input, before the answer is used.
      if (e instanceof Error && (e.message === "invalid_question_answer" || /^400\b/.test(e.message))) {
        save(draft);
        setError("Не удалось отправить ответ. Черновик сохранён.");
      } else void refresh();
    } finally { busy.current = false; setSending(false); }
  };
  const pick = (f:CommonField, label:string, on:boolean) => {
    const other = f.multi ? (draft.choices[f.id] ?? []).filter(v => v !== label) : [];
    save({choices:{...draft.choices, [f.id]:on ? [...other,label] : other},
      text:f.multi ? draft.text : {...draft.text,[f.id]:""}});
  };
  const write = (f:CommonField, text:string) => {
    save({choices:f.multi ? draft.choices : {...draft.choices,[f.id]:[]}, text:{...draft.text,[f.id]:text}});
  };
  return <>
    <QuestionSteps fields={visible} missing={missing} required={required} ready={!required && !!Object.keys(answers).length}
      disabled={disabled || !!draft.pending} storageFailed={storageFailed} sending={sending} submit={() => void send()}>
      {id => {
        const f = visible.find(f => f.id === id)!;
        return <>
          {f.description && <p>{f.description}</p>}
          {f.options.length > 0 && <div className="question-taps">{f.options.map(({label,description}) => (
            <label key={label} className="question-tap question-choice">
              <input type={f.multi ? "checkbox" : "radio"} name={`${q.id}:${f.id}`}
                checked={draft.choices[id]?.includes(label) ?? false}
                onChange={event => pick(f,label,event.target.checked)}/>
              <span className="question-words"><span>{label}</span>{description && <small>{description}</small>}</span>
            </label>
          ))}</div>}
          <label className="question-own">Ваш ответ
            <textarea maxLength={4096} rows={2} value={draft.text[id] ?? ""} disabled={!f.allow_free_text}
              placeholder={!f.allow_free_text ? "Можно только выбрать вариант" : undefined}
              onChange={event => write(f,event.target.value)}/>
          </label>
        </>;
      }}
    </QuestionSteps>
    {error && <p className="question-error" role="alert">{error}</p>}
    {draft.pending && !sending && <p className="question-error" role="alert">
      Доставка ответа не подтверждена. Черновик сохранён.{" "}
      <button type="button" className="quiet-button" onClick={() => void refresh()}>Обновить статус</button>
    </p>}
  </>;
}

function OrdinaryQuestion({turn, request, disabled}: {turn:QuestionTurn; request:Request; disabled:boolean}) {
  const {value, write, send, check, sending, checking, storageFailed} = useOrdinaryReply(turn,request);
  const fields = turn.rows.filter(q => !value.sent.includes(q.id)).map(q => ({id:q.id, question:questionText(q)}));
  const missing = fields.filter(f => !value.text[f.id]?.trim());
  return <>
    {turn.rows.some(q => value.sent.includes(q.id)) && <p role="status" className="question-result"><strong>Ответ отправлен в чат.</strong></p>}
    <QuestionSteps fields={fields} missing={missing} ready={fields.length > missing.length}
      disabled={disabled || !!value.attempt} sending={sending} storageFailed={storageFailed} submit={() => void send()}>
      {id => <label className="question-own">Ваш ответ
        <textarea maxLength={4096} rows={2} value={value.text[id] ?? ""} onChange={event => write(id,event.target.value)}/>
      </label>}
    </QuestionSteps>
    {value.failed && <p className="question-error" role="alert">Не удалось отправить ответ. Черновик сохранён.</p>}
    {value.attempt && !sending && <p className="question-error" role="alert">
      Доставка ответа не подтверждена. Черновик сохранён.{" "}
      <button type="button" className="quiet-button" disabled={checking} onClick={() => void check()}>Проверить доставку</button>
    </p>}
  </>;
}

type QuestionProps = {
  turn:QuestionTurn; request:Request; disabled:boolean; onAnswered:(id:string, answered:Answered) => void;
  refresh:() => Promise<void>;
};

/** The same turn in both the chat and the Questions inbox. */
export function QuestionCard({turn, ...props}: QuestionProps) {
  if (turn.session) return <OrdinaryQuestion turn={turn} {...props}/>;
  const [q] = turn.rows;
  const web = claudeWebLink(q);
  if (web) return <>{commonFields({...q, read_only:false}).map(f => <div key={f.id}>
    <p>{f.question}</p><ul>{f.options.map(o => <li key={o.label}>{o.label}{o.description && ` — ${o.description}`}</li>)}</ul>
  </div>)}<a className="quiet-button" href={web}>Ответить на claude.ai</a></>;
  if (commonFields(q).length) return <NativeQuestion q={q} {...props}/>;
  return <p className="question-text">{questionText(q)}</p>;
}
