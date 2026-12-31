import type { Machine } from "./model.js";

export const decisionLabels = { keep: "Оставить", remove: "Удалить", move: "Перенести" } as const;
export type Action = keyof typeof decisionLabels;
export type Decision = { path: string; action: Action };
export type Batch = { host: Machine; id: string; decisions: Decision[] };
export type Proposal = { host: Machine; path: string; reason: string; advice: string };
export type Review = { proposals: Proposal[]; batches: Batch[]; receipt: Batch | null };
export const maxDecisions = 50;

export function updateDraft(draft: Decision[], path: string, action?: Action): Decision[] {
  const hasPath = draft.some(decision => decision.path === path);
  if (!action) return draft.filter(decision => decision.path !== path);
  if (hasPath) return draft.map(decision => decision.path === path ? { path, action } : decision);
  return draft.length < maxDecisions ? [...draft, { path, action }] : draft;
}

export function matchesReceipt(batch: Batch, receipt?: Batch | null): boolean {
  return receipt?.id === batch.id && receipt.host === batch.host
    && receipt.decisions.length === batch.decisions.length
    && batch.decisions.every(({ path, action }, i) =>
      receipt.decisions[i].path === path && receipt.decisions[i].action === action);
}

export function applyReceipt(review: Review, batch: Batch): Review {
  const kept = new Set(batch.decisions.filter(decision => decision.action === "keep").map(decision => decision.path));
  return {
    proposals: review.proposals.filter(proposal => proposal.host !== batch.host || !kept.has(proposal.path)),
    batches: [batch, ...review.batches.filter(item => item.id !== batch.id)].slice(0, 5),
    receipt: batch,
  };
}
