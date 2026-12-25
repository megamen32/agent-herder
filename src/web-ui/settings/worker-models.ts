/** Pure part of the setting «Модели по размеру дела»: the stored document and the text people edit. */
export const SIZES = ["S", "M", "L"] as const;
export type Size = (typeof SIZES)[number];
export type Lists = Partial<Record<Size, string[]>>;
export type WorkerModels = { sizes: Lists; projects: Record<string, { sizes: Lists; without: string[] }> };

/** One model per line. */
export type ListsText = Record<Size, string>;
export type ProjectText = { name: string; sizes: ListsText; without: string };
export type WorkerModelsText = { sizes: ListsText; projects: ProjectText[] };

const names = (text: string, separator: RegExp) => text.split(separator).map((name) => name.trim()).filter(Boolean);
const listsText = (lists: Lists): ListsText => ({ S: (lists.S ?? []).join("\n"), M: (lists.M ?? []).join("\n"), L: (lists.L ?? []).join("\n") });
const listsFrom = (text: ListsText): Lists => Object.fromEntries(SIZES.map((size) => [size, names(text[size], /\n/)] as const).filter(([, list]) => list.length));

export const emptyProject = (): ProjectText => ({ name: "", sizes: listsText({}), without: "" });

export function toText(models: WorkerModels): WorkerModelsText {
  const projects = Object.entries(models.projects).map(([name, project]) => ({ name, sizes: listsText(project.sizes), without: project.without.join(", ") }));
  return { sizes: listsText(models.sizes), projects };
}

/** A project without a name is a row nobody filled in yet. */
export function fromText(text: WorkerModelsText): WorkerModels {
  const named = text.projects.filter((project) => project.name.trim());
  const projects = named.map((project) => [project.name.trim(), { sizes: listsFrom(project.sizes), without: names(project.without, /[,\n]/) }] as const);
  return { sizes: listsFrom(text.sizes), projects: Object.fromEntries(projects) };
}
