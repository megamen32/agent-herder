import React from "react";

type Active = { date: string; left: number; mark: number; belowTarget: boolean };
export type QuotaTarget = { provider: string; account: string; canSet: boolean; active?: Active | null };
export type QuotaRequest = <T>(path: string, init?: RequestInit) => Promise<T>;

export function QuotaTargetControls({ target, request, onSaved }: {
  target: QuotaTarget; request: QuotaRequest; onSaved: () => void;
}) {
  const active = target.active;
  const [editing, setEditing] = React.useState(false);
  const [date, setDate] = React.useState("");
  const [left, setLeft] = React.useState("35");
  const [all, setAll] = React.useState(false);
  const [error, setError] = React.useState("");
  const [busy, setBusy] = React.useState(false);

  const save = async (action: "set" | "off", providerWide = false) => {
    setBusy(true);
    setError("");
    try {
      await request("/api/settings/worker-models/quota-target", {
        method: "PUT",
        body: JSON.stringify({
          action, provider: target.provider, account: providerWide ? null : target.account,
          ...(action === "set" ? { date: date.trim(), left: Number(left) } : {}),
        }),
      });
      setEditing(false);
      onSaved();
    } catch (problem) {
      setError(problem instanceof Error ? problem.message : String(problem));
    } finally {
      setBusy(false);
    }
  };

  return <div className="quota-target-control">
    {active && <div>
      <span>Цель: оставить {active.left} % к {active.date.replace("T", " ")}</span>{" "}
      <button type="button" disabled={busy} onClick={() => void save("off")}>Снять цель</button>{" "}
      <button type="button" disabled={busy} onClick={() => void save("off", true)}>Снять цели провайдера</button>
      {active.belowTarget && <p>Остаток уже ниже цели. До срока новые дела ждут; принудительная выдача не меняется.</p>}
    </div>}
    {!editing && target.canSet && <button type="button" disabled={busy} onClick={() => {
      setDate(active?.date ?? "");
      setLeft(String(active?.left ?? 35));
      setAll(false);
      setEditing(true);
    }}>{active ? "Изменить цель" : "Задать цель"}</button>}
    {editing && <form onSubmit={event => { event.preventDefault(); void save("set", all); }}>
      <label>Дата и время с часовым поясом <input type="text" required value={date}
        placeholder="2027-01-03T18:00:00+03:00" onChange={event => setDate(event.target.value)} /></label>
      <label>Оставить, % <input type="number" min="0" max="100" step="any" required value={left}
        onChange={event => setLeft(event.target.value)} /></label>
      <label><input type="checkbox" checked={all} onChange={event => setAll(event.target.checked)} />
        Все аккаунты провайдера с прочитанным недельным лимитом</label>
      <button type="submit" disabled={busy}>Сохранить</button>
      <button type="button" disabled={busy} onClick={() => setEditing(false)}>Отмена</button>
    </form>}
    {error && <p role="alert">{error}</p>}
  </div>;
}
