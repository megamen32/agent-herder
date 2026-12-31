import { addCopyPlan, blockedByCopies, copyPlanProblem, emptyDraft, reservedByCopies, undoCopyPlan } from "../src/web-ui/disks/copy-plan.js";
import { applyReceipt, matchesReceipt, maxDecisions, updateDraft, type Batch } from "../src/web-ui/disks/review-model.js";
import { expect, test } from "vitest";
import { comparablePath, copyDestination, copyLabels, knownCopyInLevel, newestCopy, type CopyGroup } from "../src/web-ui/disks/copies-model.js";
import {
  type DiskItem, type Folder, candidateKind, diskProblem, diskUrl, idle, kindOf, listAction,
  mapItems, nameOf, parentOf, rectangles, share, size, sortedItems,
} from "../src/web-ui/disks/model.js";

const file: DiskItem = { path: "/fixture/a zip.tar", gib: 20, idle_days: 11, dir: false };
const dir: DiskItem = { path: "/fixture/target", gib: 50, idle_days: 1 };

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
  const draft = { decisions: unrelated, copyPlans: [] };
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
  const draft = { decisions: [{ path: "/workspace", action: "remove" as const }], copyPlans: [] };
  expect(copyPlanProblem(emptyDraft, { ...plan, remove: [plan.keep] })).toMatch(/Выберите/);
  expect(copyPlanProblem(emptyDraft, { ...plan, remove: [] })).toMatch(/Выберите/);
  expect(copyPlanProblem(draft, plan)).toMatch(/Сначала отмените/);
  expect(addCopyPlan(draft, plan)).toBe(draft);
  expect(copyPlanProblem({ copyPlans: [], decisions: Array.from({ length: maxDecisions - 1 },
    (_, i) => ({ path: "/unrelated/" + i, action: "keep" })) }, plan)).toMatch(/не поместится/);
});

test("opens only absolute file paths below the active disk on the selected machine", () => {
  const local = { host: "server-100", path: "/fixture/photos/a.mov" } as const;
  expect(comparablePath(local.path)).toBe(true);
  for (const path of ["/", "/fixture/../outside", "/fixture//a", "fixture/a", "/fixture/\0a"]) {
    expect(comparablePath(path)).toBe(false);
  }
  const disk = (root: string) => ({ measured: { root, hours_ago: 0, unreadable_folders: 0 } });
  expect(copyDestination(local, "server-100", [disk("/"), disk("/fixture")])).toEqual({
    root: "/fixture", path: "/fixture/photos", copy: local.path, focusList: true,
  });
  expect(copyDestination(local, "server-100", [disk("/"), { root: "/fixture" }])).toBeUndefined();
  expect(copyDestination(local, "server-100", [disk("/"), disk(local.path)])).toBeUndefined();
  expect(copyDestination(local, "server-100", [disk("/fix")])).toBeUndefined();
  expect(copyDestination(local, "mac-mini", [disk("/")])).toBeUndefined();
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
