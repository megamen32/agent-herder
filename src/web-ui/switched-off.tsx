import React from "react";
import { noSwitchedOff, routedInstances, switchedName, toggled, type RoutedModels, type SwitchedOff, type SwitchedKind } from "./switched-off-model.mjs";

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
  const before = store.off;
  void fetch(ENDPOINT, { cache: "no-store" })
    .then(async response => (response.ok ? (await response.json() as { off?: SwitchedOff }).off : undefined))
    .then(off => { if (store.off === before) keep(off); })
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

type SubscriptionAccount = { accountId?: string | null; title: string; account?: string | null };
type ProfileAccount = { id: string };

export function activeAccountSwitches(
  subscriptions: readonly SubscriptionAccount[],
  profiles: readonly ProfileAccount[],
  off: readonly string[],
): { kind: "account"; id: string; name: string }[] {
  const names = new Map(profiles.map(({ id }) => [`claude:${id}`, switchedName(`claude:${id}`)]));
  const ordered = new Map<string, string>();
  const visible = (id: string) => !off.some(key => key === id ||
    (id === "claude:.claude" && key === "claude:claude") ||
    (id === "claude:claude" && key === "claude:.claude"));
  for (const { accountId, title, account } of subscriptions) {
    const id = accountId === "claude:claude" && names.has("claude:.claude") ? "claude:.claude" : accountId;
    if (id && !ordered.has(id)) ordered.set(id, [title, account].filter(Boolean).join(" · "));
  }
  for (const [id, name] of names) if (!ordered.has(id)) ordered.set(id, name);
  return [...ordered].filter(([id]) => visible(id)).map(([id, name]) => ({ kind: "account", id, name }));
}

async function switchInventory<T>(path: string): Promise<T | undefined> {
  const response = await fetch(path, { cache: "no-store" });
  return response.ok ? await response.json() as T : undefined;
}

/** The switched-off accounts and instances, to switch them on again; and every instance herder gives work to, to switch it off. */
export function SwitchedOffLine({ titles = [], showActiveAccounts = false }: { titles?: readonly SwitchedOffTitle[]; showActiveAccounts?: boolean }) {
  const off = useSwitchedOff();
  const [models, setModels] = React.useState<RoutedModels>();
  const [instances, setInstances] = React.useState<string[]>([]);
  const [accounts, setAccounts] = React.useState<{ subscriptions?: SubscriptionAccount[]; off?: SwitchedOffTitle[] }>();
  const [profiles, setProfiles] = React.useState<ProfileAccount[]>([]);
  React.useEffect(() => {
    void fetch("/api/settings/worker-models", { cache: "no-store" })
      .then(async response => response.ok ? (await response.json() as { models?: RoutedModels }).models : undefined)
      .then(setModels)
      .catch(() => { /* Without the places only what is switched off is shown. */ });
  }, []);
  React.useEffect(() => {
    let active = true;
    void switchInventory<{ instanceRefs?: string[] }>("/api/fleet/hosts")
      .then(data => { if (active && data?.instanceRefs) setInstances(data.instanceRefs); }).catch(() => {});
    return () => { active = false; };
  }, [off.instances]);
  React.useEffect(() => {
    if (!showActiveAccounts) return;
    let active = true;
    void switchInventory<NonNullable<typeof accounts>>("/api/settings/worker-models/subscriptions")
      .then(data => { if (active) setAccounts(data); }).catch(() => {});
    void switchInventory<{ profiles?: ProfileAccount[] }>("/api/settings/claude-signin")
      .then(data => { if (active) setProfiles(data?.profiles ?? []); }).catch(() => {});
    return () => { active = false; };
  }, [showActiveAccounts, off]);
  const known = new Map([...titles, ...(accounts?.off ?? [])].map(title => [title.id, [title.title, title.account].filter(Boolean).join(" · ")]));
  const gone = [
    ...off.accounts.map(id => ({ kind: "account" as const, id, name: known.get(id) ?? switchedName(id) })),
    ...off.instances.map(id => ({ kind: "instance" as const, id, name: id })),
  ];
  const routed = [...new Set([...routedInstances(models), ...instances])].sort()
    .filter(id => !off.instances.includes(id));
  const enabled = activeAccountSwitches(accounts?.subscriptions ?? [], profiles, off.accounts);
  if (gone.length === 0 && routed.length === 0 && enabled.length === 0) return null;
  const row = (label: string, items: typeof gone) => items.length > 0 && <div className="switched-off-list">
    <span className="qp-muted">{label}</span>
    {items.map(item => <SwitchButton key={`${item.kind}:${item.id}`} kind={item.kind} id={item.id}>{item.name}</SwitchButton>)}
  </div>;
  return <div className="switched-off">
    {row("Выключенные:", gone)}
    {row("Аккаунты:", enabled)}
    {row("Экземпляры харнессов:", routed.map(id => ({ kind: "instance" as const, id, name: id })))}
  </div>;
}
