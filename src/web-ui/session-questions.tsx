import * as React from "react";
import { pendingQuestions, questionsOfSession, questionTurns, type HumanQuestion } from "./human-question-inbox-model.mjs";
import { AnsweredRow, QuestionCard, readInbox, usePolled, type Answered, type Request } from "./human-question-card.js";
import { createApi } from "./codex-navigation.js";
import "./human-question-inbox.css";

const api = createApi();
type Target = {hostId: string; harness: string; sessionId: string};

/** The questions this chat asks its owner, right above the message box. */
export function SessionQuestions({target, request = api}: {target: Target; request?: Request}) {
  const [rows, setRows] = React.useState<HumanQuestion[]>([]);
  const [answered, setAnswered] = React.useState<Record<string, Answered>>({});
  const [at, setAt] = React.useState(0);
  const {hostId, harness, sessionId} = target;
  const seq = React.useRef(0);
  const read = React.useCallback(async () => {
    const mine = ++seq.current;
    // The chat works without them: a failed read leaves what is shown.
    await readInbox(request, inbox => {
      if (mine === seq.current) setRows(questionsOfSession(pendingQuestions(inbox.questions), {hostId, harness, sessionId}));
    }).catch(() => undefined);
  }, [request, hostId, harness, sessionId]);
  usePolled(read, 15_000);
  const open = questionTurns(rows.filter(q => !answered[q.id]));
  const index = Math.min(at, open.length - 1);
  const turn = open[index];
  const last = Object.values(answered).at(-1);
  if (!turn) return last ? <section className="session-question" aria-label="Вопрос агента"><AnsweredRow {...last}/></section> : null;
  return <section className="session-question" aria-label="Вопрос агента">
    <div className="session-question-head"><strong>{open.length > 1 ? `Карточка ${index + 1} из ${open.length}` : "Агент спрашивает"}</strong>
      {open.length > 1 && <span><button type="button" className="quiet-button" aria-label="Предыдущая карточка" disabled={index === 0} onClick={() => setAt(index - 1)}>←</button>
        <button type="button" className="quiet-button" aria-label="Следующая карточка" disabled={index === open.length - 1} onClick={() => setAt(index + 1)}>→</button></span>}
    </div>
    <QuestionCard key={turn.id} turn={turn} request={request} disabled={false} refresh={read}
      onAnswered={(id,row) => { setAnswered(old => ({...old, [id]:row})); void read(); }}/>
  </section>;
}
