import React from "react";

/** Refresh the registered harnesses through the owner inventory. */
export function RescanButton(): React.ReactElement {
  const [busy, setBusy] = React.useState(false);
  const [result, setResult] = React.useState<string | null>(null);

  const rescan = React.useCallback(async () => {
    if (busy) return;
    setBusy(true); setResult(null);
    try {
      const r = await fetch("/api/sessions/rescan", { method: "POST" });
      const d = await r.json().catch(() => ({ ok: false, error: "непонятный ответ" }));
      if (!r.ok || !Array.isArray(d.results)) throw new Error("Не удалось получить результат");
      setResult(d.results.map(({harness,status}:{harness:string;status:string}) =>
        harness + " · " + (status==="ok"?"готово":status==="partial"?"частично (часть сессий не прочитана)":status==="skipped:unknown"?"неизвестная среда":"ошибка")).join(", "));
    } catch (e) {
      setResult("Ошибка: " + (e instanceof Error ? e.message : String(e)));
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
      <button className="quiet-button" onClick={() => void rescan()} disabled={busy} title="Ctrl+Shift+R — пересканировать все чаты">
        {busy ? "Сканирую…" : "Пересканировать чаты"}
      </button>
      {result && <small role="status">{result}</small>}
    </div>
  );
}
