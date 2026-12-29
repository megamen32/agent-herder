import * as React from "react";
import { HumanQuestionPush } from "./human-question-push.js";
import { OwnerNoticesInbox } from "./owner-notices-inbox.js";
import { claudeWebLink, commonFields, oneTapField, pendingQuestions, questionText, type HumanQuestion } from "./human-question-inbox-model.mjs";
import { readProblem } from "./codex-navigation.js";
import { sessionAddress } from "./session-sidebar.js";
import "./human-question-inbox.css";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type Inbox = {questions: unknown; partial?: boolean; failed_sources?: string[]};
const currentQuestion = () => new URLSearchParams(window.location.search).get("question");
const names = {goal:"Общее дело",workflow:"Процесс",human_request:"Запрос агента",opencode:"OpenCode",codex:"Codex",claude:"Claude",chatgpt_dot:"ChatGPT Dot"};

type Result = (id:string,text:string)=>void;
const UNCERTAIN="Ответ не подтверждён. Проверьте исходную сессию перед повторной отправкой.";

function QuestionForm({q,request,refresh,disabled,onResult}:{q:HumanQuestion;request:Request;refresh:()=>Promise<void>;disabled:boolean;onResult:Result}) {
  const all=commonFields(q);
  const tap=oneTapField(q);
  const [choices,setChoices]=React.useState<Record<string,string[]>>({});
  const [text,setText]=React.useState<Record<string,string>>({});
  const [feedback,setFeedback]=React.useState("");
  const sent=React.useRef(false);
  if (!all.length) return <><p className="question-text">{questionText(q)}</p><p>Ответьте через исходную сессию.</p></>;
  const values=(id:string)=>[...(choices[id]??[]),...(text[id]?.trim()?[text[id]]:[])];
  const fields=all.filter(f=>!f.when || f.when.every(c=>values(c.key).includes(c.value)===(c.op==="eq")));
  const complete=fields.every(f=>f.required===false || values(f.id).length>0);
  const send=async(answers:Record<string,string[]>)=>{
    if (sent.current || disabled) return;
    sent.current=true;
    setFeedback("Отправляем…");
    let result=UNCERTAIN;
    try {
      const reply=await request<{status:string}>("/api/human-questions/reply",{method:"POST",body:JSON.stringify({id:q.id,answers})});
      result=reply.status==="answered"?"Ответ принят.":reply.status==="already_closed"?"Уже отвечено.":UNCERTAIN;
    } catch { /* Unknown outcome: never resend automatically. */ }
    setFeedback(result);
    onResult(q.id,result);
    await refresh();
  };
  const submit=()=>{
    if (complete) void send(Object.fromEntries(fields.filter(f=>values(f.id).length).map(f=>[f.id,values(f.id)])));
  };
  const textarea=(id:string,multi:boolean)=><label>Свой ответ<textarea maxLength={4096} value={text[id]??""} onChange={event=>{
    const value=event.target.value;
    if (!multi) setChoices(old=>({...old,[id]:[]}));
    setText(old=>({...old,[id]:value}));
  }}/></label>;
  if (tap) return <form onSubmit={event=>{event.preventDefault();submit();}}>
    <fieldset className="question-field" disabled={disabled||!!feedback}>
      <legend>{tap.question}</legend>
      {tap.description && <p>{tap.description}</p>}
      <div className="question-taps">{tap.options.map(({label,description})=>
        <button type="button" key={label} className="question-tap" onClick={()=>void send({[tap.id]:[label]})}>
          <span>{label}</span>{description && <small>{description}</small>}
        </button>)}</div>
      {tap.allow_free_text && textarea(tap.id,false)}
    </fieldset>
    {tap.allow_free_text && <button type="submit" className="quiet-button" disabled={disabled||!!feedback||!text[tap.id]?.trim()}>Ответить</button>}
    {feedback && <p role="status">{feedback}</p>}
  </form>;
  return <form onSubmit={event=>{event.preventDefault();submit();}}>
    {fields.map(f=><fieldset key={f.id} className="question-field" disabled={disabled||!!feedback}>
      <legend>{f.question}</legend>
      {f.description && <p>{f.description}</p>}
      {f.options.map(({label,description})=><label key={label} className="claude-choice">
        <input type={f.multi?"checkbox":"radio"} name={`${q.id}:${f.id}`} checked={choices[f.id]?.includes(label)??false}
          onChange={event=>{
            const checked=event.target.checked;
            if (!f.multi) setText(old=>({...old,[f.id]:""}));
            setChoices(old=>{
              const other=f.multi?(old[f.id]??[]).filter(v=>v!==label):[];
              return {...old,[f.id]:checked?[...other,label]:other};
            });
          }}/>
        <span>{label}{description && <small> — {description}</small>}</span>
      </label>)}
      {f.allow_free_text && textarea(f.id,f.multi)}
    </fieldset>)}
    <button type="submit" className="quiet-button" disabled={disabled||!!feedback||!complete||!fields.some(f=>values(f.id).length)}>Ответить</button>
    {feedback && <p role="status">{feedback}</p>}
  </form>;
}

// The cabinet imports this module even while the composer is active.
navigator.serviceWorker?.addEventListener('message',event=>{
  if(event.data?.type!=='herder-open-question'||typeof event.data.id!=='string')return;
  const url=new URL('/',location.origin);
  url.searchParams.set('page','questions');url.searchParams.set('question',event.data.id);
  history.pushState(null,'',url);
  window.dispatchEvent(new PopStateEvent('popstate'));
});

export function HumanQuestionInbox({request}: {request: Request}) {
  const [rows,setRows] = React.useState<HumanQuestion[]>([]);
  const [partial,setPartial] = React.useState("");
  const [loading,setLoading] = React.useState(true);
  const [error,setError] = React.useState("");
  const [selected,setSelected] = React.useState(currentQuestion);
  // Outcome of an answer sent from this page, kept after its card disappears.
  const [results,setResults] = React.useState<Record<string,{title:string;text:string}>>({});
  const seq = React.useRef(0);
  const refresh = React.useCallback(async () => {
    const id = ++seq.current;
    try {
      const result = await request<Inbox>("/api/human-questions", {cache:"no-store"});
      if (id !== seq.current) return;
      if (!Array.isArray(result.questions)) throw Error("Сервер не вернул список вопросов.");
      const clean = pendingQuestions(result.questions);
      setRows(clean);
      setPartial(result.partial || clean.length !== result.questions.length ? ["Не все источники сейчас ответили. Показаны подтверждённые вопросы.",(result.failed_sources??[]).join(", ")].filter(Boolean).join(" ") : "");
      setError("");
    } catch (e) {
      if (id === seq.current) setError(e instanceof Error ? e.message : "Не удалось получить вопросы.");
    } finally {if (id === seq.current) setLoading(false);}
  }, [request]);
  React.useEffect(() => {
    const update = () => {if (!document.hidden) void refresh();};
    const select = () => {setSelected(currentQuestion());void refresh();};
    void refresh();
    const timer=window.setInterval(update,15_000);
    document.addEventListener("visibilitychange",update);
    window.addEventListener("popstate",select);
    return () => {++seq.current;window.clearInterval(timer);
      document.removeEventListener("visibilitychange",update);window.removeEventListener("popstate",select);};
  }, [refresh]);
  React.useEffect(()=>{if(selected) document.getElementById("question-"+selected)?.scrollIntoView({block:"center"});},[selected,loading]);
  return <div className="question-inbox">
    <HumanQuestionPush request={request} />
    <div className="question-inbox-head"><strong>{loading ? "Загрузка…" : error && !rows.length ? "Вопросы не загрузились" : `Ожидают решения: ${rows.length}`}</strong>
      <button type="button" className="quiet-button" onClick={()=>void refresh()}>Обновить</button></div>
    {error && <p role="alert">{["Не удалось обновить вопросы.",readProblem(error)].filter(Boolean).join(" ")}{rows.length>0 && " Ниже то, что пришло раньше."}</p>}
    {partial && <p role="status">{partial}</p>}
    {!loading && !error && !rows.length && !partial && <p>Нет ожидающих вопросов.</p>}
    {Object.entries(results).filter(([id])=>!rows.some(q=>q.id===id)).map(([id,r])=>
      <p role="status" key={id} className="question-result">{r.title ? `${r.title}: ` : ""}{r.text}</p>)}
    {!loading && !partial && !error && selected && !selected.startsWith("notice:") && !results[selected] && !rows.some(q=>q.id===selected) &&
      <p role="status">Уже отвечено или вопрос больше не ожидает решения. Остальные вопросы ниже.</p>}
    {[...rows].sort((a,b)=>Number(b.id===selected)-Number(a.id===selected)).map(q=>{
      const session=q.session;
      const web=claudeWebLink(q);
      const link=web ?? (session?.hostId && session.harness && session.nativeSessionId
        ? window.location.pathname+sessionAddress(session.harness+":"+session.nativeSessionId,session.hostId) : undefined);
      return <article className={`question-card${selected===q.id?" question-selected":""}`} id={"question-"+q.id} key={q.id}>
        <div className="question-source">{names[q.source]}{session ? ` · ${session.hostId}` : ""}</div>
        {q.title && <h3>{q.title}</h3>}
        {link && <a className="quiet-button" href={link}>Открыть исходную сессию</a>}
        {q.source==="chatgpt_dot" && q.url && <a className="quiet-button" href={q.url} target="_blank" rel="noreferrer">Ответить в Dot</a>}
        {web ? commonFields({...q,read_only:false}).map(f=><div key={f.id}><p>{f.question}</p>
          <ul>{f.options.map((o,i)=><li key={i}>{o.label}{o.description && ` — ${o.description}`}</li>)}</ul></div>)
          : <QuestionForm q={q} request={request} refresh={refresh} disabled={!!error}
            onResult={(id,text)=>setResults(old=>({...old,[id]:{title:q.title??"",text}}))}/>}
      </article>;
    })}
    <OwnerNoticesInbox request={request} />
  </div>;
}
