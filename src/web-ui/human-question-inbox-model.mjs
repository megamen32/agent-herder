const stable = id => typeof id === "string" && /^[A-Za-z0-9._:-]{1,256}$/.test(id);

export function pendingQuestions(rows) {
  if (!Array.isArray(rows)) return [];
  const count = new Map();
  for (const q of rows) if (q && stable(q.id)) count.set(q.id, (count.get(q.id) ?? 0) + 1);
  return rows.filter(q => q && stable(q.id) && count.get(q.id) === 1 &&
    q.status === "pending" && (q.source === "workflow" || q.source === "human_request" || q.source === "codex") &&
    (q.kind === "user" || q.kind === "secret") && typeof q.read_only === "boolean");
}
export function questionText(q) {
  if (q.kind === "secret") return "Защищённый вопрос. Откройте исходную сессию.";
  return typeof q.question === "string" && q.question.trim() ? q.question : "Вопрос в исходной сессии.";
}
export function questionAnswer(q, text) {
  if (q.status !== "pending" || q.kind !== "user" || q.read_only || q.source !== "workflow" ||
      !stable(q.run_id) || !stable(q.question_id) || q.id !== `workflow:${q.run_id}:${q.question_id}` ||
      !text.trim() || new TextEncoder().encode(text).length > 4096) return null;
  return {run_id: q.run_id, question_id: q.question_id, text};
}

const nonempty = (value, limit=512) => typeof value === "string" && value.trim() &&
  value.length <= limit && !/[\x00-\x1f\x7f]/.test(value);
const safeFieldId = id => nonempty(id,256) && !["__proto__","constructor","prototype"].includes(id);
export function codexFields(q) {
  if (q.source !== "codex" || q.kind !== "user" || q.status !== "pending" ||
      !Array.isArray(q.fields) || q.fields.length === 0 || q.fields.length > 64) return [];
  const seen=new Set();
  for (const field of q.fields) {
    if (!field || !safeFieldId(field.id) || seen.has(field.id) ||
        typeof field.question !== "string" || !field.question.trim() ||
        !Array.isArray(field.options) || field.options.some(option=>typeof option!=="string"||!option.trim()) ||
        typeof field.allow_free_text !== "boolean" || (!field.options.length && !field.allow_free_text)) return [];
    seen.add(field.id);
  }
  return q.fields;
}
export function codexQuestionAnswer(q, answers) {
  if (q.read_only || !stable(q.id) || !q.id.startsWith("codex:") ||
      !q.session || q.session.harness !== "codex" || !nonempty(q.session.hostId) ||
      !nonempty(q.session.nativeSessionId) || !answers || typeof answers !== "object" || Array.isArray(answers)) return null;
  const fields=codexFields(q);
  if (!fields.length || Object.keys(answers).length!==fields.length) return null;
  for (const field of fields) {
    if (!Object.hasOwn(answers,field.id)) return null;
    const value=answers[field.id];
    if (typeof value !== "string" || !value.trim() || new TextEncoder().encode(value).length>4096 ||
        (!field.allow_free_text && !field.options.includes(value))) return null;
  }
  return {id:q.id,session:{hostId:q.session.hostId,harness:"codex",nativeSessionId:q.session.nativeSessionId},
    answers:Object.fromEntries(fields.map(field=>[field.id,answers[field.id]]))};
}
export function codexResolution(result) {
  return result?.ok===true && result.status==="resolved" ? "resolved" : "unconfirmed";
}
