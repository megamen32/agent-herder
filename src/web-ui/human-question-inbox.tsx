import * as React from "react";
import { HumanQuestionPush } from "./human-question-push.js";
import { OwnerNoticesInbox } from "./owner-notices-inbox.js";
import { claudeWebLink, pendingQuestions, questionTurns, silentSources, type HumanQuestion } from "./human-question-inbox-model.mjs";
import { AnsweredRow, QuestionCard, readInbox, usePolled, type Answered, type Request } from "./human-question-card.js";
import { readProblem } from "./codex-navigation.js";
import { SessionLink } from "./session-link.js";
import { sessionAddress } from "./session-sidebar.js";
import "./human-question-inbox.css";

const currentQuestion = () => new URLSearchParams(window.location.search).get("question");
const names = {goal:"Общее дело",workflow:"Процесс",human_request:"Запрос агента",opencode:"OpenCode",codex:"Codex",claude:"Claude",chatgpt_dot:"ChatGPT Dot"};

// The cabinet imports this module even while the composer is active.
navigator.serviceWorker?.addEventListener('message',event=>{
  if(event.data?.type!=='herder-open-question'||typeof event.data.id!=='string')return;
  const url=new URL("/questions",location.origin);
  url.searchParams.set('question',event.data.id);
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
  const [results,setResults] = React.useState<Record<string,Answered>>({});
  const seq = React.useRef(0);
  const refresh = React.useCallback(async () => {
    const id = ++seq.current;
    try {
      await readInbox(request, result => {
        if (id !== seq.current) return;
        if (!Array.isArray(result.questions)) throw Error("Сервер не вернул список вопросов.");
        const clean = pendingQuestions(result.questions);
        const silent = silentSources(result.failed_sources);
        setRows(clean);
        setPartial(silent ? `Пока не ответили: ${silent}. Их вопросы показаны по последнему ответу.`
          : clean.length !== result.questions.length ? "Часть вопросов пришла в непонятном виде и не показана." : "");
        setError("");
      });
    } catch (e) {
      if (id === seq.current) setError(e instanceof Error ? e.message : "Не удалось получить вопросы.");
    } finally {if (id === seq.current) setLoading(false);}
  }, [request]);
  usePolled(refresh, 15_000);
  React.useEffect(() => {
    const select = () => {setSelected(currentQuestion());void refresh();};
    window.addEventListener("popstate",select);
    return () => {++seq.current;window.removeEventListener("popstate",select);};
  }, [refresh]);
  const open = rows.filter(q=>!results[q.id]);
  React.useEffect(()=>{if(selected) document.getElementById("question-"+selected)?.scrollIntoView({block:"center"});},[selected,loading]);
  return <div className="question-inbox">
    <HumanQuestionPush request={request} />
    <div className="question-inbox-head"><strong>{loading ? "Загрузка…" : error && !open.length ? "Вопросы не загрузились" : `Ожидают решения: ${open.length}`}</strong>
      <button type="button" className="quiet-button" onClick={()=>void refresh()}>Обновить</button></div>
    {error && <p role="alert">{["Не удалось обновить вопросы.",readProblem(error)].filter(Boolean).join(" ")}{open.length>0 && " Ниже то, что пришло раньше."}</p>}
    {partial && <p role="status">{partial}</p>}
    {!loading && !error && !open.length && !partial && <p>Нет ожидающих вопросов.</p>}
    {Object.entries(results).map(([id,row])=><AnsweredRow key={id} {...row}/>)}
    {!loading && !partial && !error && selected && !selected.startsWith("notice:") && !results[selected] && !open.some(q=>q.id===selected) &&
      <p role="status">Уже отвечено или вопрос больше не ожидает решения. Остальные вопросы ниже.</p>}
    {questionTurns(open).sort((a,b)=>Number(b.rows.some(q=>q.id===selected))-Number(a.rows.some(q=>q.id===selected))).map(turn=>{
      const q=turn.rows.find(q=>q.id===selected) ?? turn.rows[0];
      const session=q.session;
      const web=claudeWebLink(q);
      const link=web ?? (session?.hostId && session.harness && session.nativeSessionId
        ? "/"+sessionAddress(session.harness+":"+session.nativeSessionId,session.hostId) : undefined);
      return <article className={`question-card${selected===q.id?" question-selected":""}`} id={"question-"+q.id} key={turn.id}>
        <div className="question-source">{names[q.source]}{session ? ` · ${session.hostId}` : ""}</div>
        {q.title && <h3>{q.title}</h3>}
        {link && !web && !q.sessionLink && <a className="quiet-button" href={link}>Открыть чат</a>}
        <SessionLink link={q.sessionLink}/>
        {q.source==="chatgpt_dot" && q.url && <a className="quiet-button" href={q.url} target="_blank" rel="noreferrer">Ответить в Dot</a>}
        <QuestionCard turn={turn} request={request} disabled={!!error} refresh={refresh}
          onAnswered={(id,row)=>{setResults(old=>({...old,[id]:row}));void refresh();}}/>
      </article>;
    })}
    <OwnerNoticesInbox request={request} />
  </div>;
}
