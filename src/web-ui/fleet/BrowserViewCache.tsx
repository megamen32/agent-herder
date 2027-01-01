import { useRef, useState, type ComponentType } from "react";
import {
  indexedViewCacheStore,
  readViewCacheSettings,
  SessionViewCache,
  useCacheIdentity,
  type CacheIdentity,
  type ViewCacheSettings,
} from "./FleetCabinet.js";

export type ViewSettings = {
  viewCache: SessionViewCache;
  identity?: CacheIdentity;
  viewCacheSettings: ViewCacheSettings;
  setViewCacheSettings: (settings: ViewCacheSettings) => void;
};

export function BrowserViewCache({ app: App }: { app: ComponentType<ViewSettings> }) {
  const [viewCacheSettings, setViewCacheSettings] = useState(() => readViewCacheSettings(window.localStorage));
  const settings = useRef(viewCacheSettings);
  settings.current = viewCacheSettings;
  const [viewCache] = useState(() => new SessionViewCache(indexedViewCacheStore(), () => settings.current));
  const { identity, generation } = useCacheIdentity(viewCache);
  return <App key={generation} {...{ viewCacheSettings, setViewCacheSettings, viewCache, identity }} />;
}
