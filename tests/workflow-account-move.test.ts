import { afterEach, expect, test, vi } from "vitest";
import main, { opened, plan, preview, settled, tell } from "../crates/herder/workflows/account-move.js";

afterEach(() => vi.unstubAllGlobals());

const asked = { from: "a", to: "b", origin: "https://chatgpt.com" };
const line = (event: string) => `{"at":1,"event":"${event}","snapshotId":"s1"}\n`;

test("an origin is exactly https://host, and a profile does not move onto itself", () => {
  expect(plan({ ...asked, origin: " https://ChatGPT.com " })).toMatchObject({ origin: "https://ChatGPT.com", apply: false, to: "b" });
  for (const origin of ["http://chatgpt.com", "https://chatgpt.com/c/auth", "https://chatgpt.com/?x=1", "https://u:p@chatgpt.com", "chatgpt.com", undefined])
    expect(() => plan({ ...asked, origin })).toThrow(/origin is exactly/);
  expect(() => plan({ ...asked, to: "a" })).toThrow(/one profile/);
  expect(() => plan({ ...asked, to: "" })).toThrow(/name the profiles/);
});

test("a snapshot is applied only by a device it was made for", () => {
  expect(() => opened({ keyId: "k-to" }, { snapshotId: "s1", recipients: [{ keyId: "k-to" }, { keyId: "k-x" }] })).not.toThrow();
  expect(() => opened({ keyId: "k-to" }, { snapshotId: "s1", recipients: [{ keyId: "k-x" }] })).toThrow(/not made for the target/);
  expect(() => opened(null, { snapshotId: "s1", recipients: [] })).toThrow(/not connected/);
  expect(() => opened({ keyId: "k-to" }, { error: "NO_TRUSTED_DEVICES" })).toThrow(/made no snapshot.*NO_TRUSTED_DEVICES/);
});

test("the preview counts what would change on the target", () => {
  expect(preview("s1", "ff", { cookiesSet: 3, cookiesRemoved: 1, storageSet: 4, conflicts: { cookies: 1, localStorage: 2, sessionStorage: 0 } }))
    .toEqual({ snapshotId: "s1", fingerprint: "ff", cookiesSet: 3, cookiesRemoved: 1, storageSet: 4, conflicts: 3 });
});

test("after a lost answer the queue and the audit of the bridge tell what became of the snapshot", () => {
  const row = (state: string) => [{ snapshotId: "s1", state }];
  expect(settled("s1", row("pending"), "")).toBe("pending");
  expect(settled("s1", row("claimed"), "")).toBe("claimed");
  expect(settled("s1", [], line("consumed"))).toBe("consumed");
  expect(settled("s1", [], line("apply_rolled_back"))).toBe("apply_rolled_back");
  expect(settled("s1", [], line("apply_failed"))).toBe("apply_failed");
  expect(settled("s1", [], "")).toBe("gone");
  expect(settled("s1", [], line("consumed").replace("s1", "another"))).toBe("gone");
});

test("every state says to a person whether the sign-in moved", () => {
  expect(tell("applied")).toMatch(/on the target profile now/);
  expect(tell("consumed")).toMatch(/on the target profile/);
  expect(tell("apply_failed")).toMatch(/may or may not/);
  expect(tell("pending")).toMatch(/never started/);
  expect(tell("shown")).toMatch(/Nothing changed/);
});

// The bridge: the target pairs, the source makes one snapshot, and the audit tells what the bridge did with it.
// A cut is a restart of herder in the one call that writes: the bridge went on without the answer coming back.
function world(over: { cut?: "applied" | "failed" | "claimed" | "untouched"; save?: any; apply?: any } = {}) {
  const calls: any[] = [];
  let snapshots: any[] = [{ snapshotId: "s1", state: "pending" }], audit = "", sleeps = 0;
  const done = (event: string) => { snapshots = []; audit = line(event); };
  const tools: Record<string, (args: any) => any> = {
    browser_account_list: args => args.browserId
      ? { paired: { browserId: args.browserId, keyId: "k-to", fingerprint: "ff" }, devices: [], snapshots }
      : { paired: null, devices: [], snapshots },
    browser_account_save: () => over.save ?? { snapshotId: "s1", recipients: [{ keyId: "k-to", fingerprint: "ff" }] },
    browser_account_apply: args => {
      if (args.dry_run) return { dryRun: true, applied: false, cookiesSet: 2, cookiesRemoved: 0, storageSet: 1, conflicts: { cookies: 0, localStorage: 1, sessionStorage: 0 } };
      if (over.cut === "claimed") snapshots = [{ snapshotId: "s1", state: "claimed" }];
      else if (over.cut !== "untouched") done(over.cut === "failed" ? "apply_failed" : "consumed");
      if (over.cut) throw Error("workflow_call_cut: herder stopped");
      return over.apply ?? { dryRun: false, applied: true, status: "applied" };
    },
  };
  vi.stubGlobal("mcp", async (target: string, name: string, args: any, options?: any) => {
    calls.push({ target, name, args, onCut: options?.onCut });
    return tools[name](args);
  });
  vi.stubGlobal("sleep", async () => { sleeps++; if (over.cut === "claimed") done("consumed"); });
  const auditPath = "/var/lib/bezbrowser/test/state/account-transfer/audit.jsonl";
  const auditReads: string[][] = [];
  vi.stubGlobal("exec", async ({ argv }: { argv: string[] }) => {
    if (argv[0] === "/bin/sh") return { exitCode: 0, stdout: auditPath };
    auditReads.push(argv);
    return { exitCode: audit ? 0 : 1, stdout: audit };
  });
  return { calls, auditReads, auditPath, slept: () => sleeps };
}
const real = (calls: any[]) => calls.filter(c => c.name === "browser_account_apply" && !c.args.dry_run);

test("a move is shown: the target is paired, the source saves, the target looks, and nothing is applied", async () => {
  const { calls } = world();
  expect(await main(asked)).toEqual({
    preview: { snapshotId: "s1", fingerprint: "ff", cookiesSet: 2, cookiesRemoved: 0, storageSet: 1, conflicts: 1 },
    state: "shown", said: tell("shown"),
  });
  expect(calls.map(c => [c.name, c.args, c.onCut])).toEqual([
    ["browser_account_list", { browserId: "b" }, "repeat"],
    ["browser_account_save", { browserId: "a", origin: "https://chatgpt.com" }, "repeat"],
    ["browser_account_apply", { snapshot_id: "s1", target_profile: "b", dry_run: true }, "repeat"],
  ]);
  expect(calls.every(c => c.target === "mcp:shell:server-100:bezbrowser")).toBe(true);
});

test("a move with apply writes once and answers from what the target said", async () => {
  const { calls } = world();
  expect(await main({ ...asked, apply: true })).toEqual({ preview: expect.anything(), state: "applied", said: tell("applied") });
  expect(real(calls)).toEqual([{ target: "mcp:shell:server-100:bezbrowser", name: "browser_account_apply", args: { snapshot_id: "s1", target_profile: "b", dry_run: false }, onCut: "throw" }]);
});

test("a move cut by a restart is read back from the bridge and never sent twice", async () => {
  const { calls, auditReads, auditPath, slept } = world({ cut: "applied" });
  expect(await main({ ...asked, apply: true })).toMatchObject({ state: "consumed", said: tell("consumed") });
  expect(real(calls)).toHaveLength(1);
  expect(calls.at(-1)).toMatchObject({ name: "browser_account_list", args: {}, onCut: "repeat" });
  expect(slept()).toBe(0);
  expect(auditReads).toEqual([["grep", "-h", "-F", "s1", auditPath]]);
});

test("a snapshot the bridge is still applying is waited for, and one it never claimed is not a move", async () => {
  const busy = world({ cut: "claimed" });
  expect(await main({ ...asked, apply: true })).toMatchObject({ state: "consumed" });
  expect(busy.slept()).toBe(1);
  expect(real(busy.calls)).toHaveLength(1);

  const idle = world({ cut: "untouched" });
  expect(await main({ ...asked, apply: true })).toMatchObject({ state: "pending", said: tell("pending") });
  expect(idle.slept()).toBe(0);
});

test("a snapshot the bridge spent without the answer of the target is not called a move", async () => {
  const { calls } = world({ cut: "failed" });
  expect(await main({ ...asked, apply: true })).toMatchObject({ state: "apply_failed" });
  expect(real(calls)).toHaveLength(1);
});

test("an incomplete apply and a snapshot not made for the target are errors of the bridge, and no second write follows", async () => {
  const rolled = world({ apply: { dryRun: false, applied: false, status: "rolled_back" } });
  await expect(main({ ...asked, apply: true })).rejects.toThrow(/did not apply the snapshot.*rolled_back/);
  expect(real(rolled.calls)).toHaveLength(1);

  const other = world({ save: { snapshotId: "s1", recipients: [{ keyId: "k-x" }] } });
  await expect(main({ ...asked, apply: true })).rejects.toThrow(/not made for the target/);
  expect(other.calls.map(c => c.name)).toEqual(["browser_account_list", "browser_account_save"]);
});
