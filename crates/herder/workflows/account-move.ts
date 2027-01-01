// Moves the sign-in of one account to another browser profile: the cookies and the stored data of one site
// travel as an encrypted one-shot snapshot through BezBrowser (its account transfer, bezbrowser PR 35). Both
// profiles must be connected to one bridge. On demand:
//   {"from":"<browserId>","to":"<browserId>","origin":"https://chatgpt.com"} shows what a move would change;
//   the same with "apply":true moves the sign-in. A move changes which profile may enter the account, so it is
// the owner's decision. What to do after a move: docs/account-move.md.
export type Args = {
  from: string;     // browserId of the profile that holds the sign-in (browser_status)
  to: string;       // browserId of the profile that gets it, connected to the same bridge
  origin: string;   // exactly https://host of the account
  apply?: boolean;  // false: nothing is changed, the move is only shown
  bridge?: string;  // the BezBrowser MCP target; the one on server-100
  audit?: string;   // account-transfer/audit.jsonl of that bridge, on the machine herder runs on; "" when unreachable
};
export type State = "shown" | "applied" | "pending" | "claimed" | "consumed" | "apply_failed" | "apply_rolled_back" | "gone";
export type Preview = { snapshotId: string; fingerprint: string; cookiesSet: number; cookiesRemoved: number; storageSet: number; conflicts: number };
export type Result = { preview: Preview; state: State; said: string };

const ORIGIN = /^https:\/\/[^\s\/?#@]+$/i;

// Pure: the move asked for, or why the arguments cannot be one.
export function plan(args: Args) {
  if (typeof args.origin !== "string" || !ORIGIN.test(args.origin.trim()))
    throw Error(`origin is exactly https://host, without a path, a query or a password: ${args.origin}`);
  if (!args.from || !args.to) throw Error("name the profiles from and to: browserId from browser_status");
  if (args.from === args.to) throw Error("from and to are one profile");
  return {
    bridge: args.bridge ?? "mcp:shell:server-100:bezbrowser",
    audit: args.audit ?? "",
    from: args.from, to: args.to, origin: args.origin.trim(), apply: args.apply === true,
  };
}

// Pure: the target must be one of the devices the snapshot was encrypted for. A bridge that does not know the
// target made a snapshot for other devices, which the target can never open.
export function opened(paired: { keyId?: string } | null | undefined, saved: { snapshotId?: string; recipients?: { keyId: string }[] } | null | undefined) {
  if (!paired?.keyId) throw Error("the target profile is not connected to the bridge");
  if (typeof saved?.snapshotId !== "string") throw Error(`the source profile made no snapshot: ${JSON.stringify(saved).slice(0, 300)}`);
  if (!saved.recipients?.some(one => one.keyId === paired.keyId)) throw Error("the snapshot was not made for the target profile");
}

// Pure: the numbers a person decides on, from the dry run of the target.
export function preview(snapshotId: string, fingerprint: string, dry: any): Preview {
  const conflicts = Object.values(dry?.conflicts ?? {}).reduce((sum: number, n) => sum + Number(n), 0);
  return { snapshotId, fingerprint, cookiesSet: dry?.cookiesSet, cookiesRemoved: dry?.cookiesRemoved, storageSet: dry?.storageSet, conflicts };
}

// Pure: what became of a snapshot whose answer was lost (herder stopped mid-call). The queue shows it pending
// (never claimed: nothing happened) or claimed (the bridge is at it). One the queue no longer lists was consumed
// (applied) or discarded, and only the audit of the bridge says which.
// shortcut: a snapshot the bridge discarded after losing the target's answer stays undecided here, until bezbrowser keeps that outcome.
export function settled(id: string, snapshots: { snapshotId: string; state: string }[], audit: string): State {
  const row = snapshots.find(one => one.snapshotId === id);
  if (row) return row.state === "claimed" ? "claimed" : "pending";
  const events = audit.split("\n").filter(line => line.includes(id)).map(line => { try { return JSON.parse(line).event; } catch { return ""; } });
  return ["consumed", "apply_failed", "apply_rolled_back"].includes(events[events.length - 1]) ? events[events.length - 1] : "gone";
}

// Pure: what a person is told of a state.
export const tell = (state: State) => ({
  shown: "Nothing changed. The numbers are what a move would set on the target and remove from what the target has of this origin; conflicts are entries the target has already.",
  applied: "The sign-in is on the target profile now.",
  pending: "The move never started: the snapshot was not claimed. Run again with apply.",
  claimed: "The bridge is still applying the snapshot. Read browser_account_list in a minute: when the snapshot is gone, the move is over.",
  consumed: "The answer was lost, but the bridge applied the snapshot: the sign-in is on the target profile.",
  apply_rolled_back: "The target could not apply the snapshot and stands as it was. Run again.",
  apply_failed: "The bridge lost the answer of the target and spent the snapshot: the sign-in may or may not be on the target. Open the origin there to see before anything else.",
  gone: "The snapshot is gone and the audit of the bridge does not say what became of it. Open the origin on the target to see.",
})[state];

const cut = (error: unknown) => String((error as Error)?.message ?? error).includes("workflow_call_cut");
const value = (got: any) => typeof got === "string" ? JSON.parse(got) : got;
// Pairing, saving and the dry run can be asked again without harm: a second snapshot only expires unused.
const again = { onCut: "repeat" as const };
const applyArgs = (id: string, to: string, dryRun: boolean) => ({ snapshot_id: id, target_profile: to, dry_run: dryRun });

async function ask(bridge: string, name: string, args: unknown, options?: { onCut: "repeat" | "throw" }) {
  return value(await mcp(bridge, name, args, options));
}

// The lines of the bridge's audit about one snapshot; empty when there is no path to read.
async function audit(path: string, id: string): Promise<string> {
  if (!path) return "";
  try { return (await exec({ argv: ["grep", "-h", "-F", id, path] })).stdout; } catch { return ""; }
}

async function defaultAudit(): Promise<string> {
  try {
    const said = await exec({ argv: ["/bin/sh", "-c", 'printf "/var/lib/bezbrowser/%s/state/account-transfer/audit.jsonl" "$USER"'] });
    return said.exitCode === 0 ? said.stdout.trim() : "";
  } catch { return ""; }
}

export default async function main(args: Args): Promise<Result> {
  const p = plan({ ...args, audit: args.audit ?? await defaultAudit() });
  const { paired } = await ask(p.bridge, "browser_account_list", { browserId: p.to }, again);
  const saved = await ask(p.bridge, "browser_account_save", { browserId: p.from, origin: p.origin }, again);
  opened(paired, saved);
  const dry = await ask(p.bridge, "browser_account_apply", applyArgs(saved.snapshotId, p.to, true), again);
  if (typeof dry?.cookiesSet !== "number") throw Error(`the target could not look at the snapshot: ${JSON.stringify(dry).slice(0, 300)}`);
  const seen = preview(saved.snapshotId, paired.fingerprint, dry);
  if (!p.apply) return { preview: seen, state: "shown", said: tell("shown") };
  try {
    const got = await ask(p.bridge, "browser_account_apply", applyArgs(saved.snapshotId, p.to, false), { onCut: "throw" });
    if (got?.applied !== true) throw Error(`the target did not apply the snapshot: ${JSON.stringify(got).slice(0, 300)}`);
  } catch (error) {
    // Any other error the bridge answered itself: it spent or rolled back the snapshot, and the text says so.
    if (!cut(error)) throw error;
    for (let left = 12; ; left--) {
      const { snapshots } = await ask(p.bridge, "browser_account_list", {}, again);
      const state = settled(saved.snapshotId, snapshots ?? [], await audit(p.audit, saved.snapshotId));
      if (state !== "claimed" || left === 1) return { preview: seen, state, said: tell(state) };
      await sleep(5000);
    }
  }
  return { preview: seen, state: "applied", said: tell("applied") };
}
