import { parentOf, type Disk, type DiskItem, type Machine } from "./model.js";

export type DiskEntry = { path: string; kind: "copy" | "proposal" };
export type DiskLocation = DiskEntry & { host: Machine };
export type ReadTarget = { path: string; select?: string; focusList?: boolean; entry?: DiskEntry };

export function comparablePath(path: string) {
  return path.startsWith("/") && !path.includes("\0")
    && path.slice(1).split("/").every(part => part && part !== "." && part !== "..");
}

export function snapshotDestination(location: DiskLocation, host: Machine, disks: Disk[]): (ReadTarget & { root: string }) | undefined {
  const { path, kind } = location;
  if (location.host !== host || !comparablePath(path)) return;
  let match: { root: string; disk: Disk } | undefined;
  for (const disk of disks) {
    const root = disk.measured?.root ?? disk.root;
    if (root && (path === root || parentOf(path, root)) && (!match || root.length > match.root.length)) {
      match = { root, disk };
    }
  }
  // An unavailable nested volume must not fall through to its parent disk.
  if (!match?.disk.measured) return;
  const { root } = match;
  const parent = parentOf(path, root);
  if (parent) return { root, path: parent, entry: { path, kind }, focusList: true };
  if (kind === "proposal" && path === root) return { root, path, focusList: true };
}

export function resolveEntry(items: DiskItem[], entry: DiskEntry) {
  const item = items.find(item => item.path === entry.path && (entry.kind === "proposal" || item.dir !== true));
  if (item) return { selected: item.path };
  return { missing: entry.kind === "copy"
    ? "В этой папке файла нет в снимке."
    : "В этой папке нет предложенного пути в снимке." };
}
