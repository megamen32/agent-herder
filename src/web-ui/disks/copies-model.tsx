import { parentOf, type Disk, type DiskItem, type Machine } from "./model.js";

export type Scope = { host: Machine; path: string };
export type ScopeStatus = "complete" | "partial" | "unavailable";
export type CopyGroup = {
  bytes_per_file: number;
  can_plan?: boolean;
  members: { host: Machine; paths: string[] }[];
};
export type CopyReport = {
  scopes: (Scope & { status: ScopeStatus })[];
  groups: CopyGroup[];
};

export function comparablePath(path: string) {
  return path.startsWith("/") && !path.includes("\0")
    && path.slice(1).split("/").every(part => part && part !== "." && part !== "..");
}

export type CopyNavigation = {
  report?: CopyReport;
  onReport: (report: CopyReport | undefined) => void;
  showCopy: (member: Scope) => void;
};

export function copyDestination(member: Scope, host: Machine, disks: Disk[]) {
  if (member.host !== host || !comparablePath(member.path)) return;
  let match: { root: string; disk: Disk } | undefined;
  for (const disk of disks) {
    const root = disk.measured?.root ?? disk.root;
    if (root && (member.path === root || parentOf(member.path, root)) && (!match || root.length > match.root.length)) {
      match = { root, disk };
    }
  }
  // Never route an unavailable nested mount through the shallower root disk.
  if (!match?.disk.measured) return;
  const path = parentOf(member.path, match.root);
  if (path) return { root: match.root, path, copy: member.path, focusList: true };
}

export function copyLabels(report: CopyReport | undefined, host: Machine, items: DiskItem[]) {
  const paths = new Set(report?.groups.flatMap(group => group.members
    .filter(member => member.host === host).flatMap(member => member.paths)));
  const files = [...paths];
  const labels = new Map<string, string>();
  for (const item of items) {
    // Older disk_usage snapshots omit dir. The content report is evidence for
    // these exact file paths, but never overrides a conflicting snapshot type.
    if (item.dir !== true && paths.has(item.path)) labels.set(item.path, "Копия");
    else if (item.dir !== false && files.some(path => path.startsWith(`${item.path}/`))) {
      labels.set(item.path, "Есть копии");
    }
  }
  return labels;
}

export function knownCopyInLevel(items: DiskItem[], path: string) {
  return items.find(item => item.dir !== true && item.path === path);
}

// Compare only entries from one displayed snapshot level. Day buckets cannot break ties.
export function newestCopy(group: CopyGroup, host: Machine, items: DiskItem[]) {
  if (group.members.length < 2) return;
  let newest: DiskItem | undefined;
  let tied = false;
  for (const member of group.members) {
    if (member.host !== host || member.paths.length !== 1) return;
    const file = knownCopyInLevel(items, member.paths[0]);
    if (!file || !Number.isSafeInteger(file.idle_days) || file.idle_days < 0) return;
    if (!newest || file.idle_days < newest.idle_days) {
      newest = file;
      tied = false;
    } else if (file.idle_days === newest.idle_days) {
      tied = true;
    }
  }
  if (!tied) return newest?.path;
}
