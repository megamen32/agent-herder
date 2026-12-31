import { maxDecisions, type Action, type Decision } from "./review-model.js";

export type CopyPlan = { keep: string; remove: string[] };
export type Draft = { decisions: Decision[]; copyPlans: CopyPlan[] };
export const emptyDraft: Draft = { decisions: [], copyPlans: [] };

const covers = (parent: string, child: string) => parent === child || child.startsWith(parent === "/" ? "/" : `${parent}/`);

function pathsOf(plan: CopyPlan) {
  return [plan.keep, ...plan.remove];
}

export function reservedByCopies(draft: Draft, path: string) {
  return draft.copyPlans.some(plan => pathsOf(plan).includes(path));
}

export function blockedByCopies(draft: Draft, path: string, action?: Action) {
  return reservedByCopies(draft, path)
    || ((action === "remove" || action === "move")
      && draft.copyPlans.some(plan => pathsOf(plan).some(member => covers(path, member))));
}

export function copyPlanProblem(draft: Draft, plan: CopyPlan) {
  const paths = pathsOf(plan);
  if (!plan.keep || !plan.remove.length || new Set(paths).size !== paths.length) return "Выберите файл, который нужно оставить.";
  if (draft.decisions.some(({ path, action }) =>
    paths.includes(path) || (action !== "keep" && paths.some(member => covers(path, member))))) {
    return "Сначала отмените уже поставленные отметки для этих файлов или их папок.";
  }
  if (draft.decisions.length + paths.length > maxDecisions) return "Столько отметок не поместится в один набор.";
}

export function addCopyPlan(draft: Draft, plan: CopyPlan): Draft {
  if (copyPlanProblem(draft, plan)) return draft;
  return {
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
    decisions: draft.decisions.filter(decision => !paths.has(decision.path)),
    copyPlans: draft.copyPlans.filter(item => item !== plan),
  };
}
