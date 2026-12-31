import { comparablePath } from "./location.js";
import { type DiskItem, type Machine } from "./model.js";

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

export type CopyNavigation = {
  report?: CopyReport;
  onReport: (report: CopyReport | undefined) => void;
  showCopy: (member: Scope) => void;
  pinnedScope?: Scope;
  onPinScope: (scope: Scope | undefined) => void;
};

export function copyScopes(current: Scope | undefined, comparison?: Scope): Scope[] | undefined {
  if (!current || !comparablePath(current.path)) return;
  if (!comparison) return [current];
  if (!comparablePath(comparison.path) || (current.host === comparison.host && current.path === comparison.path)) return;
  return [current, comparison];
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
