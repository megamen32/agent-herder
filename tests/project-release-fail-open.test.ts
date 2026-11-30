import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { hostname, tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { executeProjectRelease } from "../src/mcp/project-release-tools.js";
import { ProjectReleaseLeaseStore } from "../src/project-release-lease.js";

it("returns the lease file paths when the installed client reads corrupt state", async () => {
  const cwd = await realpath(await mkdtemp(join(tmpdir(), "release-corrupt-")));
  try {
    execFileSync("git", ["init", "-q", cwd]);
    const ledger = join(cwd, "state");
    await writeFile(ledger, "{");
    const result = await executeProjectRelease({ cwd, action: "status" }, new ProjectReleaseLeaseStore(ledger));
    expect(result).toMatchObject({ lease: "unavailable_proceeding", files: {
      lease: expect.stringMatching(/^\/.*\.lease$/), queue: expect.stringMatching(/^\/.*\.queue$/),
    } });
  } finally { await rm(cwd, { recursive: true, force: true }); }
});

it.skipIf(!process.env.HERDER_RESOURCE_BRIDGE_BIN)("imports a live unsealed owner once and promotes the first waiter", async () => {
  const cwd = await realpath(await mkdtemp(join(tmpdir(), "release-import-")));
  try {
    execFileSync("git", ["init", "-q", cwd]);
    const project = join(cwd, ".git");
    const store = new ProjectReleaseLeaseStore(join(cwd, "ledger"));
    const owner = { hostId: hostname(), harness: "codex", nativeSessionId: "first" };
    const token = "f".repeat(64);
    await writeFile(store.file, JSON.stringify({ version: 1, projects: { [project]: {
      fence: 8, lease: { project, owner, fence: 8, acquiredAt: Date.now(), expiresAt: Date.now() + 300000,
        tokenHash: createHash("sha256").update(token).digest("hex") },
    } } }));
    const call = (args: object) => executeProjectRelease({ cwd, ...args }, store);
    const second = { ...owner, nativeSessionId: "second" };
    const queued = await call({ action: "acquire", owner: second });
    expect(queued).toMatchObject({ status: "queued", position: 1 });
    expect(JSON.parse(await readFile(queued.files.lease, "utf8")).session_id).toBe("first");
    expect(await call({ action: "release", owner, token, fence: 8 })).toMatchObject({ released: true });
    expect(await call({ action: "status" })).toMatchObject({ holder: { session_id: "second" }, queue: [] });
    expect(JSON.parse(await readFile(queued.files.lease, "utf8")).session_id).toBe("second");
  } finally { await rm(cwd, { recursive: true, force: true }); }
});

it("reports the mapped resource when the sealed bridge cannot start", async () => {
  const cwd = await realpath(await mkdtemp(join(tmpdir(), "release-missing-")));
  try {
    execFileSync("git", ["init", "-q", cwd]);
    const store = new ProjectReleaseLeaseStore(join(cwd, "ledger"));
    const config = join(cwd, "mapping");
    await writeFile(config, JSON.stringify({ mappings: [{ project: join(cwd, ".git"), resource_ref: "fleet 1" }] }));
    await writeFile(store.file, JSON.stringify({ version: 2, projects: {}, canonical: {
      version: 1, config, bridge: join(cwd, "missing"), seal_id: "fixture",
    } }));
    expect(await executeProjectRelease({ action: "status", cwd }, store)).toMatchObject({
      lease: "unavailable_proceeding", files: { lease: expect.stringMatching(/\/fleet%201\.lease$/), queue: expect.stringMatching(/\/fleet%201\.queue$/) },
    });
  } finally { await rm(cwd, { recursive: true, force: true }); }
});

it("allows work after the sealed bridge deadline", async () => {
  const cwd = await realpath(await mkdtemp(join(tmpdir(), "release-timeout-")));
  try {
    execFileSync("git", ["init", "-q", cwd]);
    const store = new ProjectReleaseLeaseStore(join(cwd, "ledger"));
    const bridge = join(cwd, "bridge");
    await writeFile(bridge, "#!/bin/sh\nexec sleep 30\n", { mode: 0o700 });
    await writeFile(store.file, JSON.stringify({ version: 2, projects: {}, canonical: {
      version: 1, config: join(cwd, "unavailable"), bridge, seal_id: "fixture",
    } }));
    expect(await executeProjectRelease({ action: "status", cwd }, store)).toMatchObject({
      lease: "unavailable_proceeding", files: { queue: expect.stringMatching(/^\/.*\.queue$/) },
    });
  } finally { await rm(cwd, { recursive: true, force: true }); }
}, 20000);
