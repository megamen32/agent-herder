import { containsPath, maxDecisions, updateDraft, type Action, type Decision, type Measurement } from "./review-model.js";

export type CopyPlan = { keep: string; remove: string[] };
export type Draft = { decisions: Decision[]; copyPlans: CopyPlan[]; measurements: ReadonlyMap<string, Measurement> };
export const emptyDraft: Draft = { decisions: [], copyPlans: [], measurements: new Map() };

export function markDecision(draft: Draft, path: string, action?: Action, measured?: Measurement): Draft {
  if (blockedByCopies(draft, path, action)) return draft;
  const decisions = updateDraft(draft.decisions, path, action);
  if (decisions === draft.decisions) return draft;
  const measurements = new Map(draft.measurements);
  if (!action) measurements.delete(path);
  else if (measured && Number.isFinite(measured.gib) && measured.gib >= 0) measurements.set(path, measured);
  return { ...draft, decisions, measurements };
}

function pathsOf(plan: CopyPlan) {
  return [plan.keep, ...plan.remove];
}

export function reservedByCopies(draft: Draft, path: string) {
  return draft.copyPlans.some(plan => pathsOf(plan).includes(path));
}

export function blockedByCopies(draft: Draft, path: string, action?: Action) {
  return reservedByCopies(draft, path)
    || ((action === "remove" || action === "move")
      && draft.copyPlans.some(plan => pathsOf(plan).some(member => containsPath(path, member))));
}

export function copyPlanProblem(draft: Draft, plan: CopyPlan) {
  const paths = pathsOf(plan);
  if (!plan.keep || !plan.remove.length || new Set(paths).size !== paths.length) return "Выберите файл, который нужно оставить.";
  if (draft.decisions.some(({ path, action }) =>
    paths.includes(path) || (action !== "keep" && paths.some(member => containsPath(path, member))))) {
    return "Сначала отмените уже поставленные отметки для этих файлов или их папок.";
  }
  if (draft.decisions.length + paths.length > maxDecisions) return "Столько отметок не поместится в один набор.";
}

export function addCopyPlan(draft: Draft, plan: CopyPlan): Draft {
  if (copyPlanProblem(draft, plan)) return draft;
  return {
    ...draft,
    decisions: [...draft.decisions, { path: plan.keep, action: "keep" },
      ...plan.remove.map(path => ({ path, action: "remove" as const }))],
    copyPlans: [...draft.copyPlans, plan],
  };
}

export function undoCopyPlan(draft: Draft, keep: string): Draft {
  const plan = draft.copyPlans.find(plan => plan.keep === keep);
  if (!plan) return draft;
  const paths = new Set(pathsOf(plan));
  return {
    ...draft,
    decisions: draft.decisions.filter(decision => !paths.has(decision.path)),
    copyPlans: draft.copyPlans.filter(item => item !== plan),
  };
}
