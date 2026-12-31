import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, lstatSync, lutimesSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, test, vi } from "vitest";
import main, { decide, itemText, lookAgain, nextBatch, nextLetter, question, slug, sort, tool, topicOf, waiting, type Judged, type Row, type Work } from "../crates/herder/workflows/worktree-sweep.js";

afterEach(() => vi.unstubAllGlobals());

const origin = "megamen32/origin.git", hour = 3600000, day = 24 * hour;
const row: Row = { path: "/h/w", common: "/h/p/.git", entry: "/h/p/.git/worktrees/w", head: "abc", branch: "b", gone: false, locked: false, error: "", used: "", inner: "",
  submodules: "", quietH: 100, changed: 0, hollow: false, extras: [], extraBytes: 0, unpushed: false };

test.each([
  ["a clean pushed one", {}, "drop", "everything is pushed"],
  ["commits on a local branch survive the folder", { unpushed: true }, "drop", "commits stay in the branch"],
  ["commits without a branch", { unpushed: true, branch: "" }, "save", "commits without a branch"],
  ["changed files", { changed: 2 }, "save", "files that are not in git"],
  ["a file git ignores that nothing rebuilds", { extras: [".env"], extraBytes: 10 }, "save", "files that are not in git"],
  ["a folder that is gone", { gone: true }, "drop", "folder is gone already"],
  ["locked", { locked: true }, "keep", "locked"],
  ["a service runs from it", { used: "a process", changed: 1 }, "keep", "in use"],
  ["touched yesterday", { quietH: 20 }, "keep", "still in work"],
  ["a clone inside", { inner: "/h/w/x" }, "keep", "another repository inside"],
  ["a submodule with own work", { submodules: "lib" }, "keep", "unsaved work in a submodule"],
  ["too much outside git", { changed: 1, extraBytes: 1e9 }, "keep", "large files outside git"],
  ["unreadable", { error: "x" }, "keep", "cannot be read: x"],
] as [string, Partial<Row>, string, string][])("%s", (_, over, act, why) => expect(decide({ ...row, ...over })).toEqual({ act, why }));

test("a kept one is looked at again later", () => {
  expect([lookAgain("in use", 0), lookAgain("locked", 0)]).toEqual([day, 3 * day]);
  expect(waiting({ a: { until: 5, why: "" }, b: { until: 9, why: "" } }, 6)).toEqual({ b: { until: 9, why: "" } });
});

const work = (name: string, more: Partial<Work> = {}): Work => ({ ref: `refs/archive/worktrees/1-${name}-abc`, commit: `c-${name}`, common: "/h/p/.git",
  folder: "/h/p", remote: true, path: `/w/${name}`, branch: name, ...more });
const judged = (one: Work, verdict: Judged["verdict"], secrets = false): Judged => ({ ref: one.ref, verdict, title: `T ${one.branch}`, purpose: "p", done: "d", missing: "m", secrets });

test("one chat reads the works of one repository, at most six", () => {
  const queue = [work("a"), work("x", { common: "/h/q/.git" }), ...["b", "c", "d", "e", "f", "g"].map(name => work(name))];
  expect(nextBatch(queue).map(one => one.branch)).toEqual(["a", "b", "c", "d", "e", "f"]);
  expect(nextBatch([])).toEqual([]);
  const prompt = question([work("a")]);
  expect(prompt).toContain("commit c-a, branch a, folder was /w/a");
  expect(prompt).toContain('goal_list with {"topic":"p"}');
});

test("useful and unclear work is told, useless only noted, an unread one is asked again and then told as unclear", () => {
  const [a, b, c, d] = [work("a"), work("b"), work("c"), work("d", { tries: 1 })];
  const said = sort([a, b, c, d], [judged(a, "useful"), judged(b, "useless")]);
  expect(said.tell.map(one => [one.work.branch, one.said.verdict])).toEqual([["a", "useful"], ["d", "unclear"]]);
  expect(said.useless).toEqual([{ ref: b.ref, proof: "d" }]);
  expect(said.again).toEqual([{ ...c, tries: 1 }]);
});

test("a coordinator hears once a day, the next project meanwhile", () => {
  const told = (name: string, more: Partial<Work> = {}) => ({ work: work(name, more), said: judged(work(name), "useful") });
  const ready = [told("a"), told("q", { folder: "/h/q" }), ...Array.from({ length: 9 }, (_, n) => told(`b${n}`))], time = 5 * day;
  expect(nextLetter(ready, {}, time)).toHaveLength(8);
  expect(nextLetter(ready, { "/h/p": time - hour }, time).map(one => one.work.branch)).toEqual(["q"]);
  expect(nextLetter(ready, { "/h/p": time - hour, "/h/q": time }, time)).toEqual([]);
});

test("the item says where the work is, and that a secret kept it from GitHub", () => {
  const text = itemText([{ work: work("a"), said: judged(work("a"), "useful"), pushed: true }, { work: work("B_1"), said: judged(work("B_1"), "unclear", true), pushed: false }]);
  expect(text).toContain("branch leftover/1-a-abc on origin");
  expect(text).toContain("only on server-100, /h/p, commit c-B_1; not pushed, look for secrets first");
  expect(slug(work("B_1"))).toBe("1-b-1-abc");
});

// One real path: git and the tool in a folder of its own, herder and the model are stand-ins.
function world() {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "worktree-sweep-"))), repo = join(home, "code", "app"), at = (name: string) => join(home, "w", name);
  const env = { ...process.env, HOME: home, GIT_CONFIG_GLOBAL: join(home, ".gitconfig"), GIT_CONFIG_NOSYSTEM: "1" };
  const git = (cwd: string, ...args: string[]) => execFileSync("git", ["-C", cwd, ...args], { env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
  writeFileSync(join(home, ".gitconfig"), "[user]\nname=t\nemail=t@t\n[init]\ndefaultBranch=main\n");
  execFileSync("git", ["init", "-q", "--bare", join(home, origin)], { env });
  mkdirSync(repo, { recursive: true });
  git(repo, "init", "-q");
  writeFileSync(join(repo, "a.txt"), "one\n");
  writeFileSync(join(repo, "gone.txt"), "x\n");
  writeFileSync(join(repo, ".gitignore"), ".env\nnode_modules\n");
  git(repo, "add", "-A"); git(repo, "commit", "-qm", "first");
  git(repo, "remote", "add", "origin", join(home, origin));
  git(repo, "push", "-qu", "origin", "main"); git(repo, "remote", "set-head", "origin", "main");
  const add = (name: string) => { git(repo, "worktree", "add", "-q", "-b", name, at(name)); return at(name); };
  // Only Node's own calls: sed and touch of a Mac take other options, so there nothing grew older.
  const age = (path: string) => {
    const entries = join(repo, ".git", "worktrees"), then = Math.floor(Date.now() / 1000) - 10 * 86400;
    const logs = readdirSync(entries).map(name => join(entries, name, "logs", "HEAD")).filter(log => existsSync(log));
    logs.forEach(log => writeFileSync(log, readFileSync(log, "utf8").replace(/> \d+ /g, `> ${then} `)));
    const below = (top: string): string[] => [top, ...(lstatSync(top).isDirectory() ? readdirSync(top).flatMap(name => below(join(top, name))) : [])];
    [path, entries].flatMap(below).forEach(one => lutimesSync(one, then, then));
    logs.forEach(log => utimesSync(log, new Date(), new Date()));
  };
  const saved = new Map<string, any>(), items: any[] = [], asked: string[] = [], routes: any[] = [];
  let answer = (text: string): unknown => ({ works: [...text.matchAll(/ref (\S+):/g)].map(found => ({ ...judged(work("x"), "useful"), ref: found[1] })) });
  vi.stubGlobal("state", { get: async (key: string) => structuredClone(saved.get(key) ?? null), set: async (key: string, value: any) => void saved.set(key, structuredClone(value)) });
  vi.stubGlobal("now", async () => Date.now());
  vi.stubGlobal("report", async () => null);
  vi.stubGlobal("retry", async (_: number, act: any) => act(1));
  vi.stubGlobal("herder", async (_: string, args: any) => void items.push(args));
  vi.stubGlobal("ask", async (text: string, options: any) => { asked.push(text); routes.push(options.route); return answer(text); });
  vi.stubGlobal("exec", async ({ argv, stdin }: any) => {
    const script = argv[2].replace("export HOME=~\n", "").replace("/usr/bin/python3", "python3");
    // Units, containers and pods of the machine that runs the test are not part of it.
    const quietTool = argv[4].replace("/usr/bin/docker", "/none").replace("/usr/local/bin/kubectl", "/none");
    const r = spawnSync(argv[0], ["-c", script, argv[3], quietTool, argv[5]], { env, input: stdin, encoding: "utf8" });
    return { exitCode: r.status, stdout: r.stdout, stderr: r.stderr, timedOut: false, truncated: false };
  });
  return { home, repo, at, git, add, age, saved, items, asked, routes, say: (next: typeof answer) => { answer = next; }, end: () => rmSync(home, { recursive: true, force: true }) };
}

test.each([
  ["/h/ServersAdministartion", "ServersAdministartion", "serversadministartion"],
  ["/h/p/agent-herder-deploy-484", "agent-herder", "agent-herder"],
  ["/h/p/omniroute-zcode", "OmniRoute", "omniroute"],
  ["/h/apps/vpn-panel", "vpn-panel-private", "vpn-panel"],
  ["/h/bezvpn.zxdE1c/repo", "vpn-panel-private", "vpn-panel-private"],
  ["/h/p/lhc check", "", "lhc-check"],
])("the item of %s goes to its project", (folder, repo, topic) => expect(topicOf({ folder, repo })).toBe(topic));

test("a long answer is shortened to whole rows, so one run never blocks the next", () => {
  const pure = `${tool.slice(0, tool.lastIndexOf("want = "))}\nprint(json.dumps([len(fitting(["x" * 98] * 9, room)) for room in (99, 250, 5000)]))`;
  expect(JSON.parse(execFileSync("python3", ["-c", pure], { encoding: "utf8" }))).toEqual([0, 2, 9]);
});

test("what is only in the folder goes into git, then the folder goes, and unfinished work reaches the coordinator", { timeout: 60000 }, async () => {
  const w = world();
  try {
    const dirty = w.add("dirty");
    writeFileSync(join(dirty, "a.txt"), "two\n"); writeFileSync(join(dirty, "new file.txt"), "new\n"); writeFileSync(join(dirty, ".env"), "KEY=1\n");
    rmSync(join(dirty, "gone.txt"));
    mkdirSync(join(dirty, "node_modules")); writeFileSync(join(dirty, "node_modules", "x.js"), "x");
    const clean = w.add("clean"), local = w.add("local"), linked = w.add("linked"), locked = w.add("locked"), nested = w.add("nested");
    writeFileSync(join(local, "b.txt"), "b\n"); w.git(local, "add", "-A"); w.git(local, "commit", "-qm", "work");
    const head = w.git(local, "rev-parse", "HEAD");
    const gone = w.add("gone"); rmSync(gone, { recursive: true });
    mkdirSync(join(nested, "clone")); w.git(join(nested, "clone"), "init", "-q");
    symlinkSync(linked, join(w.home, "service")); w.git(w.repo, "worktree", "lock", locked);
    const edited = w.add("edited"), hidden = join(edited, "conf", ".env"); mkdirSync(join(edited, "conf")); writeFileSync(hidden, "KEY=1\n");
    w.age(join(w.home, "w"));
    writeFileSync(hidden, "KEY=2\n"); // somebody works there, though git sees no change
    const fresh = w.add("fresh");

    const plan = (await main({ preview: true }) as any).plan;
    expect(plan[dirty]).toBe("save: files that are not in git");
    expect(existsSync(dirty)).toBe(true);
    expect([...w.saved, ...w.items]).toEqual([]);

    const reviewRoute = [
      { instance: "test-primary", model: "test-model", retries: 2 },
      { instance: "test-fallback", retries: 2 },
    ];
    w.saved.set("reviewRoute", reviewRoute);
    const said = await main() as any;
    expect(said.stays).toEqual({ [linked]: "in use", [locked]: "locked", [nested]: "another repository inside", [edited]: "still in work" });
    expect(said.removed.sort()).toEqual([clean, dirty, gone, local].sort());
    expect([dirty, clean, local].map(existsSync)).toEqual([false, false, false]);
    expect([fresh, linked, locked, nested].map(existsSync)).toEqual([true, true, true, true]);

    // Everything comes back the way the header says, the file git ignores included.
    const ref = said.saved[dirty];
    w.git(w.repo, "worktree", "add", dirty, "dirty"); w.git(dirty, "restore", `--source=${ref}`, "--worktree", ".");
    expect(["a.txt", "new file.txt", ".env"].map(name => readFileSync(join(dirty, name), "utf8"))).toEqual(["two\n", "new\n", "KEY=1\n"]);
    expect(existsSync(join(dirty, "gone.txt"))).toBe(false);
    expect(w.git(w.repo, "ls-tree", "-r", "--name-only", ref)).not.toContain("node_modules");
    expect(w.git(w.repo, "rev-parse", "local")).toBe(head);

    // The configured route reads both works in their repository.
    expect(w.routes).toEqual([[...reviewRoute.map(place => ({ ...place, cwd: w.repo }))]]);
    expect(w.items).toMatchObject([{ topic: "app", state: "open", needsOwner: true, text: expect.stringContaining("on origin") }]);
    const branches = w.git(join(w.home, origin), "for-each-ref", "--format=%(refname:short)", "refs/heads/leftover").split("\n");
    expect(branches).toHaveLength(2);
    for (const name of branches) expect(w.git(join(w.home, origin), "ls-tree", "-r", "--name-only", name)).not.toContain(".env");
    expect(w.saved.get("works")).toEqual([]);
  } finally { w.end(); }
});

test("a run that breaks off after the folder went still tells of the work", { timeout: 60000 }, async () => {
  const w = world();
  try {
    const cut = w.add("cut"), half = w.add("half");
    for (const path of [cut, half]) writeFileSync(join(path, "f.txt"), "f\n");
    writeFileSync(join(cut, ".env"), "KEY=1\n"); w.age(join(w.home, "w"));
    const set = (globalThis as any).state.set;
    w.say(() => { throw Error("no limits"); });
    // The answer of the first try never arrives; one folder went, the other came back to life half way.
    vi.stubGlobal("state", { ...(globalThis as any).state, set: async (key: string, value: any) => { if (key === "works") throw Error("herder stopped"); await set(key, value); } });
    await expect(main()).rejects.toThrow("herder stopped");
    const batch = w.saved.get("batch");
    expect([existsSync(cut), existsSync(half), batch.rows.length]).toEqual([false, false, 2]);
    vi.stubGlobal("state", { ...(globalThis as any).state, set });
    w.git(w.repo, "worktree", "add", "-q", half, "half");

    const said = await main() as any;
    const works: Work[] = w.saved.get("works");
    expect(works.map(work => work.path).sort()).toEqual([cut, half]);
    expect([said.removed, said.stays, w.saved.get("batch").rows, existsSync(half)]).toEqual([[cut], { [half]: "failed: broke off" }, [], true]);
    for (const work of works) expect(w.git(w.repo, "ls-tree", "-r", "--name-only", work.commit).split("\n")).toEqual([".gitignore", "a.txt", "f.txt", "gone.txt"]);
  } finally { w.end(); }
});

test("a worktree moved to another disk behind a link goes too, a sparse one is saved, and their work is told", { timeout: 60000 }, async () => {
  const w = world();
  try {
    const linked = w.add("linked"), real = join(w.home, "disk", "linked"), sparse = w.add("sparse");
    writeFileSync(join(linked, "l.txt"), "l\n");
    mkdirSync(join(w.home, "disk")); renameSync(linked, real); symlinkSync(real, linked);
    w.git(sparse, "sparse-checkout", "set", "--no-cone", "/a.txt"); writeFileSync(join(sparse, "s.txt"), "s\n");
    w.age(join(w.home, "w")); w.age(join(w.home, "disk"));
    w.say(() => { throw Error("no limits"); });
    const said = await main() as any;
    expect([said.stays, said.removed.sort()]).toEqual([{}, [linked, sparse]]);
    expect([linked, real, sparse].map(path => existsSync(path))).toEqual([false, false, false]);
    expect(w.saved.get("works").map((work: Work) => work.branch).sort()).toEqual(["linked", "sparse"]);
    expect(w.git(w.repo, "ls-tree", "-r", "--name-only", said.saved[sparse]).split("\n")).toEqual([".gitignore", "a.txt", "gone.txt", "s.txt"]);
  } finally { w.end(); }
});

test("work that main has already is not read again, and a silent model loses nothing", { timeout: 60000 }, async () => {
  const w = world();
  try {
    const landed = w.add("landed");
    writeFileSync(join(landed, "c.txt"), "c\n"); w.git(landed, "add", "-A"); w.git(landed, "commit", "-qm", "c");
    writeFileSync(join(w.repo, "c.txt"), "c\n"); w.git(w.repo, "add", "-A"); w.git(w.repo, "commit", "-qm", "squashed"); w.git(w.repo, "push", "-q");
    w.age(join(w.home, "w"));
    await main();
    expect([existsSync(landed), w.asked.length]).toEqual([false, 0]);

    // An emptied folder is no change; the one new file in another still counts, without the deletions around it.
    const empty = w.add("empty"), left = w.add("left"), wipe = (path: string) => ["a.txt", "gone.txt", ".gitignore"].forEach(name => rmSync(join(path, name)));
    wipe(empty); wipe(left); writeFileSync(join(left, "a new.txt"), "n\n"); w.age(join(w.home, "w"));
    w.say(() => ({ works: [] }));
    const said = await main() as any;
    expect([existsSync(empty), existsSync(left), Object.keys(said.saved)]).toEqual([false, false, [left]]);
    expect(w.git(w.repo, "ls-tree", "-r", "--name-only", said.saved[left]).split("\n")).toEqual([".gitignore", "a new.txt", "a.txt", "c.txt", "gone.txt"]);
    for (const name of ["works", "ready"]) w.saved.set(name, []);
    w.saved.set("last", {}); w.items.length = 0; w.asked.length = 0;

    const lost = w.add("lost");
    writeFileSync(join(lost, "d.txt"), "d\n"); w.age(join(w.home, "w"));
    w.say(() => { throw Error("no limits"); });
    await main();
    expect([existsSync(lost), w.items.length, w.saved.get("works").length]).toEqual([false, 0, 1]);
    await main();
    expect(w.items).toHaveLength(1);
    expect(w.items[0].text).toContain("only on server-100");

    // A repository of somebody else gets no branch, the item names the saved state.
    const theirs = join(w.home, "theirs.git"), foreign = w.add("foreign");
    w.git(w.home, "clone", "-q", "--bare", join(w.home, origin), theirs); w.git(w.repo, "remote", "set-url", "origin", theirs);
    writeFileSync(join(foreign, "e.txt"), "e\n"); w.age(join(w.home, "w")); w.saved.set("last", {});
    w.say(text => ({ works: [...text.matchAll(/ref (\S+):/g)].map(found => ({ ...judged(work("x"), "useful"), ref: found[1] })) }));
    await main();
    expect(w.items).toHaveLength(2);
    expect(w.items[1].text).toContain("only on server-100");
    expect(w.git(theirs, "branch", "--list", "leftover/*")).toBe("");
  } finally { w.end(); }
});
