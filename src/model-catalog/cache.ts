import { identifiers, type ModelObservation, type ModelCatalogResult } from "./parsers.js";

export interface CatalogAdapter {
  type: string;
  readModelCatalog?(signal: AbortSignal, forceRefresh?: boolean): Promise<ModelObservation>;
  listModels?(): Promise<string[]>;
}

/** Each owner has its own cache. Replacing an adapter invalidates its observation. */
export function createCatalogCache(now = Date.now, ttlMs = 60_000, timeoutMs = 2_500) {
  const results = new WeakMap<CatalogAdapter, ModelCatalogResult>();
  const pending = new WeakMap<CatalogAdapter, Promise<ModelCatalogResult>>();
  async function observe(adapter: CatalogAdapter, forceRefresh: boolean): Promise<ModelCatalogResult> {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const deadline = new Promise<never>((_, reject) => {
        timer = setTimeout(() => { reject(new Error("timeout")); controller.abort(); }, timeoutMs);
      });
      const observation = await Promise.race([deadline, adapter.readModelCatalog
        ? adapter.readModelCatalog(controller.signal, forceRefresh)
        : Promise.resolve(adapter.listModels?.()).then(models => ({ source: "live" as const, models: identifiers(models) }))]);
      if (!observation.models.length) throw new Error("empty");
      return { ...observation, harness: adapter.type, observedAtMs: now() };
    } catch {
      // CLI exceptions may include stderr, environment or credential-bearing URLs.
      return { harness: adapter.type, source: "unavailable", observedAtMs: now(), models: [],
        error: controller.signal.aborted ? "Model catalog timed out" : "No current model catalog available" };
    } finally { clearTimeout(timer); }
  }
  return function catalog(adapter: CatalogAdapter, forceRefresh = false): Promise<ModelCatalogResult> {
    const running = pending.get(adapter);
    if (running) return running;
    const cached = results.get(adapter);
    if (!forceRefresh && cached && now() - cached.observedAtMs < ttlMs) return Promise.resolve(cached);
    const request = observe(adapter, forceRefresh).then(result => {
      results.set(adapter, result);
      return result;
    }).finally(() => pending.delete(adapter));
    pending.set(adapter, request);
    return request;
  };
}
