import React from "react";
import {harnessLabel} from "./session-list-quick-filters.js";

/** Refresh the registered harnesses through the owner inventory. */
export function RescanButton(): React.ReactElement {
  const [busy, setBusy] = React.useState(false);
  const [result, setResult] = React.useState<string | null>(null);

  const rescan = React.useCallback(async () => {
    if (busy) return;
    setBusy(true); setResult(null);
    try {
      const r = await fetch("/api/sessions/rescan", { method: "POST" });
      const d = await r.json().catch(() => ({ ok: false, error: "сервер ответил непонятно" }));
      if (!r.ok || !Array.isArray(d.results)) throw new Error("список не обновился, попробуйте ещё раз");
      setResult(d.results.map(({harness,status}:{harness:string;status:string}) =>
        harnessLabel(harness) + ": " + (status==="ok"?"обновлено":status==="partial"?"обновлено не всё":status==="skipped:unknown"?"пропущено":"не удалось")).join(", "));
    } catch (e) {
      setResult("Не получилось: " + (e instanceof Error ? e.message : String(e)));
    } finally { setBusy(false); }
  }, [busy]);

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.shiftKey && (e.key === "R" || e.key === "r" || e.code === "KeyR")) {
        e.preventDefault();
        void rescan();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [rescan]);

  return (
    <div className="rescan-control">
      <button type="button" className="btn" onClick={() => void rescan()} disabled={busy} title="Заново прочитать чаты на всех машинах (Ctrl+Shift+R)">
        {busy ? "Обновляю…" : "Обновить список"}
      </button>
      {result && <small role="status">{result}</small>}
    </div>
  );
}
