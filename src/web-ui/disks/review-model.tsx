import { size, type Machine } from "./model.js";

export const decisionLabels = { keep: "Оставить", remove: "Удалить", move: "Перенести" } as const;
export type Action = keyof typeof decisionLabels;
export type Decision = { path: string; action: Action };
export type Measurement = { root: string; gib: number };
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

export function containsPath(parent: string, child: string): boolean {
  return parent === child || child.startsWith(parent === "/" ? "/" : `${parent}/`);
}

export function previewSizes(decisions: Decision[], measurements: ReadonlyMap<string, Measurement>) {
  const planned = decisions.filter(({ action }) => action !== "keep");
  if (planned.length === 0) return { rows: [], nested: false };
  const top = planned.filter(entry => {
    const disk = measurements.get(entry.path)?.root;
    return disk === undefined || !planned.some(parent => parent !== entry
      && measurements.get(parent.path)?.root === disk && containsPath(parent.path, entry.path));
  });
  const rows = (["remove", "move"] as const).flatMap(action => {
    const paths = top.filter(entry => entry.action === action);
    if (!paths.length) return [];
    let gib = 0, missing = 0;
    for (const { path } of paths) {
      const known = measurements.get(path);
      if (known === undefined) missing++;
      else gib += known.gib;
    }
    const label = decisionLabels[action];
    if (missing === paths.length) return [`${label}: размер неизвестен. Без размера: ${missing}.`];
    return [`${label}: ${size(gib)} по снимку.${missing ? ` Без размера: ${missing}.` : ""}`];
  });
  return { rows, nested: top.length < planned.length };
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
