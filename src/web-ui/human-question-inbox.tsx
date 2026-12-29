import * as React from "react";
import { HumanQuestionPush } from "./human-question-push.js";
import { pendingQuestions, questionAnswer, questionText, type HumanQuestion } from "./human-question-inbox-model.mjs";
import { sessionAddress } from "./session-sidebar.js";
import "./human-question-inbox.css";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type Inbox = {questions: unknown; partial?: boolean};
const currentQuestion = () => new URLSearchParams(window.location.search).get("question");

export function HumanQuestionInbox({request}: {request: Request}) {
  const [rows,setRows] = React.useState<HumanQuestion[]>([]);
  const [partial,setPartial] = React.useState(false);
  const [loading,setLoading] = React.useState(true);
  const [error,setError] = React.useState("");
  const [answers,setAnswers] = React.useState<Record<string,string>>({});
  const [feedback,setFeedback] = React.useState<Record<string,string>>({});
  const [sending,setSending] = React.useState<Record<string,boolean>>({});
  const [selected,setSelected] = React.useState(currentQuestion);
  const inFlight = React.useRef(new Set<string>());
  const alive = React.useRef(true);
  const seq = React.useRef(0);
  const refresh = React.useCallback(async () => {
    const id = ++seq.current;
    try {
      const result = await request<Inbox>("/api/human-questions", {cache:"no-store"});
      if (!alive.current || id !== seq.current) return;
      if (!Array.isArray(result.questions)) throw Error("Сервер не вернул список вопросов.");
      const clean = pendingQuestions(result.questions);
      setRows(clean);setPartial(result.partial === true || clean.length !== result.questions.length);
      setError("");
    } catch (e) {
      if (alive.current && id === seq.current) setError(e instanceof Error ? e.message : "Не удалось получить вопросы.");
    } finally {if (alive.current && id === seq.current) setLoading(false);}
  }, [request]);
  React.useEffect(() => {
    alive.current = true;
    const update = () => {if (!document.hidden) void refresh();};
    const select = () => setSelected(currentQuestion());
    void refresh();
    const timer=window.setInterval(update,15_000);
    document.addEventListener("visibilitychange",update);
    window.addEventListener("popstate",select);
    return () => {alive.current=false;++seq.current;window.clearInterval(timer);
      document.removeEventListener("visibilitychange",update);window.removeEventListener("popstate",select);};
  },[refresh]);
  React.useEffect(() => {
    if (selected) document.getElementById("question-"+selected)?.scrollIntoView({block:"start"});
  },[selected,rows]);
  const answer = async (q:HumanQuestion) => {
    const payload = questionAnswer(q, answers[q.id] ?? "");
    if (!payload || inFlight.current.has(q.id) || error) return;
    inFlight.current.add(q.id);setSending(old=>({...old,[q.id]:true}));
    try {
      const result = await request<{ok?:boolean}>("/api/human-questions/answer",{method:"POST",body:JSON.stringify(payload)});
      if (result.ok !== true) throw Error("Ответ не подтверждён сервером.");
      if (alive.current) setFeedback(old=>({...old,[q.id]:"Ответ принят сервером. Проверяем состояние вопроса."}));
    } catch {
      if (alive.current) setFeedback(old=>({...old,[q.id]:"Не удалось подтвердить ответ. Обновите список перед повтором."}));
    } finally {
      if (alive.current) {await refresh();setSending(old=>({...old,[q.id]:false}));}
      inFlight.current.delete(q.id);
    }
  };
  return <div className="question-inbox">
    <HumanQuestionPush request={request} />
    <div className="question-inbox-head"><strong>{loading ? "Загрузка…" : `Ожидают решения: ${rows.length}`}</strong>
      <button type="button" className="quiet-button" onClick={()=>void refresh()}>Обновить</button></div>
    {error && <p role="alert">Список не подтверждён: {error}. Показанные вопросы могут быть устаревшими.</p>}
    {partial && <p role="status">Не все источники сейчас ответили. Показаны подтверждённые вопросы.</p>}
    {!loading && !error && !rows.length && !partial && <p>Нет ожидающих вопросов.</p>}
    {!loading && selected && !rows.some(q=>q.id===selected) &&
      <p role="status">Вопрос из уведомления сейчас не найден. Возможно, на него уже ответили или источник недоступен.</p>}
    {rows.map(q=>{
      const session=q.session;
      const link=session && typeof session.hostId==="string" && typeof session.harness==="string" &&
        typeof session.nativeSessionId==="string" && session.hostId && session.harness && session.nativeSessionId
        ? window.location.pathname+sessionAddress(session.harness+":"+session.nativeSessionId,session.hostId) : undefined;
      const allowed=questionAnswer(q,"проверка")!==null;
      return <article className={`question-card${selected===q.id?" question-selected":""}`} id={"question-"+q.id} key={q.id}>
        <div className="question-source">{q.source==="workflow"?"Процесс":"Запрос агента"}{session ? ` · ${session.harness} · ${session.hostId}` : ""}</div>
        <p className="question-text">{questionText(q)}</p>
        {link && <a className="quiet-button" href={link}>Открыть исходную сессию</a>}
        {allowed ? <form onSubmit={event=>{event.preventDefault();void answer(q);}}>
          {Array.isArray(q.options) && <div className="question-options">{q.options.filter(option=>typeof option==="string"&&option.trim()).map((option,index)=>
            <button type="button" className="quiet-button" key={index} disabled={sending[q.id]||!!error}
              onClick={()=>setAnswers(old=>({...old,[q.id]:option}))}>{option}</button>)}</div>}
          <label>Ваш ответ<textarea value={answers[q.id]??""} maxLength={32000} disabled={sending[q.id]||!!error}
            onChange={event=>setAnswers(old=>({...old,[q.id]:event.target.value}))}/></label>
          <button type="submit" className="quiet-button" disabled={!questionAnswer(q,answers[q.id]??"")||sending[q.id]||!!error}>
            {sending[q.id]?"Отправляем…":"Ответить"}</button>
        </form> : <p>Ответьте через исходную сессию. Этот тип запроса здесь не отправляется.</p>}
        {feedback[q.id] && <p role="status">{feedback[q.id]}</p>}
      </article>;
    })}
  </div>;
}
