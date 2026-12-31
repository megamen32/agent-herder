import { expect, test } from "vitest";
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
