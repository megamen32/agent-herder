import * as React from "react";
import {newInputId} from "./composer-delivery.js";
import {messageReceipt, ordinaryReply, type QuestionTurn} from "./human-question-inbox-model.mjs";
import type {Request} from "./human-question-card.js";

// The same draft is used in chat and in the inbox. Keep in-memory drafts if this
// browser disallows storage, without misreporting that they will survive reload.
const memory = new Map<string, unknown>();
export function useQuestionDraft<T>(id: string, initial: T) {
  const key = "agent-herder.question-turn.v1:" + id;
  const read = () => {
    try {
      const raw = localStorage.getItem(key);
      if (raw !== null) return JSON.parse(raw) as T;
    } catch { /* use the current browser tab's draft */ }
    return (memory.get(key) as T | undefined) ?? initial;
  };
  const [value, setValue] = React.useState(read);
  const [storageFailed, setStorageFailed] = React.useState(false);
  const save = (next: T) => {
    setValue(next);
    memory.set(key, next);
    try { localStorage.setItem(key, JSON.stringify(next)); }
    catch {
      setStorageFailed(true);
      try { localStorage.removeItem(key); } catch { /* unavailable */ }
    }
  };
  React.useEffect(() => {
    const changed = (event: StorageEvent) => { if (event.key === key) setValue(read()); };
    window.addEventListener("storage", changed);
    return () => window.removeEventListener("storage", changed);
  }, [key]);
  return {value, save, read, storageFailed};
}

type Attempt = {id:string; ids:string[]};
type OrdinaryDraft = {text:Record<string,string>; sent:string[]; attempt?:Attempt; failed?:boolean};
const empty: OrdinaryDraft = {text:{}, sent:[]};

export function useOrdinaryReply(turn: QuestionTurn, request: Request) {
  const {value, save, read, storageFailed} = useQuestionDraft(turn.id, empty);
  const [sending, setSending] = React.useState(false);
  const [checking, setChecking] = React.useState(false);
  const busy = React.useRef(false);
  const {harness, nativeSessionId, hostId} = turn.session!;
  const path = `/api/sessions/${encodeURIComponent(harness)}/${encodeURIComponent(nativeSessionId)}`;
  const settle = (attempt: Attempt, reply: unknown) => {
    const latest = read();
    if (latest.attempt?.id !== attempt.id) return;
    const receipt = messageReceipt(reply, attempt.id);
    if (receipt === "sent") {
      const ids = new Set(attempt.ids);
      save({
        text: Object.fromEntries(Object.entries(latest.text).filter(([id]) => !ids.has(id))),
        sent: [...latest.sent, ...ids],
      });
    } else if (receipt === "failed") {
      save({...latest, attempt: undefined, failed: true});
    }
  };
  const check = async () => {
    const attempt = read().attempt;
    if (!attempt || busy.current) return;
    busy.current = true;
    setChecking(true);
    try {
      const query = new URLSearchParams({hostId, inputId:attempt.id});
      settle(attempt, await request(path + "/message-status?" + query, {
        cache: "no-store", signal: AbortSignal.timeout(20_000)
      }));
    } catch { /* still unconfirmed; never issue another write */ }
    finally { busy.current = false; setChecking(false); }
  };
  const send = async () => {
    const latest = read();
    if (busy.current || latest.attempt) return;
    const {ids, message} = ordinaryReply(turn.rows.filter(q => !latest.sent.includes(q.id)), latest.text);
    if (!ids.length) return;
    busy.current = true;
    const attempt = {id:newInputId(), ids};
    save({...latest, attempt, failed:false});
    setSending(true);
    try {
      settle(attempt, await request(path + "/message", {method:"POST",
        body:JSON.stringify({inputId:attempt.id, message, hostId, humanRequested:true, mode:"queue"}),
        signal: AbortSignal.timeout(35_000),
      }));
    } catch { /* the request may have made it; check the same input ID */ }
    finally { busy.current = false; setSending(false); }
  };
  React.useEffect(() => {
    if (!value.attempt || sending) return;
    const update = () => { if (!document.hidden) void check(); };
    update();
    const timer = window.setInterval(update, 15_000);
    document.addEventListener("visibilitychange",update);
    return () => { window.clearInterval(timer); document.removeEventListener("visibilitychange",update); };
  }, [value.attempt?.id, sending, path, hostId, request]);
  return {
    value, sending, checking, storageFailed, send, check,
    write: (id:string, text:string) => {
      const latest = read();
      if (!latest.attempt) save({...latest, text:{...latest.text, [id]:text}});
    }
  };
}
