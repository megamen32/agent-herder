const stable = id => typeof id === "string" && /^[A-Za-z0-9._:-]{1,256}$/.test(id);
export function claudeWebLink(q) {
  if (q.source === 'claude' && q.read_only === true && q.kind === 'user' &&
      typeof q.url === 'string' && /^https:\/\/claude\.ai\/code\/(cse_[a-zA-Z0-9]+|project\/chan_[a-zA-Z0-9]+\?thread=cmsg_[a-zA-Z0-9]+)$/.test(q.url) &&
      commonFields({...q,read_only:false}).length) return q.url;
}

export function pendingQuestions(rows) {
  if (!Array.isArray(rows)) return [];
  const count = new Map();
  for (const q of rows) if (q && stable(q.id)) count.set(q.id, (count.get(q.id) ?? 0) + 1);
  return rows.filter(q => q && stable(q.id) && count.get(q.id) === 1 &&
    q.status === "pending" && (q.source === "workflow" || q.source === "human_request" || q.source === "codex" || (q.source === "claude" && claudeFields(q).length>0) ||
      claudeWebLink(q) || (["opencode","goal","claude"].includes(q.source) && commonFields(q).length>0)) &&
    (q.kind === "user" || q.kind === "secret") && typeof q.read_only === "boolean");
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

export function claudeFields(q) {
  if (!q || q.source !== "claude" || q.kind !== "user" || q.status !== "pending" || q.read_only !== false ||
      typeof q.id!=="string" || !/^claude:[a-f0-9]{64}$/.test(q.id) || !q.session || q.session.harness !== "claude" ||
      !nonempty(q.session.hostId) || !nonempty(q.session.nativeSessionId) ||
      !Array.isArray(q.fields) || !q.fields.length || q.fields.length>32) return [];
  const seen=new Set();
  for (const f of q.fields) {
    if (!f || !safeFieldId(f.id) || seen.has(f.id) || typeof f.question!=="string" || !f.question.trim() ||
        new TextEncoder().encode(f.question).length>16384 || f.allow_free_text!==false || typeof f.multi_select!=="boolean" ||
        !Array.isArray(f.options) || !f.options.length || f.options.length>64 ||
        f.options.some(o=>!nonempty(o,4096)||new TextEncoder().encode(o).length>4096) ||
        new Set(f.options).size!==f.options.length) return [];
    seen.add(f.id);
  }
  return q.fields;
}
export function claudeSelection(field, current, option, checked) {
  if (!field.options.includes(option) || typeof checked!=="boolean") return current;
  if (!field.multi_select) return checked?[option]:[];
  const previous=Array.isArray(current)?current:[];
  // Retain order of current native options, not DOM event order.
  return field.options.filter(o=>o===option?checked:previous.includes(o));
}
export function claudeQuestionAnswer(q, answers) {
  const fields=claudeFields(q);
  if (!fields.length || !answers || typeof answers!=="object" || Array.isArray(answers) ||
      Object.keys(answers).length!==fields.length) return null;
  for (const f of fields) {
    if (!Object.hasOwn(answers,f.id)) return null;
    const values=answers[f.id];
    if (!Array.isArray(values)||!values.length||(!f.multi_select&&values.length!==1)||
        new Set(values).size!==values.length||values.some(v=>!f.options.includes(v))) return null;
  }
  return {id:q.id,session:{hostId:q.session.hostId,harness:"claude",nativeSessionId:q.session.nativeSessionId},
    answers:Object.fromEntries(fields.map(f=>[f.id,f.options.filter(o=>answers[f.id].includes(o))]))};
}
export function claudeResolution(result) {
  return result?.ok===true && result.status==="resolved" ? "resolved" : "unconfirmed";
}
