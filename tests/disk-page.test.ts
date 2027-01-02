import { addCopyPlan, blockedByCopies, copyPlanProblem, emptyDraft, markDecision, reservedByCopies, undoCopyPlan } from "../src/web-ui/disks/copy-plan.js";
import { applyReceipt, containsPath, matchesReceipt, maxDecisions, previewSizes, updateDraft, type Batch, type Decision, type Measurement } from "../src/web-ui/disks/review-model.js";
import { expect, test } from "vitest";
import { copyLabels, copyScopes, knownCopyInLevel, newestCopy, type CopyGroup } from "../src/web-ui/disks/copies-model.js";
import { comparablePath, resolveEntry, snapshotDestination } from "../src/web-ui/disks/location.js";
import {
  type DiskItem, type Folder, appendFolderPage, coverageWarnings, oldestAge, candidateKind, diskProblem, diskUrl, idle, kindOf, listAction,
  mapItems, nameOf, parentOf, rectangles, share, size, sortedItems,
} from "../src/web-ui/disks/model.js";
import { snapshotWarnings } from "../src/web-ui/disks/snapshot-warnings.js";

const file: DiskItem = { path: "/fixture/a zip.tar", gib: 20, idle_days: 11, dir: false };
const dir: DiskItem = { path: "/fixture/target", gib: 50, idle_days: 1 };
const measurement = (gib: number, root = "/"): Measurement => ({ root, gib });

test("sorts by size without mutating the snapshot and only walks up inside the disk", () => {
  const snapshot: Folder = { path: "/fixture", gib: 100, other_gib: 30, children: [file, dir] };
  expect(sortedItems(snapshot)).toEqual([dir, file]);
  expect(snapshot.children).toEqual([file, dir]);
  expect(nameOf(file.path)).toBe("a zip.tar");
  expect(nameOf("/")).toBe("/");
  expect(parentOf(dir.path, snapshot.path)).toBe("/fixture");
  expect(parentOf("/fixture", "/fixture")).toBeUndefined();
  expect(parentOf("/fixture2/a", "/fixture")).toBeUndefined();
  expect(parentOf("/fixture", "/")).toBe("/");
});

test("shows positive in-use measurements and distinct paths with unsaved work", () => {
  expect(snapshotWarnings({ groups: [], in_use_gib: 25 / 1024, unsaved_work: [dir, dir] })).toEqual({
    active: "25 МиБ занимали файлы и папки, которые использовались на момент снимка.",
    work: [dir.path],
  });
  expect(snapshotWarnings({ groups: [], in_use_gib: 0 })).toEqual({ active: undefined, work: [] });
  expect(snapshotWarnings(undefined)).toEqual({ active: undefined, work: [] });
});

test("groups snapshot candidates without guessing equality or treating backups as safe to remove", () => {
  expect(candidateKind("old_copy")).toBe("archive");
  expect(candidateKind("worktree")).toBe("git");
  expect(candidateKind("dependencies")).toBe("build");
  expect(kindOf(dir.path, [{ kind: "cache", items: [dir] }])).toBe("cache");
  expect(kindOf(dir.path, [])).toBe("build");
  expect(kindOf(file.path, [])).toBe("archive");
  expect(kindOf("/fixture/movie.mp4", [])).toBe("media");
  expect(kindOf("/fixture/doc.txt", [])).toBe("personal");
});

test("lays out the displayed items and remainder with proportional, non-overlapping areas", () => {
  const rects = rectangles(mapItems([dir, file], 30, []));
  expect(rects.map(rect => [rect.kind, rect.gib])).toEqual([["build", 50], ["archive", 20], ["other", 30]]);
  expect(rectangles([])).toEqual([]);
  const area = 100 * 72;
  for (const rect of rects) {
    expect(rect.width * rect.height).toBeCloseTo(area * rect.gib / 100);
    expect(rect.x + rect.width).toBeLessThanOrEqual(100);
    expect(rect.y + rect.height).toBeLessThanOrEqual(72);
    for (const other of rects.filter(next => next !== rect)) {
      expect(rect.x + rect.width <= other.x || other.x + other.width <= rect.x
        || rect.y + rect.height <= other.y || other.y + other.height <= rect.y).toBe(true);
    }
  }
  const many = Array.from({ length: 22 }, (_, i) => ({ ...file, path: `/fixture/${i}`, gib: 1 }));
  expect(mapItems(many, 2, []).at(-1)).toEqual({ kind: "other", gib: 6 });
});

test("keeps keyboard selection in the list and only opens a possible folder", () => {
  expect(listAction("ArrowDown", [dir, file])).toEqual({ focus: dir.path });
  expect(listAction("ArrowDown", [dir, file], dir.path)).toEqual({ focus: file.path });
  expect(listAction("ArrowRight", [dir, file], dir.path)).toEqual({ open: dir.path });
  expect(listAction("ArrowRight", [dir, file], file.path)).toBeUndefined();
  expect(listAction("ArrowLeft", [])).toEqual({ up: true });
  expect(listAction("Tab", [dir, file], file.path)).toBeUndefined();
});

test("formats snapshot values in Russian and sends a literal path through the query string", () => {
  expect(size(1.5)).toBe("1,5 ГиБ");
  expect(size(0.5)).toBe("512 МиБ");
  expect(size(0)).toBe("< 0,01 ГиБ");
  expect(share(10, 0)).toBe(0);
  expect(share(10, 40)).toBe(25);
  expect(share(41, 40)).toBe(100);
  expect([idle(0), idle(1), idle(2), idle(11), idle(21)]).toEqual(["меньше дня", "1 день", "2 дня", "11 дней", "21 день"]);
  const url = new URL(diskUrl("server-100", "/a?b#%"), "https://example.test");
  expect(url.pathname).toBe("/api/disks");
  expect(url.searchParams.get("host")).toBe("server-100");
  expect(url.searchParams.get("path")).toBe("/a?b#%");
  expect(diskProblem(new Error("disk_snapshot_unavailable"))).toBe("Снимок этой машины пока недоступен.");
  expect(diskProblem(new Error("disk_review_unavailable"))).toContain("предложения");
  expect(diskProblem(new Error("Private folder /example"))).not.toContain("/example");
});

test("keeps one draft decision per exact path, and removing a mark writes nothing", () => {
  const draft = updateDraft([], "/work/a", "move");
  expect(updateDraft(draft, "/work/a", "remove")).toEqual([{ path: "/work/a", action: "remove" }]);
  expect(updateDraft(draft, "/work/a", undefined)).toEqual([]);
  const full = Array.from({ length: maxDecisions }, (_, i) => ({ path: "/work/" + i, action: "keep" as const }));
  expect(updateDraft(full, "/other", "keep")).toBe(full);
  expect(updateDraft(full, "/work/0", "move")).toHaveLength(maxDecisions);
});

test("uses a matching batch receipt and suppresses only kept proposals on that machine", () => {
  const batch: Batch = { host: "server-100", id: "test", decisions: [
    { path: "/work/a", action: "keep" }, { path: "/work/b", action: "move" },
  ] };
  expect(matchesReceipt(batch, batch)).toBe(true);
  expect(matchesReceipt(batch, null)).toBe(false);
  expect(matchesReceipt(batch, { ...batch, host: "mac-mini" })).toBe(false);
  expect(matchesReceipt(batch, { ...batch, decisions: batch.decisions.slice(0, 1) })).toBe(false);
  expect(matchesReceipt(batch, { ...batch, decisions: [...batch.decisions].reverse() })).toBe(false);
  const review = applyReceipt({
    receipt: null, batches: [batch], proposals: [
      { host: "server-100", path: "/work/a", reason: "a", advice: "a" },
      { host: "server-100", path: "/work/b", reason: "b", advice: "b" },
      { host: "mac-mini", path: "/work/a", reason: "a", advice: "a" },
    ],
  }, batch);
  expect(review.proposals.map(proposal => proposal.host + proposal.path)).toEqual(["server-100/work/b", "mac-mini/work/a"]);
  expect(review.batches).toEqual([batch]);
  expect(review.receipt).toEqual(batch);
});

test("plans duplicate decisions atomically and protects the kept file through parent paths", () => {
  const unrelated = [{ path: "/workspace-other", action: "move" as const }];
  const draft = markDecision(emptyDraft, unrelated[0].path, unrelated[0].action, measurement(2));
  const plan = { keep: "/workspace/a", remove: ["/workspace/b"] };
  const next = addCopyPlan(draft, plan);
  expect(next.decisions).toEqual([...unrelated,
    { path: "/workspace/a", action: "keep" }, { path: "/workspace/b", action: "remove" }]);
  expect(reservedByCopies(next, "/workspace/a")).toBe(true);
  expect(blockedByCopies(next, "/workspace/a")).toBe(true);
  expect(blockedByCopies(next, "/workspace", "remove")).toBe(true);
  expect(blockedByCopies(next, "/workspace", "move")).toBe(true);
  expect(blockedByCopies(next, "/workspace", "keep")).toBe(false);
  expect(blockedByCopies(next, "/workspace-other", "remove")).toBe(false);
  expect(addCopyPlan(next, plan)).toBe(next);
  expect(undoCopyPlan(next, "/missing")).toBe(next);
  expect(undoCopyPlan(next, plan.keep)).toEqual(draft);
});

test("rejects a duplicate plan with no survivor, a conflict, or too many marks", () => {
  const plan = { keep: "/workspace/a", remove: ["/elsewhere/b"] };
  const draft = markDecision(emptyDraft, "/workspace", "remove");
  expect(copyPlanProblem(emptyDraft, { ...plan, remove: [plan.keep] })).toMatch(/Выберите/);
  expect(copyPlanProblem(emptyDraft, { ...plan, remove: [] })).toMatch(/Выберите/);
  expect(copyPlanProblem(draft, plan)).toMatch(/Сначала отмените/);
  expect(addCopyPlan(draft, plan)).toBe(draft);
  expect(copyPlanProblem({ ...emptyDraft, decisions: Array.from({ length: maxDecisions - 1 },
    (_, i) => ({ path: "/unrelated/" + i, action: "keep" })) }, plan)).toMatch(/не поместится/);
});

test("keeps measured sizes through edits, clears them with their marks, and never measures a reserved path", () => {
  const marked = markDecision(emptyDraft, "/work/a", "remove", measurement(2));
  expect(marked.measurements.get("/work/a")?.gib).toBe(2);
  expect(markDecision(marked, "/work/a", "move").measurements.get("/work/a")?.gib).toBe(2);
  expect(markDecision(marked, "/work/a", "move", measurement(3)).measurements.get("/work/a")?.gib).toBe(3);
  expect(markDecision(marked, "/work/a").measurements.has("/work/a")).toBe(false);
  for (const invalid of [-1, NaN, Infinity, undefined]) {
    expect(markDecision(emptyDraft, "/work/a", "remove", invalid === undefined ? undefined : measurement(invalid)).measurements.has("/work/a")).toBe(false);
  }
  expect(markDecision(emptyDraft, "/work/a", "remove", measurement(0)).measurements.get("/work/a")?.gib).toBe(0);
  const copies = addCopyPlan(marked, { keep: "/work/b", remove: ["/work/c"] });
  expect(markDecision(copies, "/work", "remove", measurement(5))).toBe(copies);
  expect(copies.measurements.get("/work/a")?.gib).toBe(2);
  expect(copies.measurements.has("/work/c")).toBe(false);
});

test("preview counts only outermost marked paths and does not claim that unknown sizes are zero", () => {
  expect(containsPath("/photo", "/photo")).toBe(true);
  expect(containsPath("/", "/photo")).toBe(true);
  expect(containsPath("/photo", "/photo/x")).toBe(true);
  expect(containsPath("/photo", "/photos")).toBe(false);
  const decisions: Decision[] = [
    { path: "/photo/x", action: "move" },
    { path: "/photo", action: "remove" },
    { path: "/photos", action: "move" },
    { path: "/other", action: "remove" },
    { path: "/proposal-without-size", action: "remove" },
    { path: "/keep", action: "keep" },
  ];
  const measurements = new Map([
    ["/photo", measurement(4)], ["/photo/x", measurement(2)],
    ["/photos", measurement(3)], ["/other", measurement(1)], ["/keep", measurement(15)],
  ]);
  expect(previewSizes(decisions, measurements)).toEqual({
    rows: ["Удалить: 5 ГиБ по снимку. Без размера: 1.", "Перенести: 3 ГиБ по снимку."],
    nested: true,
  });
  expect(previewSizes(decisions, new Map())).toEqual({
    rows: ["Удалить: размер неизвестен. Без размера: 3.", "Перенести: размер неизвестен. Без размера: 2."],
    nested: false,
  });
  const mounted = new Map(measurements).set("/photo/x", measurement(2, "/photo/x"));
  expect(previewSizes(decisions, mounted)).toEqual({
    rows: ["Удалить: 5 ГиБ по снимку. Без размера: 1.", "Перенести: 5 ГиБ по снимку."],
    nested: false,
  });
  expect(previewSizes([{ path: "/keep", action: "keep" }], measurements)).toEqual({ rows: [], nested: false });
});

test("opens only absolute file paths below the active disk on the selected machine", () => {
  const local = { host: "server-100", kind: "copy", path: "/fixture/photos/a.mov" } as const;
  expect(comparablePath(local.path)).toBe(true);
  for (const path of ["/", "/fixture/../outside", "/fixture//a", "fixture/a", "/fixture/\0a"]) {
    expect(comparablePath(path)).toBe(false);
  }
  const disk = (root: string) => ({ measured: { root, hours_ago: 0, unreadable_folders: 0 } });
  expect(snapshotDestination(local, "server-100", [disk("/"), disk("/fixture")])).toEqual({
    root: "/fixture", path: "/fixture/photos", entry: { kind: "copy", path: local.path }, focusList: true,
  });
  expect(snapshotDestination(local, "server-100", [disk("/"), { root: "/fixture" }])).toBeUndefined();
  expect(snapshotDestination(local, "server-100", [disk("/"), disk(local.path)])).toBeUndefined();
  expect(snapshotDestination(local, "server-100", [disk("/fix")])).toBeUndefined();
  expect(snapshotDestination(local, "mac-mini", [disk("/")])).toBeUndefined();
});

test("locates a proposal on the deepest measured disk, or opens the proposed volume itself", () => {
  const proposal = { host: "server-100", kind: "proposal", path: dir.path } as const;
  const disk = (root: string) => ({ measured: { root, hours_ago: 0, unreadable_folders: 0 } });
  expect(snapshotDestination(proposal, proposal.host, [disk("/"), disk("/fixture")])).toEqual({
    root: "/fixture", path: "/fixture", entry: { kind: "proposal", path: dir.path }, focusList: true,
  });
  expect(snapshotDestination(proposal, proposal.host, [disk("/"), disk(dir.path)])).toEqual({
    root: dir.path, path: dir.path, focusList: true,
  });
  expect(snapshotDestination(proposal, proposal.host, [disk("/"), { root: "/fixture" }])).toBeUndefined();
});

test("resolves proposal folders but never mistakes a known directory for a matching file copy", () => {
  const directory = { ...dir, dir: true };
  expect(resolveEntry([directory], { path: dir.path, kind: "proposal" })).toEqual({ selected: dir.path });
  expect(resolveEntry([file], { path: file.path, kind: "copy" })).toEqual({ selected: file.path });
  expect(resolveEntry([directory], { path: dir.path, kind: "copy" })).toEqual({ missing: "В этой папке файла нет в снимке." });
  expect(resolveEntry([directory], { path: `${dir.path}/missing`, kind: "proposal" })).toEqual({
    missing: "В этой папке нет предложенного пути в снимке.",
  });
});

test("pairs the open folder with the pinned or typed folder, without pairing a scope with itself", () => {
  const local = { host: "server-100", path: "/workspace" } as const;
  const remote = { host: "mac-mini", path: "/workspace" } as const;
  const otherFolder = { ...local, path: "/workspace/photos" };
  expect(copyScopes(local)).toEqual([local]);
  expect(copyScopes(local, remote)).toEqual([local, remote]);
  expect(copyScopes(local, otherFolder)).toEqual([local, otherFolder]);
  expect(copyScopes(undefined, remote)).toBeUndefined();
  expect(copyScopes({ ...local, path: "/" }, remote)).toBeUndefined();
  expect(copyScopes(local, { ...local })).toBeUndefined();
  expect(copyScopes(local, { ...remote, path: "/a/../b" })).toBeUndefined();
});

test("distinguishes a sampled file from folders containing copies, without matching other machines", () => {
  const legacyFile = { ...file, dir: null };
  const items = [legacyFile, dir, { ...dir, dir: true, path: "/fixture/targets" }];
  const group: CopyGroup = { bytes_per_file: 1, members: [
    { host: "server-100", paths: [file.path] },
    { host: "server-100", paths: ["/fixture/target/example"] },
    { host: "mac-mini", paths: ["/fixture/targets/example"] },
  ] };
  expect([...copyLabels({ scopes: [], groups: [group] }, "server-100", items)])
    .toEqual([[file.path, "Копия"], [dir.path, "Есть копии"]]);
  expect(copyLabels(undefined, "server-100", items).size).toBe(0);
  expect(knownCopyInLevel(items, file.path)).toBe(legacyFile);
  expect(knownCopyInLevel([{ ...dir, dir: true }], dir.path)).toBeUndefined();
  expect(knownCopyInLevel(items, "/missing")).toBeUndefined();
  expect(copyLabels({ scopes: [], groups: [group] }, "server-100", [{ ...file, dir: true }]).size).toBe(0);
});

test("suggests the most recently changed copy only when the displayed level has comparable ages for every member", () => {
  const second = { ...file, path: "/fixture/second.tar", idle_days: file.idle_days - 1 };
  const group: CopyGroup = { bytes_per_file: 1, members: [
    { host: "server-100", paths: [file.path] },
    { host: "server-100", paths: [second.path] },
  ] };
  expect(newestCopy(group, "server-100", [file, second])).toBe(second.path);
  expect(newestCopy(group, "server-100", [file])).toBeUndefined();
  expect(newestCopy(group, "server-100", [file, { ...second, idle_days: file.idle_days }])).toBeUndefined();
  expect(newestCopy(group, "mac-mini", [file, second])).toBeUndefined();
  expect(newestCopy(group, "server-100", [file, { ...second, dir: true }])).toBeUndefined();
});

test("reads the second catalog page without inflating the size map or hiding old coverage", () => {
  const cursor = { started: "7", folder: "/fixture", after_bytes: 1, after_path: "/fixture/child-79" };
  const page: Folder = { path: "/fixture", gib: 82, other_gib: 2, next_cursor: cursor,
    children: Array.from({ length: 80 }, (_, i) => ({ path: "/fixture/child-" + i, gib: 1, idle_days: 0, dir: true })) };
  const token = new URL(diskUrl("server-100", page.path, cursor), "https://example.test").searchParams.get("cursor");
  expect(JSON.parse(token!)).toEqual(cursor);
  const immutable = new URL(diskUrl("server-100", page.path, "opaque"), "https://example.test").searchParams.get("cursor");
  expect(JSON.parse(immutable!)).toBe("opaque");
  const second: Folder = { path: page.path, gib: 82, other_gib: 81, next_cursor: null,
    children: [{ path: "/fixture/last-file", gib: 1, idle_days: 1, dir: false }] };
  const all = appendFolderPage(page, second);
  expect(all.children).toHaveLength(81);
  expect(all.other_gib).toBe(1);
  expect(mapItems(sortedItems(all), all.other_gib, []).reduce((sum, item) => sum + item.gib, 0)).toBe(82);
  expect(listAction("ArrowRight", all.children, second.children[0].path)).toBeUndefined();
  expect(() => appendFolderPage(page, page)).toThrow("disk_snapshot_changed");
  expect(() => appendFolderPage(page, { ...second, path: "/elsewhere" })).toThrow("disk_snapshot_changed");
  const old = { root: page.path, hours_ago: 0, unreadable_folders: 0, oldest_age_seconds: 691200,
    missing: { mount_boundaries: 1, entries_below_file_threshold: 2 } };
  expect(oldestAge(old)).toBe("192 ч");
  expect(coverageWarnings(old)).toEqual(["Пропущено границ других файловых систем: 1.", "Мелких записей не показано в списке: 2."]);
  expect(oldestAge({ root: "/", hours_ago: 1, unreadable_folders: 0 })).toBeUndefined();
});
