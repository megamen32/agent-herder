import React from "react";
import { noSwitchedOff, routedInstances, switchedName, toggled, type SwitchedOff, type SwitchedKind } from "./switched-off-model.mjs";

const ENDPOINT = "/api/harness-runtime";
const store: { off: SwitchedOff; at: number; tell: Set<() => void> } = { off: noSwitchedOff, at: 0, tell: new Set() };

/** The section as the server keeps it after a switch; the page keeps what it had when the answer is missing or the same. */
function keep(off: SwitchedOff | undefined) {
  const same = (key: "accounts" | "instances") => JSON.stringify(store.off[key]) === JSON.stringify(off?.[key]);
  if (!off || (same("accounts") && same("instances"))) return;
  store.off = { accounts: [...off.accounts], instances: [...off.instances] };
  store.tell.forEach(tell => tell());
}

function readOff() {
  if (Date.now() - store.at < 60_000) return;
  store.at = Date.now();
  void fetch(ENDPOINT, { cache: "no-store" })
    .then(async response => (response.ok ? (await response.json() as { off?: SwitchedOff }).off : undefined))
    .then(keep)
    .catch(() => { /* The switches stay as the page last read them. */ });
}

/** What the owner switched off on the site; read once a minute at most, and at once after a switch. */
export function useSwitchedOff(): SwitchedOff {
  React.useEffect(() => { readOff(); }, []);
  return React.useSyncExternalStore(tell => { store.tell.add(tell); return () => store.tell.delete(tell); }, () => store.off, () => store.off);
}

/** «Выключить» beside an account or a harness instance, «Включить» beside one that is off. Nothing is deleted: the switch acts at once. */
export function SwitchButton({ kind, id, children }: { kind: SwitchedKind; id: string; children?: React.ReactNode }) {
  const off = useSwitchedOff();
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState("");
  const isOff = off[kind === "instance" ? "instances" : "accounts"].includes(id);
  const flip = async () => {
    setBusy(true); setError("");
    try {
      const response = await fetch(ENDPOINT, {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ off: toggled(off, kind, id), actor: "web-panel" }),
        cache: "no-store",
      });
      const answer = await response.json().catch(() => undefined) as { off?: SwitchedOff; error?: string } | undefined;
      if (!response.ok || !answer?.off) throw new Error(answer?.error);
      keep(answer.off);
    } catch {
      setError("Переключить не вышло. Попробуйте ещё раз.");
    } finally {
      setBusy(false);
    }
  };
  return <span className="switched-off-item">
    <button type="button" className="quiet-button" disabled={busy} onClick={() => void flip()}>{isOff ? "Включить" : "Выключить"}</button>
    {children}
    {error && <span role="alert">{error}</span>}
  </span>;
}

/** How the limits name an account they know (the `off` list of the board). */
export type SwitchedOffTitle = { id: string; title: string; account?: string | null };

/** The switched-off accounts and instances, to switch them on again; and every instance herder gives work to, to switch it off. */
export function SwitchedOffLine({ titles = [] }: { titles?: readonly SwitchedOffTitle[] }) {
  const off = useSwitchedOff();
  const [places, setPlaces] = React.useState<Record<string, { instance?: string }>>({});
  React.useEffect(() => {
    void fetch("/api/settings/worker-models", { cache: "no-store" })
      .then(async response => (await response.json() as { models?: { places?: Record<string, { instance?: string }> } }).models?.places)
      .then(read => { if (read) setPlaces(read); })
      .catch(() => { /* Without the places only what is switched off is shown. */ });
  }, []);
  const known = new Map(titles.map(title => [title.id, [title.title, title.account].filter(Boolean).join(" · ")]));
  const gone = [
    ...off.accounts.map(id => ({ kind: "account" as const, id, name: known.get(id) ?? switchedName(id) })),
    ...off.instances.map(id => ({ kind: "instance" as const, id, name: id })),
  ];
  const routed = routedInstances(places).filter(id => !off.instances.includes(id));
  if (gone.length === 0 && routed.length === 0) return null;
  const row = (label: string, items: typeof gone) => items.length > 0 && <div className="switched-off-list">
    <span className="qp-muted">{label}</span>
    {items.map(item => <SwitchButton key={item.id} kind={item.kind} id={item.id}>{item.name}</SwitchButton>)}
  </div>;
  return <div className="switched-off">
    {row("Выключенные:", gone)}
    {row("Харнессы, которым пастух раздаёт дела:", routed.map(id => ({ kind: "instance" as const, id, name: id })))}
  </div>;
}
