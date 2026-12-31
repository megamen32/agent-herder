import { SessionLink, type SessionLinkData } from "./session-link.js";
import {sessionAddress} from './session-sidebar.js';
import * as React from "react";
import { readAdvancedSearchPreferences, writeAdvancedSearchPreferences, type SearchHarness } from "./search-preferences.js";

type Harness = SearchHarness;
type SearchHit = { link?: SessionLinkData; harness: Harness; session_id: string; message_id: string; role: string; title: string; directory: string; project: string; timestamp: string; text: string; score: number; source?: "exact" | "semantic" };
type RagSettings = { enabled: boolean; harnesses: Record<Harness, boolean>; model: string; dimensions: number; run?: { status: string; processed?: number; indexed?: number; current?: string; error?: string }; coverage?: RagCoverage | null; activationProblem?: string | null };
type SearchTimings = { exactMs?: number; semanticMs?: number; totalMs?: number };
const labels: Record<Harness, string> = { codex: "Codex", zcode: "ZCode", opencode: "OpenCode" };

async function api(path: string): Promise<any> {
  const response = await fetch(path);
  const value = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(value.error || `HTTP ${response.status}`);
  return value;
}

export type RagIndexRun = { status: string; processed?: number; indexed?: number; current?: string; error?: string };
export type RagIndexNotice = { text: string; tone: "status" | "warning" };

/**
 * Статус индекса поиска — по-русски и без сырых счётчиков: пустой индекс
 * называется прямо, иначе владелец не понимает, ищет панель или нет.
 */
export function ragIndexNoticeRu(run: RagIndexRun | undefined, coverage?: RagCoverage | null): RagIndexNotice | undefined {
  if (!run) return undefined;
  // A background response carries coverage independently of the old run
  // counters. Null means no snapshot yet, not an empty vector collection.
  if (coverage !== undefined && (run.status === "running" || run.status === "idle")) {
    const status = run.status === "running" ? "Идёт фоновый обход индекса поиска." : "Сейчас фоновый обход индекса не выполняется.";
    return { tone: "status", text: coverage === null ? status + " Сведения об охвате ещё не получены." : status };
  }
  const processed = typeof run.processed === "number" && Number.isFinite(run.processed) ? Math.max(0, Math.floor(run.processed)) : 0;
  const indexed = typeof run.indexed === "number" && Number.isFinite(run.indexed) ? Math.max(0, Math.floor(run.indexed)) : 0;
  if (run.status === "running") {
    if (indexed === 0) {
      return { tone: "warning", text: processed === 0
        ? "Индекс поиска пуст — ищите по списку сессий. Индексация ещё не началась."
        : `Индекс поиска пуст: обработано ${processed} сессий, фрагментов пока нет — ищите по списку сессий.` };
    }
    return { tone: "status", text: `Индексируются сессии${run.current ? ` · ${run.current}` : ""}. Обработано ${processed}, фрагментов ${indexed}.` };
  }
  if (run.status === "complete") {
    if (indexed === 0) return { tone: "warning", text: "Индекс поиска пуст — ищите по списку сессий." };
    return { tone: "status", text: `Индекс готов · фрагментов: ${indexed}.` };
  }
  if (run.status === "invalid_rate") {
    return { tone: "warning", text: "Индексация приостановлена: некорректный лимит запросов." };
  }
  if (run.status === "elsewhere") {
    return { tone: "status", text: "Индексирует другой процесс herder." };
  }
  if (run.status === "error") {
    return { tone: "warning", text: "Индексация остановилась — поиск по тексту и смыслу сейчас не работает. Ищите по списку сессий." };
  }
  return undefined;
}

export type RagCoverage = { seen: number; indexed: number; waiting: number; refused: number; refused_profiles?: number; truncated_profiles?: number; waiting_reasons: Record<string, number>; refused_reasons: Record<string, number>; complete: boolean };

function waitingReasonRu(reason: string): string {
  switch (reason) {
    case "RAG source quiet period": return "ожидание неизменной ревизии (10 минут)";
    case "RAG quiet observation unavailable": return "стабильность ревизии не подтверждена";
    case "queued for indexing": return "в очереди на индексацию";
    case "indexing paused": return "индексация приостановлена";
    default: return reason;
  }
}

/** Сколько сессий индекс видит, держит, ждёт и не берёт — и почему. */
export function ragCoverageRu(coverage: RagCoverage | null | undefined): string[] {
  if (!coverage) return [];
  const reasons = (map: Record<string, number>, label = (reason: string) => reason) => Object.entries(map).map(([reason, count]) => `${label(reason)}: ${count}`).join("; ");
  const lines = [`Сессий видно: ${coverage.seen}, в индексе: ${coverage.indexed}, ждут: ${coverage.waiting}, не взято: ${coverage.refused}${coverage.complete ? "" : " (обход идёт)"}.`];
  if (coverage.waiting > 0) {
    lines.push(`Ждут — ${reasons(coverage.waiting_reasons, waitingReasonRu)}.`);
    if ((coverage.waiting_reasons["RAG source quiet period"] ?? 0) > 0 ||
        (coverage.waiting_reasons["RAG quiet observation unavailable"] ?? 0) > 0) {
      lines.push("Текущие ревизии ожидающих стабильности сессий ещё не проиндексированы.");
    }
  }
  const refusedProfiles = coverage.refused_profiles ?? 0;
  if (refusedProfiles > 0) {
    lines.push(`Охват неполный. Не проверено профилей: ${refusedProfiles}. Число сессий в них неизвестно.`);
    lines.push(`Причины отказов: ${reasons(coverage.refused_reasons)}.`);
  } else if (coverage.refused > 0) lines.push(`Не взято — ${reasons(coverage.refused_reasons)}.`);
  if ((coverage.truncated_profiles ?? 0) > 0) {
    lines.push(`Охват неполный: достигнут предел просмотра регистраций у профилей: ${coverage.truncated_profiles}. Есть непроверенные регистрации за пределами лимита.`);
  }
  return lines;
}

type RagSearchEvidence = { exact: boolean; semantic: boolean; complete: boolean; error?: string };
const initialSearchEvidence: RagSearchEvidence = { exact: false, semantic: false, complete: false };
export function highlightSearchText(text: string, query: string): { text: string; match: boolean }[] {
  const terms = query.trim().split(/\s+/).filter(Boolean).sort((a, b) => b.length - a.length);
  if (!terms.length) return [{ text, match: false }];
  const pattern = new RegExp(terms.map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|"), "ig");
  const pieces: { text: string; match: boolean }[] = [];
  let end = 0;
  for (const match of text.matchAll(pattern)) {
    const index = match.index ?? 0;
    if (index > end) pieces.push({ text: text.slice(end, index), match: false });
    pieces.push({ text: match[0], match: true });
    end = index + match[0].length;
  }
  if (end < text.length) pieces.push({ text: text.slice(end), match: false });
  return pieces.length ? pieces : [{ text, match: false }];
}
function ragResultLane(event: Record<string, unknown>): "exact" | "semantic" | undefined {
  return event.type === "results" && Array.isArray(event.results) && (event.source === "exact" || event.source === "semantic") ? event.source : undefined;
}
export function recordRagSearchEvent(evidence: RagSearchEvidence, event: Record<string, unknown>): RagSearchEvidence {
  const lane = ragResultLane(event);
  if (lane) return { ...evidence, [lane]: true };
  if (event.type === "complete") return { ...evidence, complete: true };
  if (event.type === "error") return { ...evidence, error: typeof event.message === "string" && event.message ? event.message : "Поиск не выполнен" };
  return evidence;
}
export function ragSearchWarning(evidence: RagSearchEvidence, readError?: string): string {
  const reason = readError || evidence.error;
  if (!reason && evidence.complete && evidence.exact && evidence.semantic) return "";
  return `Результаты поиска неполные${reason ? `: ${reason}` : ""}`;
}

export function RagSearchView({ initialQuery, onInitialQueryApplied, onOpenSession }: { initialQuery?: string; onInitialQueryApplied?: () => void; onOpenSession?: (harness: Harness, sessionId: string) => void }) {
  const [savedPreferences] = React.useState(() => readAdvancedSearchPreferences(window.localStorage));
  const [linked] = React.useState(() => new URLSearchParams(window.location.search));
  const [settings, setSettings] = React.useState<RagSettings>();
  const [query, setQuery] = React.useState(initialQuery ?? savedPreferences.query);
  const [selected, setSelected] = React.useState<Harness[]>(linked.has("harness") ? linked.getAll("harness").filter((h): h is Harness => ["codex","opencode","zcode"].includes(h)) : savedPreferences.harnesses);
  const [from, setFrom] = React.useState(linked.has("q") ? linked.get("from") || "" : savedPreferences.from);
  const [to, setTo] = React.useState(linked.has("q") ? linked.get("to") || "" : savedPreferences.to);
  const [project, setProject] = React.useState(linked.has("q") ? linked.get("project") || "" : savedPreferences.project);
  const [exactResults, setExactResults] = React.useState<SearchHit[]>([]);
  const [semanticResults, setSemanticResults] = React.useState<SearchHit[]>([]);
  const [exactExpanded, setExactExpanded] = React.useState(true);
  const [semanticExpanded, setSemanticExpanded] = React.useState(true);
  const [busy, setBusy] = React.useState(false);
  const [searchStage, setSearchStage] = React.useState<"exact" | "semantic" | null>(null);
  const [timings, setTimings] = React.useState<SearchTimings>();
  const [searchEvidence, setSearchEvidence] = React.useState<RagSearchEvidence>();
  const [error, setError] = React.useState("");

  React.useEffect(() => {
    if (initialQuery === undefined) return;
    setQuery(initialQuery);
    onInitialQueryApplied?.();
  }, [initialQuery, onInitialQueryApplied]);
  React.useEffect(() => {
    writeAdvancedSearchPreferences(window.localStorage, { query, harnesses: selected, from, to, project });
    const url = new URL(window.location.href);
     url.pathname = "/search";
     url.searchParams.delete("page");
    url.searchParams.set("q", query);
    url.searchParams.delete("harness");
    for (const harness of selected) url.searchParams.append("harness", harness);
    for (const [key,value] of [["from",from],["to",to],["project",project]]) {
      if (value) url.searchParams.set(key,value); else url.searchParams.delete(key);
    }
    history.replaceState(null, "", url);
  }, [query, selected, from, to, project]);

  const refresh = React.useCallback(async () => {
    try { setSettings(await api("/api/rag/settings")); }
    catch (reason) { setError(reason instanceof Error ? reason.message : "Не удалось загрузить настройки поиска"); }
  }, []);
  React.useEffect(() => { void refresh(); }, [refresh]);
  React.useEffect(() => {
    if (!settings?.enabled || settings.run?.status === "complete" || settings.run?.status === "error") return;
    const timer = window.setInterval(() => void refresh(), 3000);
    return () => window.clearInterval(timer);
  }, [settings?.enabled, settings?.run?.status, refresh]);

  const toggleHarness = (harness: Harness) => setSelected((current) => current.includes(harness) ? current.filter((item) => item !== harness) : [...current, harness]);
  const search = async (event: React.FormEvent) => {
    event.preventDefault(); setBusy(true); setSearchStage("exact"); setTimings(undefined); setSearchEvidence(undefined); setExactResults([]); setSemanticResults([]); setError("");
    let evidence = initialSearchEvidence, streamStarted = false;
    try {
      const input = { query, harnesses: selected, from: from || undefined, to: to || undefined, project: project || undefined, limit: 20 };
      const response = await fetch("/api/rag/search", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ ...input, mode: "exact" }),
      });
      if (!response.ok) {
        const value = await response.json().catch(() => ({}));
        throw new Error(value.error || `HTTP ${response.status}`);
      }
      const exact = await response.json();
      const textHits = Array.isArray(exact.results) ? exact.results : [];
      setExactResults(textHits);
      evidence = { ...evidence, exact: true }; setSearchEvidence(evidence);
      setTimings({ exactMs: exact.elapsedMs });
      if (!settings?.enabled) { evidence = { ...evidence, complete: true }; setSearchEvidence(evidence); return; }
      setSearchStage("semantic");
      const semanticResponse = await fetch("/api/rag/search/stream", {
        method: "POST",
        headers: { "content-type": "application/json", accept: "text/event-stream" },
        body: JSON.stringify({ ...input, mode: "semantic" }),
      });
      if (!semanticResponse.ok) {
        const value = await semanticResponse.json().catch(() => ({}));
        throw new Error(value.error || `HTTP ${semanticResponse.status}`);
      }
      if (!semanticResponse.body) throw new Error("Сервер не открыл поток результатов");
      streamStarted = true;
      const reader = semanticResponse.body.getReader();
      const decoder = new TextDecoder();
      let buffer = "";
      const consume = (block: string) => {
        const data = block.split(/\r?\n/).find((line) => line.startsWith("data:"))?.slice(5).trim();
        if (!data) return;
        const progress = JSON.parse(data);
        const lane = ragResultLane(progress), next = recordRagSearchEvent(evidence, progress);
        if (progress.type === "phase") {
          setSearchStage(progress.stage === "semantic" ? "semantic" : "exact");
        } else if (lane && !evidence[lane]) {
          // The semantic-unavailable fallback may report a second exact result.
          // Keep the original confirmed exact result instead of replacing it.
          if (lane === "semantic") setSemanticResults(progress.results);
          else setExactResults(progress.results);
          setTimings((current) => ({ ...current, [lane === "semantic" ? "semanticMs" : "exactMs"]: progress.elapsedMs }));
        } else if (progress.type === "complete") {
          setTimings((current) => ({ exactMs: progress.exactMs ?? current?.exactMs, semanticMs: progress.semanticMs ?? current?.semanticMs, totalMs: progress.totalMs ?? current?.totalMs }));
        } else if (progress.type === "error") {
          setError(ragSearchWarning(next));
        }
        evidence = next; setSearchEvidence(next);
      };
      while (true) {
        const { value, done } = await reader.read();
        buffer += decoder.decode(value, { stream: !done });
        const blocks = buffer.split(/\r?\n\r?\n/);
        buffer = blocks.pop() || "";
        for (const block of blocks) consume(block);
        if (done) {
          if (buffer.trim()) consume(buffer);
          break;
        }
      }
      const warning = ragSearchWarning(evidence); if (warning) setError(warning);
    } catch (reason) { const message = reason instanceof Error ? reason.message : "Поиск не выполнен"; setError(streamStarted ? ragSearchWarning(evidence, message) : message); }
    finally { setBusy(false); setSearchStage(null); }
  };
  const renderHits = (hits: SearchHit[]) => hits.map((hit, index) => <article className="rag-result" key={`${hit.harness}:${hit.session_id}:${hit.message_id}:${index}`}><div className="rag-result-meta"><span>{labels[hit.harness] || hit.harness}</span><time>{hit.timestamp ? new Date(hit.timestamp).toLocaleString("ru-RU", { dateStyle: "short", timeStyle: "short" }) : ""}</time></div><h3><a className="rag-result-open" href={hit.link?.url || "/" + sessionAddress(`${hit.harness}:${hit.session_id}`)} onClick={event => { if (onOpenSession && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) { event.preventDefault(); onOpenSession(hit.harness, hit.session_id); } }}>{hit.title && hit.title !== hit.session_id && hit.title !== hit.link?.label ? hit.title : "Чат без названия"}</a></h3><SessionLink link={hit.link}/><p>{highlightSearchText(hit.text, query).map((part, partIndex) => part.match ? <mark key={partIndex}>{part.text}</mark> : part.text)}</p>{hit.directory && <small>Машина: {hit.directory.split(/[\\/]/).filter(Boolean).at(-1)}</small>}</article>);
  const exactPending = busy && searchStage === "exact" && !searchEvidence?.exact;
  const semanticPending = busy && searchStage !== null && !searchEvidence?.semantic;

  return <section className="rag-search-page" aria-label="Поиск">
    <form className="rag-search-form" onSubmit={(event) => void search(event)}>
        <div className="rag-query-row"><input aria-label="Поиск по чатам" autoFocus value={query} onChange={(event) => setQuery(event.target.value)} placeholder="Найти слово или фразу в чатах…" /><button className="btn main" disabled={busy || !query.trim()}>{busy ? "Ищем…" : "Найти"}</button></div>
        {settings && !settings.enabled && <p className="rag-semantic-muted">Поиск по смыслу выключен. Поиск по словам работает.</p>}
        {settings?.activationProblem && <p className="rag-semantic-muted">Файл включения поиска по смыслу не принят: {settings.activationProblem}.</p>}
        <details className="rag-filters"><summary>Фильтры</summary><div className="rag-filter-row"><fieldset><legend>Где искать</legend>{(Object.keys(labels) as Harness[]).map((harness) => <label key={harness}><input type="checkbox" checked={selected.includes(harness)} onChange={() => toggleHarness(harness)} /> {labels[harness]}</label>)}</fieldset>
          <label className="field">Проект<input value={project} onChange={(event) => setProject(event.target.value)} placeholder="Любой проект" /></label>
          <label className="field">С даты<input type="date" value={from} onChange={(event) => setFrom(event.target.value)} /></label>
          <label className="field">По дату<input type="date" value={to} onChange={(event) => setTo(event.target.value)} /></label>
        </div></details>
      </form>
      {(busy || timings || searchEvidence) ? <div className="rag-results" aria-live="polite">{exactPending ? <p className="empty">Ищу совпадения в чатах…</p> : exactResults.length ? renderHits(exactResults) : searchEvidence?.exact ? <p className="empty">Ничего не найдено. Попробуйте другие слова.</p> : null}{semanticResults.length > 0 && <section><h2 className="section-title">Похожие по смыслу</h2>{renderHits(semanticResults)}</section>}</div> : <div className="rag-examples"><p>Попробуйте найти:</p>{["как исправили ошибку", "подключение ZCode", "последний запуск процесса"].map((example) => <button className="btn" key={example} onClick={() => setQuery(example)}>{example}</button>)}</div>}
    {error && <p className="rag-index-error" role="alert">{error}</p>}
    {settings?.enabled && <details className="rag-search-footer"><summary>Подробности</summary><p>Поиск по смыслу включён.</p>{ragIndexNoticeRu(settings.run, settings.coverage)?.text}{settings.run?.status === "error" && <p title={settings.run.error || ""}>Не удалось обновить поиск по смыслу. Поиск по словам работает.</p>}{ragCoverageRu(settings.coverage).map((line) => <p key={line}>{line}</p>)}</details>}
  </section>;
}
