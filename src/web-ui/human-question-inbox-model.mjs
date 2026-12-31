const stable = id => typeof id === "string" && /^[A-Za-z0-9._:-]{1,256}$/.test(id);
const sources = ["workflow","human_request","codex","claude","opencode","goal"];
const nonempty = (value, limit=512) => typeof value === "string" && value.trim() &&
  value.length <= limit && !/[\x00-\x1f\x7f]/.test(value);
const safeFieldId = id => nonempty(id,256) && !["__proto__","constructor","prototype"].includes(id);
export function claudeWebLink(q) {
  if (q.source === 'claude' && q.read_only === true && q.kind === 'user' &&
      typeof q.url === 'string' && /^https:\/\/claude\.ai\/code\/(cse_[a-zA-Z0-9]+|project\/chan_[a-zA-Z0-9]+\?thread=cmsg_[a-zA-Z0-9]+)$/.test(q.url) &&
      commonFields({...q,read_only:false}).length) return q.url;
}

// Rows as GET /api/human-questions projects them. Answerable sources need valid fields.
export function pendingQuestions(rows) {
  if (!Array.isArray(rows)) return [];
  const count = new Map();
  for (const q of rows) if (q && stable(q.id)) count.set(q.id, (count.get(q.id) ?? 0) + 1);
  return rows.filter(q => q && stable(q.id) && count.get(q.id) === 1 &&
    q.status === "pending" && ((sources.includes(q.source) &&
    (!["opencode","goal","claude"].includes(q.source) || commonFields(q).length>0)) || dotQuestion(q) || claudeWebLink(q)) &&
    (q.kind === "user" || q.kind === "secret") && typeof q.read_only === "boolean");
}
/** A Dot's own picker: read-only until pressing it is proven, answered on the Dot's page. */
function dotQuestion(q) {
  return q.source === "chatgpt_dot" && q.read_only === true && typeof q.url === "string" &&
    /^https:\/\/chatgpt\.com\/dots\/[0-9a-f-]{36,64}~[0-9a-f]{32}$/.test(q.url);
}
export function commonFields(q) {
  if (q.kind!=="user" || q.read_only || !Array.isArray(q.fields)) return [];
  const ids=new Set();
  for (const f of q.fields) {
    if (!f || !safeFieldId(f.id) || ids.has(f.id) || typeof f.question!=="string" ||
        typeof f.multi!=="boolean" || typeof f.allow_free_text!=="boolean" || !Array.isArray(f.options) ||
        f.options.some(o=>!o || typeof o.label!=="string" || !o.label.trim())) return [];
    ids.add(f.id);
  }
  return q.fields;
}
// The field one tap answers completely: a single single-choice field without conditions.
export function oneTapField(q) {
  const fields=commonFields(q);
  if (fields.length!==1) return null;
  const [f]=fields;
  return !f.multi && f.options.length>0 && !(Array.isArray(f.when) && f.when.length) ? f : null;
}
export function questionText(q) {
  if (q.kind === "secret") return "Защищённый вопрос. Откройте исходную сессию.";
  return typeof q.question === "string" && q.question.trim() ? q.question : "Вопрос в исходной сессии.";
}
/** The questions asked in one chat, by its machine, harness and id. */
export function questionsOfSession(rows, {hostId, harness, sessionId}) {
  return rows.filter(q => q.session?.hostId === hostId && q.session.harness === harness && q.session.nativeSessionId === sessionId);
}
/** What an answer came to. Only a confirmed end folds the card. */
export function outcome(status) {
  if (status === "answered") return {done: true, text: ""};
  if (status === "already_closed") return {done: true, text: "Уже отвечено"};
  return {done: false, text: "Ответ не подтвердился. Посмотрите чат: если ответа там нет, нажмите ещё раз."};
}
/** One row instead of an answered card: the question and the answer. */
export function folded(q, answers, result) {
  const title = commonFields(q)[0]?.question || q.title || questionText(q);
  return {title, text: result.text || Object.values(answers).flat().join(", ")};
}
const plain = {goal: "общие дела", workflow: "процессы", human_request: "запросы агентов", opencode: "OpenCode", codex: "Codex",
  claude: "Claude", "claude-web": "claude.ai", chatgpt_dot: "ChatGPT Dots"};
/** Sources that did not answer, in words and each once: never their internal ids. */
export function silentSources(failed) {
  const names = (Array.isArray(failed) ? failed : []).map(name => plain[String(name).split(":")[0]] ?? "другие");
  return [...new Set(names)].join(", ");
}

/** One turn per exact session for ordinary messages; native forms keep their own IDs. */
export function questionTurns(rows) {
  const turns = new Map();
  for (const q of rows) {
    const s = q.session;
    const chat = q.source === "human_request" && q.kind === "user" && q.read_only &&
      q.reply_in_chat === true && s?.hostId && s.harness && s.nativeSessionId &&
      typeof q.question === "string" && q.question.trim();
    const id = chat ? JSON.stringify([s.hostId, s.harness, s.nativeSessionId]) : q.id;
    if (!turns.has(id)) turns.set(id, {id, rows: [], ...(chat ? {session: s} : {})});
    turns.get(id).rows.push(q);
  }
  return [...turns.values()];
}

/** Only answered questions, in card order. Quote every line; preserve answer line breaks. */
export function ordinaryReply(rows, text) {
  const answered = rows.filter(q => text[q.id]?.trim());
  return {
    ids: answered.map(q => q.id),
    message: answered.map(q =>
      questionText(q).trim().split(/\r\n?|\n/).map(line => '> ' + line).join('\n') + '\n' + text[q.id].trim()
    ).join('\n\n'),
  };
}

export function nativeReply(fields, {choices, text}) {
  const values = (id, allow) => [...new Set([...(choices[id] ?? []), ...(allow && text[id]?.trim() ? [text[id].trim()] : [])])];
  const visible = fields.filter(f => !f.when || f.when.every(c => {
    const parent = fields.find(f => f.id === c.key);
    return (!!parent && values(c.key, parent.allow_free_text).includes(c.value)) === (c.op === "eq");
  }));
  const answers = Object.fromEntries(visible.map(f => [f.id, values(f.id, f.allow_free_text)]).filter(([,v]) => v.length));
  return {visible, answers, missing: visible.filter(f => !Object.hasOwn(answers, f.id))};
}

/** An unbound or missing receipt is never permission to send again. */
export function messageReceipt(reply, id) {
  if (reply?.inputId !== id) return "unknown";
  if (reply.admitted === true) return "sent";
  if (reply.error === "delivery rejected") return "failed";
  return reply.pending === true || reply.ok === true ? "pending" : "unknown";
}
