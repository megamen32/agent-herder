export { parseOpenCodeModels } from "agent-resume-mcp";

export interface ModelEntry {
  id: string;
  displayName?: string;
  isDefault?: boolean;
  hidden?: boolean;
}

export interface ModelObservation {
  source: "live" | "config";
  models: readonly ModelEntry[];
}

export interface ModelCatalogResult {
  harness: string;
  source: ModelObservation["source"] | "unavailable";
  observedAtMs: number;
  models: readonly ModelEntry[];
  error?: string;
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
}
function rows(value: unknown) { return Array.isArray(value) ? value.map(record) : []; }
function str(value: unknown) { return typeof value === "string" ? value.trim() : ""; }
function distinct(entries: ModelEntry[]) {
  const seen = new Set<string>();
  return entries.filter(({id}) => {
    if (!id || seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}
export function identifiers(values: unknown): ModelEntry[] {
  return distinct(Array.isArray(values) ? values.map(value => ({id: str(value)})) : []);
}
export function ids(entries: readonly ModelEntry[]) { return entries.map(entry => entry.id); }
export function parseCodexModelList(raw: unknown) {
  return distinct(rows(record(raw).data).filter(row => !row.hidden).map(row => ({
    id: str(row.model) || str(row.id), isDefault: row.isDefault === true,
  })).sort((a,b) => Number(b.isDefault) - Number(a.isDefault)));
}
export function parseClaudeSupportedModels(raw: unknown) {
  return distinct(rows(raw).flatMap(row => [str(row.value), str(row.resolvedModel)].map(id => ({
    id, ...(id === "default" ? {isDefault: true} : {}), ...(str(row.displayName) ? {displayName: str(row.displayName)} : {}),
  }))));
}
export function parseQoderListModels(raw: unknown) {
  return identifiers(str(raw).split(/\r?\n/).map(line => line.trim())
    .filter(line => /^[\w][\w./:+@-]*$/.test(line) && !/^models?$/i.test(line)));
}
export function parseZcodeCatalog(raw: unknown) {
  const available = record(record(record(raw).settings).model).available;
  return identifiers(rows(available).map(row => {
    const ref = record(row.ref), provider = str(ref.providerId), model = str(ref.modelId);
    const effort = str(record(ref.options).reasoningLevel);
    return provider && model ? provider + "/" + model + (effort ? "$" + effort : "") : str(row.label);
  }));
}
export function parseFastAgentModels(raw: unknown) {
  return identifiers(rows(raw).filter(row => row.key_status === "available").map(row => row.expanded));
}
export function parseFastAgentConfig(raw: unknown) {
  const config = record(raw);
  const references = Object.entries(record(config.model_references)).flatMap(([namespace, group]) => {
    if (typeof group === "string") return [group];
    return Object.entries(record(group))
      .filter(([key]) => namespace !== "system" || key !== "last_used")
      .map(([, value]) => value);
  });
  return identifiers([config.default_model, ...references]);
}
