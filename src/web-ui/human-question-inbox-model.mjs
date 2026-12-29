const stable = id => typeof id === "string" && /^[A-Za-z0-9._:-]{1,256}$/.test(id);

export function pendingQuestions(rows) {
  if (!Array.isArray(rows)) return [];
  const count = new Map();
  for (const q of rows) if (q && stable(q.id)) count.set(q.id, (count.get(q.id) ?? 0) + 1);
  return rows.filter(q => q && stable(q.id) && count.get(q.id) === 1 &&
    q.status === "pending" && (q.source === "workflow" || q.source === "human_request") &&
    (q.kind === "user" || q.kind === "secret") && typeof q.read_only === "boolean");
}
export function questionText(q) {
  if (q.kind === "secret") return "Защищённый вопрос. Откройте исходную сессию.";
  return typeof q.question === "string" && q.question.trim() ? q.question : "Вопрос в исходной сессии.";
}
export function questionAnswer(q, text) {
  if (q.status !== "pending" || q.kind !== "user" || q.read_only || q.source !== "workflow" ||
      !stable(q.run_id) || !stable(q.question_id) || q.id !== `workflow:${q.run_id}:${q.question_id}` ||
      !text.trim() || text.length > 32_000) return null;
  return {run_id: q.run_id, question_id: q.question_id, text};
}
