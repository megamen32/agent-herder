import React from "react";
import type { LimitBoard } from "./quota-panel.js";
import type { QuotaRequest } from "./quota-target.js";
import type { ResetConfirmation, ResetNotice } from "./quota-resets.js";

export function useSubscriptionResets(request: QuotaRequest) {
  const [board, setBoard] = React.useState<LimitBoard | null>();
  const [saved, setSaved] = React.useState(0);
  const [notice, setNotice] = React.useState<ResetNotice>();
  const [busy, setBusy] = React.useState(false);
  const pending = React.useRef(false);
  const revision = React.useRef(0);
  React.useEffect(() => {
    let active = true;
    const load = () => {
      if (pending.current) return;
      const read = ++revision.current;
      void request<LimitBoard>("/api/settings/worker-models/subscriptions")
        .then(data => { if (active && read === revision.current) setBoard(Array.isArray(data?.subscriptions) ? data : null); })
        .catch(() => { if (active && read === revision.current) setBoard(previous => previous ?? null); });
    };
    load();
    // The server reads the plans at most every 3 minutes.
    const timer = setInterval(load, 180_000);
    return () => { active = false; clearInterval(timer); };
  }, [request, saved]);
  const reset = async (confirmation: ResetConfirmation) => {
    if (pending.current) return;
    pending.current = true;
    revision.current++;
    setBusy(true);
    setNotice({ account: confirmation.account, message: "Применяю сброс и читаю лимит…" });
    try {
      const result = await request<{ board: LimitBoard; message: string }>("/api/settings/worker-models/limit-reset", {
        method: "POST", body: JSON.stringify(confirmation),
      });
      setBoard(result.board);
      setNotice({ account: confirmation.account, message: result.message });
    } catch (problem) {
      const why = problem instanceof Error ? problem.message : "";
      const message = why === "owner_sso_required" ? "Войдите как владелец, чтобы применить сброс."
        : why === "owner_sso_unavailable" ? "Не удалось проверить вход владельца."
        : /[а-яё]/i.test(why) ? why
        : "Нет подтверждения сброса. Проверьте остаток перед новой попыткой.";
      setNotice({ account: confirmation.account, message, failed: true });
      setSaved(count => count + 1);
    } finally {
      pending.current = false;
      setBusy(false);
    }
  };
  return { board, notice, busy, reset, onSaved: () => setSaved(count => count + 1) };
}
