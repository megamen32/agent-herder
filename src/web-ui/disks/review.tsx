import * as React from "react";
import type { RequestDisk } from "./browse.js";
import { comparablePath } from "./location.js";
import { type Machine, diskProblem, nameOf } from "./model.js";
import {
  type Action, type Batch, type Decision, type Measurement, type Review, applyReceipt, decisionLabels,
  matchesReceipt, maxDecisions, previewSizes,
} from "./review-model.js";

import {
  addCopyPlan, blockedByCopies, copyPlanProblem, emptyDraft, markDecision, reservedByCopies, undoCopyPlan, type CopyPlan,
} from "./copy-plan.js";

const endpoint = "/api/disks/review";
const requestTimeout = () => AbortSignal.timeout(10_000);

export type Marks = {
  draft: Decision[];
  locked: boolean;
  mark: (path: string, action?: Action, measured?: Measurement) => void;
  reserved: (path: string) => boolean;
  blocks: (path: string, action: Action) => boolean;
  copyProblem: (plan: CopyPlan) => string | undefined;
  markCopies: (plan: CopyPlan) => void;
};

export function DecisionPicker({ path, marks, measured }: { path: string; marks: Marks; measured?: Measurement }) {
  const id = React.useId();
  const action = marks.draft.find(decision => decision.path === path)?.action;
  const reserved = marks.reserved(path);
  const blocked = marks.blocks(path, "remove");
  const hint = reserved ? "Отметка из группы копий." : blocked ? "В папке есть отмеченные копии." : undefined;
  return <div className="field disk-picker disk-decision-picker">
    <label htmlFor={id}>Решение для {nameOf(path)}</label>
    <select id={id} value={action ?? ""} aria-describedby={hint ? id + "-hint" : undefined}
      disabled={marks.locked || reserved || (!action && marks.draft.length >= maxDecisions)}
      onChange={event => {
        const value = event.target.value;
        if (!value) marks.mark(path);
        else if (value === "keep" || value === "remove" || value === "move") marks.mark(path, value, measured);
      }}>
      <option value="">Не отмечено</option>
      {Object.entries(decisionLabels).map(([key, label]) => <option key={key} value={key} disabled={marks.blocks(path, key as Action)}>{label}</option>)}
    </select>
    {hint && <span className="hint" id={id + "-hint"}>{hint}</span>}
  </div>;
}

export function DiskReview({ host, request, browse, visible, showProposal }: {
  host: Machine; request: RequestDisk; browse: (marks: Marks) => React.ReactNode; visible: boolean; showProposal: (path: string) => void;
}) {
  const [review, setReview] = React.useState<Review>();
  const [selection, setSelection] = React.useState(emptyDraft);
  const draft = selection.decisions;
  const [loadError, setLoadError] = React.useState<string>();
  const [saveError, setSaveError] = React.useState<string>();
  const [message, setMessage] = React.useState<string>();
  const [pending, setPending] = React.useState(false);
  const [unverified, setUnverified] = React.useState<Batch>();
  const [attempt, retry] = React.useReducer(n => n + 1, 0);
  const busy = React.useRef(false);
  const lastBatch = React.useRef<Batch | null>(null);
  const query = `${endpoint}?host=${encodeURIComponent(host)}`;

  React.useEffect(() => {
    const controller = new AbortController();
    setLoadError(undefined);
    void request<Review>(query, { signal: controller.signal }).then(data => {
      if (!controller.signal.aborted) setReview(data);
    }).catch(error => {
      if (!controller.signal.aborted) setLoadError(diskProblem(error));
    });
    return () => controller.abort();
  }, [attempt, query, request]);

  const locked = !review || pending || !!unverified;

  function editDraft(edit: (current: typeof selection) => typeof selection) {
    if (busy.current || locked) return;
    lastBatch.current = null;
    setMessage(undefined);
    setSaveError(undefined);
    setSelection(edit);
  }

  const marks: Marks = {
    draft, locked,
    reserved: path => reservedByCopies(selection, path),
    blocks: (path, action) => blockedByCopies(selection, path, action),
    copyProblem: plan => copyPlanProblem(selection, plan),
    markCopies: plan => editDraft(current => addCopyPlan(current, plan)),
    mark: (path, action, measured) => editDraft(current => markDecision(current, path, action, measured)),
  };

  function confirmed(batch: Batch) {
    setReview(previous => previous && applyReceipt(previous, batch));
    setSelection(emptyDraft);
    lastBatch.current = null;
    setUnverified(undefined);
    setSaveError(undefined);
    setMessage("Решения сохранены. Файлы не изменились.");
  }

  async function checkReceipt(batch: Batch) {
    try {
      const current = await request<Review>(`${query}&receipt=${batch.id}`, { signal: requestTimeout() });
      setReview(current);
      if (matchesReceipt(batch, current.receipt)) {
        confirmed(batch);
      } else {
        setUnverified(undefined);
        // Keep the same id when trying the same selection on a confirmed miss.
        if (current.receipt) lastBatch.current = null;
        setSaveError("Сохранение не подтверждено. Можно попробовать ещё раз.");
      }
    } catch {
      setUnverified(batch);
      setSaveError("Не удалось проверить сохранение. Проверьте его перед повторной отправкой.");
    }
  }

  async function saveOrVerify() {
    if (busy.current || !review || !draft.length) return;
    busy.current = true;
    setPending(true);
    setSaveError(undefined);
    setMessage(undefined);
    try {
      if (unverified) {
        await checkReceipt(unverified);
        return;
      }
      const batch = lastBatch.current ?? { host, id: crypto.randomUUID(), decisions: draft };
      lastBatch.current = batch;
      try {
        const result = await request<{ receipt: Batch }>(endpoint, {
          method: "PUT", body: JSON.stringify(batch), signal: requestTimeout(),
        });
        if (matchesReceipt(batch, result.receipt)) confirmed(batch);
        else await checkReceipt(batch);
      } catch {
        // A failed response can follow a successful write. Read the exact receipt.
        await checkReceipt(batch);
      }
    } finally {
      busy.current = false;
      setPending(false);
    }
  }

  if (!visible) return null;
  const preview = previewSizes(draft, selection.measurements);
  return <>
    {browse(marks)}
    <section className="card disk-review" aria-label="Предложения агентов">
      <h2 className="section-title">Предложения агентов</h2>
      {loadError && <div className="notice wait" role="alert">{loadError}{" "}
        <button className="btn" type="button" onClick={retry}>Обновить</button>
      </div>}
      {!review && !loadError && <p className="hint" role="status">Читаем предложения…</p>}
      {review && (review.proposals.length ? <>
        <p className="hint">«Оставить» скроет и будущие предложения для этого пути на этой машине.</p>
        <ul className="rows">
          {review.proposals.map(({ path, reason, advice }, index) => <li key={`${path}:${index}`}>
            <div className="row-top"><strong title={path}>{nameOf(path)}</strong></div>
            <div className="row-sub disk-candidate-path">{path}</div>
            <div>{reason}</div>
            <div className="row-sub">{advice}</div>
            {comparablePath(path) && <button className="btn" type="button" aria-label={`Показать в списке: ${path}`}
              onClick={() => showProposal(path)}>Показать в списке</button>}
            <DecisionPicker path={path} marks={marks} />
          </li>)}
        </ul>
      </> : <p className="hint">Нет новых предложений.</p>)}
    </section>
    <section className="card disk-review" aria-label="Решения по очистке">
      <h2 className="section-title">Решения по очистке</h2>
      <p className="hint">«Удалить» и «Перенести» пока только записывают план. Файлы не меняются.</p>
      {message && <p className="hint" role="status">{message}</p>}
      {saveError && <p className="notice wait" role="alert">{saveError}</p>}
      {draft.length ? <>
        <p className="hint">Отмечено: {draft.length}{draft.length === maxDecisions && " (предел на одно сохранение)"}</p>
        <div role="status">
          {preview.rows.map(row => <p className="hint" key={row}>{row}</p>)}
          {preview.nested && <p className="hint">Вложенные отметки на том же диске отдельно не посчитаны.</p>}
          <p className="hint">{preview.rows.length
            ? "Сколько места освободится, пока неизвестно." : "Место не освободится."}</p>
        </div>
        {selection.copyPlans.map(plan => <div className="row-top disk-copy-undo" key={plan.keep}>
          <span className="disk-candidate-path">Останется: {plan.keep}</span>
          <button className="btn" type="button" disabled={locked}
            onClick={() => editDraft(current => undoCopyPlan(current, plan.keep))}>Отменить отметки копий</button>
        </div>)}
        <ul className="rows">
          {draft.map(({ path }) => <li key={path}>
            <div className="row-sub disk-candidate-path">{path}</div>
            <DecisionPicker path={path} marks={marks} />
          </li>)}
        </ul>
        <button className="btn main" type="button" disabled={pending} onClick={() => void saveOrVerify()}>
          {pending ? "Проверяем…" : unverified ? "Проверить сохранение" : "Сохранить решения"}
        </button>
      </> : <p className="empty">Выберите файл или папку в списке, на карте или в предложениях.</p>}
      {!!review?.batches.length && <details className="disk-review-history">
        <summary>Последние сохранённые решения</summary>
        <ul className="rows">
          {review.batches.map(batch => <li key={batch.id}><ul>
            {batch.decisions.map(({ path, action }) => <li key={path}>
              <span>{path}</span>{" — "}{action === "keep" ? "Оставлено" : `${decisionLabels[action]} — не выполнено`}
            </li>)}
          </ul></li>)}
        </ul>
      </details>}
    </section>
  </>;
}
