import * as React from "react";
import { HumanQuestionPush } from "./human-question-push.js";
import { claudeFields, claudeSelection, claudeQuestionAnswer, claudeResolution, codexFields, codexQuestionAnswer, codexResolution, pendingQuestions, questionAnswer, questionText, type HumanQuestion } from "./human-question-inbox-model.mjs";
import { sessionAddress } from "./session-sidebar.js";
import "./human-question-inbox.css";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type Inbox = {questions: unknown; partial?: boolean};
const currentQuestion = () => new URLSearchParams(window.location.search).get("question");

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
  const [partial,setPartial] = React.useState(false);
  const [loading,setLoading] = React.useState(true);
  const [error,setError] = React.useState("");
  const [answers,setAnswers] = React.useState<Record<string,string>>({});
  const [claudeAnswers,setClaudeAnswers] = React.useState<Record<string,Record<string,string[]>>>({});
  const [nativeAnswers,setNativeAnswers] = React.useState<Record<string,Record<string,string>>>({});
  const [uncertain,setUncertain] = React.useState<Record<string,boolean>>({});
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
    const select = () => {setSelected(currentQuestion());void refresh();};
    void refresh();
    const timer=window.setInterval(update,15_000);
    document.addEventListener("visibilitychange",update);
    window.addEventListener("popstate",select);
    return () => {alive.current=false;++seq.current;window.clearInterval(timer);
      document.removeEventListener("visibilitychange",update);window.removeEventListener("popstate",select);
    };
  },[refresh]);
  React.useEffect(() => {
    if (selected) document.getElementById("question-"+selected)?.scrollIntoView({block:"start"});
  },[selected,rows]);
  const answer = async (q:HumanQuestion,text=answers[q.id]??"") => {
    const payload = questionAnswer(q, text);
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
  const answerCodex = async (q:HumanQuestion,values=nativeAnswers[q.id]??{}) => {
    const payload=codexQuestionAnswer(q,values);
    if (!payload || inFlight.current.has(q.id) || error || uncertain[q.id]) return;
    inFlight.current.add(q.id);setSending(old=>({...old,[q.id]:true}));
    try {
      const result=await request("/api/human-questions/codex-answer",{method:"POST",body:JSON.stringify(payload)});
      if (alive.current) {
        const resolved=codexResolution(result)==="resolved";
        if (!resolved) setUncertain(old=>({...old,[q.id]:true}));
        setFeedback(old=>({...old,[q.id]:resolved
          ? "Codex подтвердил закрытие формы."
          : "Ответ отправлен, но Codex не подтвердил закрытие формы. Не повторяйте ответ; откройте исходную сессию."}));
      }
    } catch {
      if (alive.current) {
        setUncertain(old=>({...old,[q.id]:true}));
        setFeedback(old=>({...old,[q.id]:"Результат не подтверждён. Не повторяйте ответ; откройте исходную сессию."}));
      }
    } finally {
      if (alive.current) {await refresh();setSending(old=>({...old,[q.id]:false}));}
      inFlight.current.delete(q.id);
    }
  };
  const answerClaude = async (q:HumanQuestion) => {
    const payload=claudeQuestionAnswer(q,claudeAnswers[q.id]??{});
    if (!payload || inFlight.current.has(q.id) || error || uncertain[q.id]) return;
    inFlight.current.add(q.id);setSending(old=>({...old,[q.id]:true}));
    try {
      const result=await request("/api/human-questions/claude-answer",{method:"POST",body:JSON.stringify(payload)});
      if (alive.current) {
        const resolved=claudeResolution(result)==="resolved";
        // Never submit the same native card again, including if a stale
        // poll still shows it after the provider's confirmed receipt.
        setUncertain(old=>({...old,[q.id]:true}));
        setFeedback(old=>({...old,[q.id]:resolved
          ? "Claude подтвердил закрытие вопроса."
          : "Ответ отправлен, но Claude ещё не подтвердил его. Проверьте исходную сессию."}));
      }
    } catch {
      if (alive.current) {
        setUncertain(old=>({...old,[q.id]:true}));
        setFeedback(old=>({...old,[q.id]:"Ответ не подтверждён. Проверьте исходную сессию; повторная отправка отключена."}));
      }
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
    {!loading && !partial && !error && selected && !rows.some(q=>q.id===selected) &&
      <p role="status">Уже отвечено или вопрос больше не ожидает решения. Остальные вопросы ниже.</p>}
    {[...rows].sort((a,b)=>Number(b.id===selected)-Number(a.id===selected)).map(q=>{
      const session=q.session;
      const link=session && typeof session.hostId==="string" && typeof session.harness==="string" &&
        typeof session.nativeSessionId==="string" && session.hostId && session.harness && session.nativeSessionId
        ? window.location.pathname+sessionAddress(session.harness+":"+session.nativeSessionId,session.hostId) : undefined;
      const allowed=questionAnswer(q,"проверка")!==null;
      const fields=codexFields(q);
      const claude=claudeFields(q);
      const nativeAllowed=fields.length>0&&!q.read_only;
      const nativeDisabled=!!sending[q.id]||!!error||!!uncertain[q.id];
      return <article className={`question-card${selected===q.id?" question-selected":""}`} id={"question-"+q.id} key={q.id}>
        <div className="question-source">{q.source==="workflow"?"Процесс":q.source==="codex"?"Codex":q.source==="claude"?"Claude":"Запрос агента"}{session ? ` · ${session.harness} · ${session.hostId}` : ""}</div>
        {!fields.length && <p className="question-text">{questionText(q)}</p>}
        {link && <a className="quiet-button" href={link}>Открыть исходную сессию</a>}
        {allowed ? <form onSubmit={event=>{event.preventDefault();void answer(q);}}>
          {Array.isArray(q.options) && <div className="question-options">{q.options.filter(option=>typeof option==="string"&&option.trim()).map((option,index)=>
            <button type="button" className="quiet-button" key={index} disabled={sending[q.id]||!!error}
              onClick={()=>void answer(q,option)}>{option}</button>)}</div>}
          <label>Ваш ответ<textarea value={answers[q.id]??""} maxLength={4096} disabled={sending[q.id]||!!error}
            onChange={event=>setAnswers(old=>({...old,[q.id]:event.target.value}))}/></label>
          <button type="submit" className="quiet-button" disabled={!questionAnswer(q,answers[q.id]??"")||sending[q.id]||!!error}>
            {sending[q.id]?"Отправляем…":"Ответить"}</button>
        </form> : nativeAllowed ? <form onSubmit={event=>{event.preventDefault();void answerCodex(q);}}>
          {fields.map(field=>{
            const value=nativeAnswers[q.id]?.[field.id]??"";
            const change=(next:string)=>setNativeAnswers(old=>({...old,[q.id]:{...old[q.id],[field.id]:next}}));
            return <fieldset className="question-field" key={field.id} disabled={nativeDisabled}>
              <legend>{field.question}</legend>
              {field.options.length>0 && <div className="question-options">{field.options.map((option,index)=>
                <button type="button" className="quiet-button" key={index} aria-pressed={option===value}
                  onClick={()=>fields.length===1?void answerCodex(q,{[field.id]:option}):change(option)}>{option}</button>)}</div>}
              {field.allow_free_text && <label>Свой ответ<textarea value={value} maxLength={4096}
                onChange={event=>change(event.target.value)} /></label>}
            </fieldset>;
          })}
          <button type="submit" className="quiet-button" disabled={nativeDisabled||!codexQuestionAnswer(q,nativeAnswers[q.id]??{})}>
            {sending[q.id]?"Отправляем…":"Ответить в Codex"}</button>
        </form> : claude.length>0 ? <form onSubmit={event=>{event.preventDefault();void answerClaude(q);}}>
          {claude.map(field=>{
            const values=claudeAnswers[q.id]?.[field.id]??[];
            return <fieldset key={field.id} className="question-field" disabled={nativeDisabled}>
              <legend>{field.question}</legend>
              {field.options.map((option,index)=><label className="claude-choice" key={index}>
                <input type={field.multi_select?"checkbox":"radio"} name={q.id+":"+field.id}
                  checked={values.includes(option)} disabled={nativeDisabled}
                  onChange={event=>{
                    const checked=event.target.checked;
                    setClaudeAnswers(old=>({...old,[q.id]:{...old[q.id],
                      [field.id]:claudeSelection(field,old[q.id]?.[field.id]??[],option,checked)}}));
                  }}/>
                {option}
              </label>)}
            </fieldset>;
          })}
          <button type="submit" className="quiet-button" disabled={nativeDisabled||!claudeQuestionAnswer(q,claudeAnswers[q.id]??{})}>
            {sending[q.id]?"Отправляем…":"Ответить в Claude"}</button>
        </form> : <p>Ответьте через исходную сессию. Этот тип запроса здесь не отправляется.</p>}
        {feedback[q.id] && <p role="status">{feedback[q.id]}</p>}
      </article>;
    })}
  </div>;
}
