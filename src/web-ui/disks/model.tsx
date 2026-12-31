export const MACHINES = [
  { id: "server-100", label: "Сервер 100" },
  { id: "mac-mini", label: "Mac Intel" },
] as const;
export type Machine = (typeof MACHINES)[number]["id"];

export type Measured = {
  root: string;
  hours_ago: number;
  unreadable_folders: number;
  free_bytes?: number | null;
};

export type DiskItem = { path: string; gib: number; idle_days: number; dir?: boolean | null };
export type Folder = { path: string; gib: number; other_gib: number; children: DiskItem[] };
export type Group = { kind: string; items: DiskItem[] };
export type Disk = {
  root?: string;
  measured: Measured | null;
  rubbish?: { groups: Group[]; in_use_gib?: number | null; unsaved_work?: DiskItem[] } | null;
};
export type Inventory = { host: Machine; disks: Disk[] };
export type Level = { host: Machine; measured: Measured; folder: Folder };

export const KINDS = {
  cache: ["Кэши", "Могут заполниться снова при работе программ."],
  build: ["Сборки", "Могут создаться заново при сборке или установке."],
  git: ["Git", "Перед чисткой проверьте, что изменения сохранены и отправлены."],
  archive: ["Архивы", "Могут быть резервными копиями. Проверьте содержимое."],
  media: ["Медиа", ""],
  personal: ["Прочее", ""],
  other: ["Мелкое и не показанное", ""],
} as const;
export type Kind = keyof typeof KINDS;

export function candidateKind(kind: string): Kind {
  switch (kind) {
    case "cache": return "cache";
    case "build_output": case "dependencies": return "build";
    case "worktree": return "git";
    case "archive": case "old_copy": return "archive";
    default: return "personal";
  }
}

export function nameOf(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1) || path;
}

export function kindOf(path: string, groups: Group[]): Kind {
  const match = groups.find(group => group.items.some(item => item.path === path));
  if (match) return candidateKind(match.kind);
  const name = nameOf(path).toLowerCase();
  if (/^(?:\.cache|cache|caches|code cache|deriveddata|\.npm|\.pnpm-store)$/.test(name)) return "cache";
  if (/^(?:target|node_modules|\.venv|dist|build|\.next|__pycache__)$/.test(name)) return "build";
  if (/^(?:\.git|worktrees|git-worktrees)$/.test(name)) return "git";
  if (/\.(?:zip|tar|tgz|tbz2|gz|bz2|xz|zst|7z|rar|iso|dmg)$/.test(name)) return "archive";
  if (/\.(?:mp4|m4v|mov|mkv|webm|mp3|wav|flac|m4a|jpg|jpeg|png|heic|gif|webp)$/.test(name)) return "media";
  return "personal";
}

export function size(gib: number): string {
  if (gib <= 0) return "< 0,01 ГиБ";
  if (gib < 1) return `${new Intl.NumberFormat("ru", { maximumFractionDigits: 0 }).format(gib * 1024)} МиБ`;
  return `${new Intl.NumberFormat("ru", { maximumFractionDigits: 1 }).format(gib)} ГиБ`;
}

export function share(part: number, total: number): number {
  return total > 0 ? Math.max(0, Math.min(100, 100 * part / total)) : 0;
}

export function idle(days: number): string {
  if (days === 0) return "меньше дня";
  const digit = days % 10, tens = days % 100;
  const unit = tens >= 11 && tens <= 14 ? "дней" : digit === 1 ? "день" : digit >= 2 && digit <= 4 ? "дня" : "дней";
  return `${days} ${unit}`;
}

export function parentOf(path: string, root: string): string | undefined {
  if (path === root || (root !== "/" && !path.startsWith(`${root}/`))) return;
  return path.slice(0, path.lastIndexOf("/")) || "/";
}

export function sortedItems(folder: Folder): DiskItem[] {
  return [...folder.children].sort((a, b) => b.gib - a.gib || a.path.localeCompare(b.path));
}

export function diskUrl(host: Machine, path?: string): string {
  const query = new URLSearchParams({ host });
  if (path !== undefined) query.set("path", path);
  return `/api/disks?${query}`;
}

export function diskProblem(error: unknown): string {
  const message = error instanceof Error ? error.message : "";
  switch (message) {
    case "owner_sso_required": return "Раздел доступен только владельцу. Войдите под своей учётной записью.";
    case "owner_sso_unavailable": return "Не удалось проверить вход. Попробуйте ещё раз.";
    case "disk_review_unavailable": return "Не удалось получить предложения. Попробуйте ещё раз.";
    case "disk_snapshot_unavailable": return "Снимок этой машины пока недоступен.";
    case "disk_folder_unavailable": return "В снимке нет содержимого этой папки: возможно, это файл или папка не попала в снимок.";
    default: return "Не удалось прочитать снимок. Попробуйте ещё раз.";
  }
}

export type MapItem = { item?: DiskItem; kind: Kind; gib: number };
export type Rect = MapItem & { x: number; y: number; width: number; height: number };

export function mapItems(items: DiskItem[], other: number, groups: Group[]): MapItem[] {
  const visible = items.slice(0, 18)
    .filter(item => item.gib > 0)
    .map(item => ({ item, kind: kindOf(item.path, groups), gib: item.gib }));
  const remaining = Math.max(0, other) + items.slice(18).reduce((sum, item) => sum + Math.max(0, item.gib), 0);
  return remaining > 0 ? [...visible, { kind: "other", gib: remaining }] : visible;
}

/** Split the longer axis; each cut preserves the area ratio of the two groups. */
export function rectangles(items: MapItem[], x = 0, y = 0, width = 100, height = 72): Rect[] {
  if (items.length <= 1) return items.map(item => ({ ...item, x, y, width, height }));
  const total = items.reduce((sum, item) => sum + item.gib, 0);
  let split = 1, left = items[0].gib;
  for (; split < items.length - 1; split++) {
    const next = left + items[split].gib;
    if (Math.abs(total / 2 - next) >= Math.abs(total / 2 - left)) break;
    left = next;
  }
  const ratio = left / total, w = width * ratio, h = height * ratio;
  return width >= height
    ? [...rectangles(items.slice(0, split), x, y, w, height),
       ...rectangles(items.slice(split), x + w, y, width - w, height)]
    : [...rectangles(items.slice(0, split), x, y, width, h),
       ...rectangles(items.slice(split), x, y + h, width, height - h)];
}

export type ListAction = { focus: string } | { open: string } | { up: true };
export function listAction(key: string, items: DiskItem[], current?: string): ListAction | undefined {
  if (key === "ArrowLeft") return { up: true };
  const index = items.findIndex(item => item.path === current);
  if (key === "ArrowRight" && index >= 0 && items[index].dir !== false) return { open: items[index].path };
  const next = key === "ArrowDown" ? Math.min(items.length - 1, index + 1)
    : key === "ArrowUp" ? Math.max(0, index - 1) : -1;
  if (items[next]) return { focus: items[next].path };
}
