import {chatFilters} from "../chat-filters.js";
import type {ChatPage} from "../web/chat-query.js";
import { latestHistoryHarnesses, shouldLoadOlder } from "../core/history/older-history.js";
import { detailQuery, resolveDetailHost, verifiedDetailAttributes } from './session-detail-identity.js';
import {type AutocontinueHarness} from "./autocontinue-harnesses.js";
import * as React from "react";
import { requestBrowserStop } from "./browser-stop.js";
import { createRoot } from "react-dom/client";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { SESSION_LIST_REFRESH_MS, sessionListRefreshDelay, sessionKey, sessionTurnLinkFromHash, selectionAfterSessionRefresh, type SessionListSession, type SessionListSettings } from "./session-list.js";
import { CodexQuotaSettings } from "./codex-quota-settings.js";
import { ClaudeSigninPanel, JobCosts, QuotaPanel, StatisticsView, SubscriptionLimits, useStatistics } from "./quota-panel.js";
import { JobsView, useJobs, type HerderJob } from "./scheduled-tasks.js";
import { SettingsScreen } from "./settings/settings-screen.js";
import { AppErrorBoundary, ProgressScreen, DetailsReadGate, detailsHostId, nextListSettings, sameLocalDetail, mergeLocalDetailTail, readCachedLocalCopy, retainLocalDetailTail, canAdoptLocalDetailScope, cacheableLocalDetails, cacheableChatPage, type SessionDetails } from "./session-metadata.js"; import { AutopilotChoiceStatus } from "./state-separation-rows.js";
import { useServiceTierControl } from "./service-tier-control.js";
import { parseComposerGoal, supportsComposerGoal, composerGoalDecision, prefillComposerGoal } from "./autopilot-goal-panel.js";
import { NativePermissionStrip, decodeReadonlyPermissionMode } from "./native-permission.js";
import { ComposerStack, useCreateSession, splitKey, outboxStatusUrl, canEditQueuedEntry, continuationEntries, deliveryHost, draftKey, hostOutbox, useHostDraft, pinnedHost, attachmentControls, attachmentsBlocked, attachmentUnavailable, sameAttachmentOwner, uploadComposerAttachments, useAttachmentEpoch, type AttachmentControls, type DetailPin } from "./composer-queue.js";
import {useHistoryUpdates,useHistoryScroll} from "./use-history-scroll.js";
import { pausesDetailPolling } from "./session-error-text.js";
import { AutomationSettingsDialog, useAutomationSettings, AUTOPILOT_HARNESS_LABELS, AUTOCONTINUE_HARNESSES, type AutopilotHarness } from "./harness-automation-settings.js";
import "./tokens.css"; import "./styles.css"; import "./statistics-page.css"; import "./jobs-schedule.css";
import "./codex-theme.css";
import "./interface-polish.css"; import "./projects-screen.css";
import { ResourcesPage } from "./resources/page.js";
import { HumanQuestionInbox } from "./human-question-inbox.js";
import { CodexNavigation, createApi, PageFrame, SECTIONS, phoneMenuSections, legacyPagePath, pageFromLocation, pageFromSearch, pagePath, readProblem, screensOf, sectionOfPage, type HerderPage } from "./codex-navigation.js";
import { LogsConsole } from "./logs-console.js";
import "./chat-empty.css";
import {useFleetDirectory} from './fleet/use-directory.js';
import {isFleetSessionLink,localSessionReadKey} from './session-list.js'; import {sessionReference,useSessionReference} from './session-reference.js';
import {mergeActiveActivity} from './active-activity.js';
import {useActiveActivity} from './use-active-activity.js';
import {SessionInspector, statusLabel, statusClass, useSessionAutomation, type HerderSession} from './session-activity-panel.js';
import {type SessionStatusFilter, listStillComing, shouldClearSelection} from './session-list-quick-filters.js';
import {useSessionFacts} from './use-session-facts.js';
import {initialPanelLayout, isEmbeddedLhc, writePanelLayout, type PanelLayout} from './ui-layout.js';
import {HistoryRoleWarning,RemoteSessionView,TranscriptRequestOwner,fetchIntegratorTranscriptPage,firstEventIndexForTurn,integratorEventDisplay,localTranscriptAddressFor,mergeTranscriptPageIfCurrent,transcriptForAddress,transcriptValueIfCurrent,type TranscriptUpdate,type TranscriptView} from './fleet/RemoteSessionView.js';
import {SessionViewCache,indexedViewCacheStore,readViewCacheSettings,writeViewCacheSettings,storedCopyLabel,useCacheIdentity,useStoredList,type CacheIdentity,type ViewCacheSettings} from './fleet/FleetCabinet.js';
import type {MeshAddress} from '../mesh/protocol.js';
import { FleetCabinet } from "./fleet/FleetCabinet.js";
import { RagSearchView } from "./rag-search-view.js";
import { WorkflowScreen } from "./workflow-screen.js";
import { shouldRestoreSessionLink } from "./workflow-policy.js";
import { isLongVisibleMessage, readCollapseLongMessages, writeCollapseLongMessages } from "./message-collapse.js";
import { ChatRead, readingMarker, useReadingAnchor, waitingQuestion, turnRows, chatParts, activitySummary, MessageActivityRows, MessageAttachment, visibleMessageAttachment, groupMessagePartSegments } from "./message-activity.js";
import { groupSessionMessages, joinAssistantTurnMessages } from "./message-groups.js";
import { normalizeSessionMessages } from "./session-message-normalize.js";
import { projectDeliveredChat, resolveDeliveredImages } from "./delivered-chat.js";
import { sessionPinKey} from './session-pins.js';
import {SessionList, ChatWelcome, ChatOpenProblem, ChatHeader, SESSION_LIST_WINDOW, readSessionListWindow, useSessionPins, sessionAddress, restoreAddress, resolveAddressLink, selectedTurn} from './session-sidebar.js';
import { MessageAdmissionDispatcher, appendOutboxEntry, beginOutboxAttempt, canDeleteOutboxEntry, canSteerOutboxEntry, cancelOutcomeOfJob, classifyMessageDelivery, deliveryConnectionFailure, deliveryModeLabel, isOutboxUnfinished, isTerminalJobState, newInputId, outboxStatusLabel, planContinuation, readDefaultDeliveryMode, readDeliveryModePinned, readOutboxJobId, readStoredOutbox, reconcileMessageStatus, removeOutboxEntry, updateOutboxEntry, withOutboxJobId, writeDefaultDeliveryMode, writeDeliveryModePinned, writeStoredOutbox, type CancelOutcome, type DeliveryMode, type OutboxEntry } from "./composer-delivery.js";
import { formatJsonPayload, readJsonRenderingOptOut, writeJsonRenderingOptOut } from "./json-rendering.js";
import { parseWorkerAnswer, WorkerAnswer } from "./worker-answer.js";
import { applyTheme, readTheme, writeTheme, type HerderTheme } from "./theme.js";
import { readSessionSearchPreferences, writeSessionSearchPreferences } from "./search-preferences.js";
import { readDisplayPreference, writeDisplayPreference, REASONING_DISPLAY_STORAGE_KEY, TOOLS_DISPLAY_STORAGE_KEY } from "./display-preferences.js";
import { currentModelOption, modelSwitchSupported, requestModelChange, shortModelLabel, modelOptionLabel } from "./model-chip.js";
import { readSessionListSettings, writeSessionListSettings } from "./session-list-preferences.js";
import { readModelTimeline, writeModelTimeline, recordModelAt, modelAt, latestModel, type ModelTimelineEntry } from "./session-model-timeline.js";
import type { UploadedImage } from "./composer-queue.js";
import type { HarnessCapabilities, SessionMessageView } from "../types/index.js";
import "./workspace.css";
import "./session-inspector.css";
import "./composer-goal.css";
import "./navigation.css"; import "./design.css";
type SessionMessage = SessionMessageView;
type CabinetAdapter = { id: string; active?: boolean; capabilities?: Partial<HarnessCapabilities> | null };
type PermissionModeRead = ReturnType<typeof decodeReadonlyPermissionMode>;
const api = createApi();
const keyOf = sessionKey;
// deep link: #/session/<harness>:<id> — восстанавливает выбор сессии из URL
const readSessionFromHash = () => sessionTurnLinkFromHash(window.location.hash)?.sessionKey;
const GROUP_THINKING_TOOLS_STORAGE_KEY = "agent-herder.group-thinking-tools";
const readPage = (): HerderPage => pageFromLocation(window.location.pathname, window.location.search);
/** Разделы про общую работу: одновременно открыт один. */
type WorkSection = ReturnType<typeof screensOf>["work"];
const readTurnFromHash = (): string | undefined => sessionTurnLinkFromHash(window.location.hash)?.turnId;
const writeSessionToHash = (key?: string, hostId?: string) => {
  const target = key ? sessionAddress(key,hostId,selectedTurn(window.location.hash,key,hostId)) : `${window.location.pathname}${window.location.search}`;
  if (window.location.hash !== (key ? target : "")) {
    history.replaceState(null, "", key ? target : target || window.location.pathname);
  }
};
const formatTime = (value: string) => {
  const timestamp = Date.parse(value);
  return Number.isFinite(timestamp) ? new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" }).format(timestamp) : "";
};
const SHOW_DEBUG_TIMINGS = new URLSearchParams(window.location.search).has("debug");
/**
 * The window of the list of the sessions that the panel asks for.
 *
 * The whole list of the mesh is megabytes of JSON, and a browser that
 * parses it on the first paint does not come alive. The panel asks for a
 * window and shows the counter of the whole list, so the owner knows that
 * the list is longer than the window and can load more.
 */

const shortModel = (value?: string) => (value ? value.split("/").pop() || value : "");

const SERVICE_NOTE_PATTERNS: Array<[RegExp, string]> = [
  [/^<agent-herder-coordination/, "Заметка координации"],
  [/^<agent-herder-deferred/, "Отложенные сообщения"],
  [/^<oai-mem-citation/, "Цитата памяти"],
  [/^<system-reminder/, "Системное напоминание"],
  [/^<context_/, "Служебный контекст"],
];
const serviceNoteLabel = (message: SessionMessage): string | undefined => {
  const text = (message.parts.find((part) => part.type === "text")?.text || message.text || "").trimStart();
  if (message.role === 'system' && message.parts.every(p=>p.type==='text')) return 'Инструкции';
  if (message.parts.length > 1 || !text.startsWith("<") || chatParts(text).blocks.length) return;
  return SERVICE_NOTE_PATTERNS.find(([pattern]) => pattern.test(text))?.[1];
};

function Markdown({ children }: { children: string }) {
  return <ReactMarkdown remarkPlugins={[remarkGfm]}>{children}</ReactMarkdown>;
}

const TOOL_ACTION_LABELS: Array<[RegExp, string]> = [
  [/read|view|cat|open|glob|grep|search|find|list|ls/i, "Прочитал файлы"],
  [/shell|bash|exec|command|terminal|run/i, "Выполнил команды"],
  [/patch|edit|apply|write|update|create_file/i, "Изменил файлы"],
  [/plan|todo/i, "Обновил план"],
  [/fetch|http|web|browse/i, "Искал в интернете"],
];
/** Человекочитаемая строка действия инструмента вместо технического имени. */
const toolActionLabel = (name?: string) => {
  if (!name) return "Работа с инструментами";
  return TOOL_ACTION_LABELS.find(([pattern]) => pattern.test(name))?.[1] || name;
};
/** Момент, с которого сессия работает: из meta сессии, иначе — с момента наблюдения. */
const runningSinceMs = (session?: HerderSession) => {
  for (const key of ["running_since", "runningSince", "started_at", "startedAt"]) {
    const value = session?.meta?.[key];
    if (typeof value === "number" && Number.isFinite(value) && value > 0) return value > 1e11 ? value : value * 1000;
    if (typeof value === "string") {
      const parsed = Date.parse(value);
      if (Number.isFinite(parsed)) return parsed;
    }
  }
  return undefined;
};
function JsonMessageBlock({ json }: { json: string }) {
  const [copied, setCopied] = React.useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(json);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      setCopied(false);
    }
  };
  return <div className="json-message">
    <div className="json-message-head">
      <span className="json-message-label">JSON</span>
      <span className="json-message-hint">агент ответил данными — показан машиночитаемым видом</span>
      <button type="button" className="json-message-copy" onClick={() => void copy()}>{copied ? "Скопировано" : "Копировать"}</button>
    </div>
    <pre className="json-message-body">{json}</pre>
  </div>;
}
function MessageParts({ message, showReasoning, showTools, jsonRendering }: { message: SessionMessage; showReasoning: boolean; showTools: boolean; jsonRendering: boolean }) {
  const parts: SessionMessage["parts"] = message.parts.length > 0 ? message.parts : message.text ? [{ type: "text", text: message.text }] : [];
  return <>
    {parts.map((part, index) => {
      const partKey = `${message.id}:${index}`;
      if (part.type === "tool_call" || part.type === "tool_result") return null;
      if (part.type === "thinking") return showReasoning ? <details className="oc-disclosure" key={partKey}><summary>Размышления</summary><pre>{part.text}</pre></details> : null;
      if (visibleMessageAttachment(part)) return <MessageAttachment part={part} key={partKey} />;
      if (part.type === "text") {
        const { text, blocks } = chatParts(part.text || "");
        const answer = message.role === "assistant" ? parseWorkerAnswer(text) : undefined; const jsonText = !answer && jsonRendering ? formatJsonPayload(text) : undefined;
        return <div className="markdown-content" key={partKey}>
          {answer ? <WorkerAnswer answer={answer} /> : jsonText ? <JsonMessageBlock json={jsonText} /> : text && <Markdown>{text}</Markdown>}
          {!!blocks.length && <details className="service-note part-service-note">
            <summary className="service-note-head">Служебная часть</summary>
            {blocks.map((block,i)=><pre key={i} className="service-note-body">{block.label}{"\n"}{block.body}</pre>)}
          </details>}
        </div>;
      }
      return null;
    })}
  </>;
}

function hasVisibleMessage(message: SessionMessage, showReasoning: boolean, showTools: boolean): boolean {
  const parts = message.parts.length > 0 ? message.parts : message.text ? [{ type: "text" as const, text: message.text }] : [];
  return parts.some((part) => visibleMessageAttachment(part) || part.type === "text" && Boolean(part.text?.trim())
    || part.type === "thinking" && showReasoning
    || (part.type === "tool_call" || part.type === "tool_result") && showTools);
}
function CollapsibleMessage({ message, showReasoning, showTools, jsonRendering, collapseLongMessages, groupThinkingTools, forceExpanded, elapsedMs }: { elapsedMs?: number; message: SessionMessage; showReasoning: boolean; showTools: boolean; jsonRendering: boolean; collapseLongMessages: boolean; groupThinkingTools?: boolean; forceExpanded?: boolean }) {
  const [expanded, setExpanded] = React.useState(!collapseLongMessages);
  React.useEffect(() => { setExpanded(!collapseLongMessages); }, [collapseLongMessages]);
  const parts = message.parts.length > 0 ? message.parts : message.text ? [{ type: "text" as const, text: message.text }] : [];
  const segments = groupMessagePartSegments(parts);
  return <>
    {segments.map((segment, index) => {
      if (segment.kind === "activity") {
      const work = segment.parts.filter(p=>p.type==="thinking" ? showReasoning : showTools);
      if (!work.length) return null;
      const body = <MessageActivityRows key={`${message.id}:activity:${index}`} parts={segment.parts} showReasoning={showReasoning} showTools={showTools} />;
      if (!groupThinkingTools) return body;
      return <details className="oc-disclosure activity-group" key={`${message.id}:activity:${index}`}>
        <summary>{activitySummary(work,elapsedMs)}</summary>
        {body}
      </details>;
    }
      const contentMessage: SessionMessage = { ...message, id: `${message.id}:content:${index}`, text: "", parts: segment.parts };
      const segmentIsLong = isLongVisibleMessage(contentMessage, jsonRendering);
      const segmentCollapsed = segmentIsLong && !expanded && !forceExpanded;
      return <div className={`message-body ${segmentCollapsed ? "message-collapsed" : ""}`} key={contentMessage.id}>
        <MessageParts message={contentMessage} showReasoning={false} showTools={false} jsonRendering={jsonRendering} />
        {segmentCollapsed && <button type="button" className="message-expand" onClick={() => setExpanded(true)}>Показать полностью</button>}
        {collapseLongMessages && !segmentCollapsed && segmentIsLong && !forceExpanded && <button type="button" className="message-expand" onClick={() => setExpanded(false)}>Свернуть</button>}
      </div>;
    })}
  </>;
}

function ServiceNote({ label, message }: { label: string; message: SessionMessage }) {
  const [open, setOpen] = React.useState(false);
  const text = message.parts.map(part=>part.text).join("\n") || message.text;

  return <div className={`service-note ${open ? "service-note-open" : ""}`}>
    <button type="button" className="service-note-head" aria-expanded={open} onClick={() => setOpen((value) => !value)}><span className="service-note-label">Служебная часть</span></button>
    {open && <div className="service-note-body"><strong>{label}</strong><pre>{text}</pre></div>}
  </div>;
}

type ViewSettings = {viewCache:SessionViewCache;identity?:CacheIdentity;viewCacheSettings:ViewCacheSettings;setViewCacheSettings:(settings:ViewCacheSettings)=>void};
function App({viewCache,identity,viewCacheSettings,setViewCacheSettings}:ViewSettings) {
  const [listSettings, setListSettings] = React.useState<SessionListSettings>(() => readSessionListSettings(window.localStorage));
  React.useEffect(() => { writeSessionListSettings(window.localStorage, listSettings); }, [listSettings]);
  // Срез и среда живут в раскладке панели и в настройках списка. Здесь они
  // переносятся в ссылки, по которым сервер отбирает сессии: выбор владельца
  // должен менять запрос, а не только подсветку чипа.
  const externalSessionLink=isFleetSessionLink(window.location.search,readSessionFromHash());
  const directory=useFleetDirectory();
  // The catalog of the sessions says which sessions exist; the inventory of the
  // activity says which of them are working right now.
  const activity=useActiveActivity();
  const sessionPins = useSessionPins(directory.scope);
  const [remoteSelection,setRemoteSelection]=React.useState<MeshAddress>();
  const copyScope=identity?.scope??'', cacheHost=identity?.localHostId??'', [cacheEpoch,setCacheEpoch]=React.useState(0);
  const [copyTime,setCopyTime]=React.useState<number>();
  const [detailsVerified,setDetailsVerified]=React.useState(false);
  const [detailsFullVerified,setDetailsFullVerified]=React.useState(false);
  const scopeRef=React.useRef({scope:directory.scope,hostId:directory.localHostId});
  React.useEffect(()=>{const prior=scopeRef.current;scopeRef.current={scope:directory.scope,hostId:directory.localHostId};if(prior.scope!==directory.scope){const identityRoute=Boolean(copyScope&&cacheHost===directory.localHostId&&linkedLocalKey&&(!detailPin.current||detailPin.current.key!==linkedLocalKey||detailPin.current.hostId===cacheHost)), exactLocal=identityRoute||canAdoptLocalDetailScope(details,linkedLocalKey,directory.localHostId,prior.hostId,detailPin.current,!prior.scope&&detailsVerified&&!cachedDetails&&!detailsError&&!remoteSelection);if(detailsReadGateRef.current.adoptInitialScope(directory.scope,linkedLocalKey,selectionRevision,exactLocal))return;detailsReadGateRef.current.invalidate();setDetails(null);setDetailsVerified(false);setDetailsFullVerified(false);setCachedDetails(false);}},[directory.scope,directory.localHostId]);
  const [cachedDetails,setCachedDetails]=React.useState(false);
  const changeCacheSettings=(next:ViewCacheSettings)=>{setViewCacheSettings(next);try{writeViewCacheSettings(window.localStorage,next);}catch{}void viewCache.prune();};
  const [sessions, setSessions] = React.useState<HerderSession[]>([]);
  const sessionCatalogRef = React.useRef(sessions);
  sessionCatalogRef.current = sessions;
  const [initialAddress] = React.useState(()=>restoreAddress(window.location.hash));
  const [activeKey, setActiveKey] = React.useState(initialAddress.key);
  const [linkedTurnId, setLinkedTurnId] = React.useState<string | undefined>(() => readTurnFromHash());
  const activeKeyRef = React.useRef(activeKey);
  React.useLayoutEffect(() => { activeKeyRef.current = activeKey; }, [activeKey]);
  // сессия, выбранная через deep link (#/session/...) — не сбрасывается фильтром списка
  const [deepLinkKey, setDeepLinkKey] = React.useState<string | undefined>(() => readSessionFromHash());
  const detailPin = React.useRef<DetailPin | undefined>(initialAddress.key && initialAddress.hostId ? {key:initialAddress.key,hostId:initialAddress.hostId,scope:directory.scope} : undefined);
  React.useLayoutEffect(()=>{
    if (directory.scope && detailPin.current?.scope === '') detailPin.current.scope = directory.scope;
  },[directory.scope]);
  const [selectionRevision, reselect] = React.useReducer((n:number)=>n+1, 0);
  const selectSession = React.useCallback((key: string | undefined, hostId?: string) => {
    setLinkedTurnId(selectedTurn(window.location.hash,key,hostId));
    detailPin.current = key && hostId ? {key, hostId, scope:scopeRef.current.scope} : undefined;
    if (key && key === activeKeyRef.current) { detailsReadGateRef.current.invalidate(); setDetailsVerified(false); reselect(); }
    writeSessionToHash(key,hostId);
    setDeepLinkKey(key);
    setActiveKey(key);
  }, []);
  const [details, setDetails] = React.useState<SessionDetails | null>(null);
  const [detailsLoading, setDetailsLoading] = React.useState(false);
  const [detailsHydrating, setDetailsHydrating] = React.useState(false);
  const [detailsError, setDetailsError] = React.useState<string>();
  const linkedKey=externalSessionLink?(deepLinkKey??activeKey):(activeKey?.startsWith('mesh:')?activeKey:undefined);
  const linkedHost=linkedKey && pinnedHost(detailPin.current,linkedKey,directory.scope);
  const linkedResolution=React.useMemo(()=>linkedKey?resolveAddressLink(linkedKey,linkedHost,directory.rows.map(row=>row.address),identity?.localHostId||directory.localHostId,!directory.pending&&!directory.partial&&!directory.more,detailsVerified&&details?.session?[...sessions,details.session]:sessions):undefined,[linkedKey,linkedHost,directory.rows,directory.localHostId,identity?.localHostId,directory.pending,directory.partial,directory.more,sessions,detailsVerified,details?.session]);
  const linkedLocalKey=sessionReference(activeKey)?undefined:localSessionReadKey(linkedKey??activeKey,linkedResolution);
  const detailsReadGateRef = React.useRef(new DetailsReadGate());
  const [mobileView, setMobileView] = React.useState<"sessions" | "chat">(() => readPage() !== "chat" || /^#\/session(?:\/|$)/.test(window.location.hash) || readSessionFromHash() ? "chat" : "sessions");
  // На телефоне панель открывается тем, чем владелец закончил: открытая
  // сессия — это чат, а не список, который пришлось бы искать заново.
  const mobileStartRef = React.useRef(false);
  React.useEffect(() => {
    if (mobileStartRef.current) return;
    mobileStartRef.current = true;
    if (mobileView === "chat") return;
    if (!window.localStorage.getItem("agent-herder.active-session")) return;
    if (!window.matchMedia("(max-width: 900px)").matches) return;
    setMobileView("chat");
  }, [mobileView]);
  const [showReasoning, setShowReasoning] = React.useState(() => readDisplayPreference(window.localStorage, REASONING_DISPLAY_STORAGE_KEY));
  const [showTools, setShowTools] = React.useState(() => readDisplayPreference(window.localStorage, TOOLS_DISPLAY_STORAGE_KEY));
  React.useEffect(() => { writeDisplayPreference(window.localStorage, REASONING_DISPLAY_STORAGE_KEY, showReasoning); }, [showReasoning]);
  React.useEffect(() => { writeDisplayPreference(window.localStorage, TOOLS_DISPLAY_STORAGE_KEY, showTools); }, [showTools]);
  const [jsonRendering, setJsonRendering] = React.useState(() => !readJsonRenderingOptOut(window.localStorage));
  const [collapseLongMessages, setCollapseLongMessages] = React.useState(() => readCollapseLongMessages(window.localStorage));
  const [groupThinkingTools, setGroupThinkingTools] = React.useState(() => readDisplayPreference(window.localStorage, GROUP_THINKING_TOOLS_STORAGE_KEY));
  React.useEffect(() => { writeDisplayPreference(window.localStorage, GROUP_THINKING_TOOLS_STORAGE_KEY, groupThinkingTools); }, [groupThinkingTools]);
  React.useEffect(() => { writeCollapseLongMessages(window.localStorage, collapseLongMessages); }, [collapseLongMessages]);
  // Тёмная тема — по умолчанию. Значение уже выставлено инлайн-скриптом в index.html,
  // здесь только синхронизируем состояние с тем, что реально применено к документу.
  const [theme, setTheme] = React.useState<HerderTheme>(() => readTheme(window.localStorage));
  // выбор режима отправки запоминается сам по себе, отдельной галочки нет
  const [deliveryMode, setDeliveryMode] = React.useState<DeliveryMode>(() => readDefaultDeliveryMode(window.localStorage));
  const [deliveryModePinned, setDeliveryModePinned] = React.useState(() => readDeliveryModePinned(window.localStorage));
  // Раскладка панели: список чатов, шапка сессии и правая панель. Владелец
  // выбирает, что он видит, и выбор переживает перезагрузку страницы.
  const embeddedLhc=isEmbeddedLhc(window.location.search,window.self!==window.top);
  const [layout, setLayout] = React.useState(() => initialPanelLayout(window.location.search,window.self!==window.top));
  const showInspector = layout.inspectorOpen;
  const setShowInspector = React.useCallback((next: boolean | ((current: boolean) => boolean)) => {
    setLayout((current) => ({ ...current, inspectorOpen: typeof next === "function" ? next(current.inspectorOpen) : next }));
  }, []);
  const setLayoutField = React.useCallback(<K extends keyof PanelLayout>(key: K, value: PanelLayout[K]) => {
    setLayout((current) => ({ ...current, [key]: value }));
  }, []);
  // Быстрый срез списка: работают / ждут задачи / все. По умолчанию список
  // показывает ровно то, о чём говорит счётчик, — работающие сессии; выбор
  // владельца помнится вместе с раскладкой панели.
  const [scope,setScope]=React.useState("recent");
  const listStatusFilter = layout.listFilter;
  const setListStatusFilter = (status: SessionStatusFilter) => setLayoutField("listFilter", status);
  React.useEffect(() => { if(!embeddedLhc)writePanelLayout(layout); }, [layout,embeddedLhc]);
  const [sessionSettingsReturn, setSessionSettingsReturn] = React.useState<"autocontinue" | "autopilot">();
  const automationDialogRef = React.useRef<HTMLDivElement>(null);
  const [showStatistics, setShowStatistics] = React.useState(() => readPage() === "statistics");
  const [showJobs, setShowJobs] = React.useState(() => readPage() === "jobs");
  const [workSection, setWorkSection] = React.useState<WorkSection>(() => screensOf(readPage()).work);
  const [showQuota, setShowQuota] = React.useState(() => readPage() === "quota");
  const [showSearch, setShowSearch] = React.useState(() => readPage() === "search");
  const [showProjects, setShowProjects] = React.useState(() => ["projects","settings","harnesses","hooks"].includes(readPage()));
  // The screen of the settings has two tabs: the settings of the herder
  // and the models of the projects. The second tab belongs to the
  // Projects contour; the herder only gives it a place.
  const [settingsTab, setSettingsTab] = React.useState<"settings" | "harnesses" | "projects" | "hooks">(() => readPage() === "projects" ? "projects" : readPage() === "harnesses" ? "harnesses" : readPage() === "hooks" ? "hooks" : "settings");
  const [advancedSearchQuery, setAdvancedSearchQuery] = React.useState<string | undefined>(() => new URLSearchParams(window.location.search).get("q") || undefined);
  const consumeAdvancedSearchInitialQuery = React.useCallback(() => setAdvancedSearchQuery(undefined), []);
  const [showFleet, setShowFleet] = React.useState(() => readPage() === "machines");
  const [selectedCreationHostId,setSelectedCreationHostId] = React.useState<string>();
  const [showSessionSettings, setShowSessionSettings] = React.useState(false);
  const [showSessionSearch, setShowSessionSearch] = React.useState(false);
  const [sessionSearch, setSessionSearch] = React.useState(() => readSessionSearchPreferences(window.localStorage).query);
  React.useEffect(() => { writeSessionSearchPreferences(window.localStorage, { query: sessionSearch }); }, [sessionSearch]);
  const [permissionModeRead, setPermissionModeRead] = React.useState<PermissionModeRead>();
  const [permissionModeLoading, setPermissionModeLoading] = React.useState(false);
  const permissionModeReadOwner = React.useRef<string | undefined>(undefined);
  const automation = useAutomationSettings(api);
  const {autopilotPolicyDraft, runtimeSettingsDraft, loadAutopilotPolicy, loadRuntimeModels} = automation;
  const [autopilotOverview, setAutopilotOverview] = React.useState<{ global: boolean; harnesses: string[]; sessions: Array<{ harness: string; sessionId: string }> }>({ global: false, harnesses: [], sessions: [] });
  const autopilotOnByKey = React.useMemo(() => {
    const map = new Map<string, boolean>();
    for (const item of autopilotOverview.sessions) map.set(`${item.harness}:${item.sessionId}`, true);
    return map;
  }, [autopilotOverview]);
  const isSessionOnAutopilot = React.useCallback((harness: string, id: string) => {
    if (autopilotOverview.sessions.some((s) => s.harness === harness && s.sessionId === id)) return true;
    return autopilotOverview.global && autopilotOverview.harnesses.includes(harness);
  }, [autopilotOverview]);
  const [automationSettings, setAutomationSettings] = React.useState<"autocontinue" | "autopilot" | "launch-policy" | undefined>(() => ["autocontinue","autopilot","launch-policy"].includes(readPage()) ? readPage() as "autocontinue" | "autopilot" | "launch-policy" : undefined);
  const [collapsedChildren, setCollapsedChildren] = React.useState<Set<string>>(new Set());
  const draftHost = details?.session && keyOf(details.session) === activeKey ? details.session.hostId : undefined;
  const [composer, setComposer] = useHostDraft(activeKey, draftHost, "");
  const [goalCommandIssue, setGoalCommandIssue] = React.useState<string>();

  const [composerImages, setComposerImages] = useHostDraft<(UploadedImage & {reducedPhotoBytes?:number})[]>(activeKey, draftHost, []);
  const [queueEdit,setQueueEdit]=useHostDraft<{inputId:string;sessionKey:string;draft:string;images:UploadedImage[]} | undefined>(activeKey, draftHost, undefined);
  const [queueEditError,setQueueEditError]=React.useState('');
  const [deliveryMenuOpen, setDeliveryMenuOpen] = React.useState(false);
  const [imageUploading, setImageUploading] = React.useState(false);
  const [imageError, setImageError] = React.useState<string>();
  const imageInputRef = React.useRef<HTMLInputElement>(null);
  const fileInputRef = React.useRef<HTMLInputElement>(null);
  const composerTextareaRef = React.useRef<HTMLTextAreaElement>(null);
  React.useEffect(() => { setImageError(undefined); setQueueEditError(''); }, [activeKey, draftHost]);
  const [loading, setLoading] = React.useState(true);
  const [sessionsRefreshing, setSessionsRefreshing] = React.useState(false);
  const [sessionsTimingMs, setSessionsTimingMs] = React.useState<number>();
  const [latestTimingMs, setLatestTimingMs] = React.useState<number>();
  const [hydrateTimingMs, setHydrateTimingMs] = React.useState<number>();
  const initialSessionsStartedRef = React.useRef(performance.now());
  // очередь отправленных сообщений; режим доставки определяется автоматически по харнессу
  const [outbox, setOutboxState] = React.useState<OutboxEntry[]>(() => readStoredOutbox(window.localStorage));
  const outboxRef = React.useRef(outbox);
  const messageDispatcherRef = React.useRef(new MessageAdmissionDispatcher());
  const setOutbox = React.useCallback((update: React.SetStateAction<OutboxEntry[]>) => {
    const next = typeof update === "function" ? update(outboxRef.current) : update;
    outboxRef.current = next;
    setOutboxState(next);
  }, []);
  const statusMissesRef = React.useRef<Map<string, number>>(new Map());
  React.useEffect(() => { writeStoredOutbox(window.localStorage, outboxRef.current); }, [outbox]);
  React.useEffect(() => { writeJsonRenderingOptOut(window.localStorage, !jsonRendering); }, [jsonRendering]);
  const cancellingOutboxRef = React.useRef(new Set<string>());
  const [cancellingOutbox, setCancellingOutbox] = React.useState<Set<string>>(() => new Set<string>());
  // bounded-опрос статуса незавершённых сообщений активной сессии: только GET message-status,
  // повторные POST автоматически не отправляются никогда
  React.useEffect(() => {
    if (!activeKey) return;
    const controller = new AbortController();
    let polling = false;
    const pollEntry = async (item: OutboxEntry) => {
      try {
        const response = await fetch(outboxStatusUrl(activeKey, item.inputId, item.hostId), { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)]) });
        if (!response.ok) throw new Error(`status ${response.status}`);
        const payload: unknown = await response.json().catch(() => undefined);
        if (controller.signal.aborted) return;
        const patch = reconcileMessageStatus(payload, response.ok);
        statusMissesRef.current.delete(item.inputId);
        if (patch.status !== item.status || (patch.error !== undefined && patch.error !== item.error) || (patch.note !== undefined && patch.note !== item.note)) {
          setOutbox((current) => updateOutboxEntry(current, item.inputId, patch));
        }
        const polledJobId = readOutboxJobId(payload);
        if (polledJobId) setOutbox((current) => withOutboxJobId(current, item.inputId, polledJobId));
      } catch {
        if (controller.signal.aborted) return;
        // 404/502 статус-запроса не доказывает ни доставку, ни безопасность повторной отправки
        const misses = (statusMissesRef.current.get(item.inputId) || 0) + 1;
        statusMissesRef.current.set(item.inputId, misses);
        if (misses >= 3 && item.status !== "unknown") {
          statusMissesRef.current.delete(item.inputId);
          setOutbox((current) => updateOutboxEntry(current, item.inputId, { status: "unknown", note: "Сервер не подтверждает состояние этого сообщения. Исход доставки неизвестен — не повторяйте отправку без проверки." }));
        }
      }
    };
    const poll = async () => {
      if (polling || controller.signal.aborted) return;
      polling = true;
      try {
        const entries = hostOutbox(outboxRef.current, detailsHostId(details)).filter((entry) => entry.sessionKey === activeKey && isOutboxUnfinished(entry) && entry.status !== "ready" && entry.status !== "sending" && entry.status !== "unknown");
        for (const entry of entries) {
          if (controller.signal.aborted) break;
          await pollEntry(entry);
        }
      } finally { polling = false; }
    };
    poll();
    const timer = window.setInterval(poll, 2000);
    return () => { window.clearInterval(timer); controller.abort(); };
  }, [activeKey, detailsHostId(details)]);
  // отдельный флаг полёта для кнопки «Продолжить» (resume), не связанный с очередью отправки
  const [resumeSending, setResumeSending] = React.useState(false);
  const [stopSending, setStopSending] = React.useState(false);
  const [stopError, setStopError] = React.useState<string>();
  const creation = useCreateSession(api);
  const {showCreateSession, setShowCreateSession} = creation;
  // чип модели в композере: список моделей харнесса и результат смены
  const [harnessAdapters, setHarnessAdapters] = React.useState<CabinetAdapter[]>([]);
  const [modelMenuOpen, setModelMenuOpen] = React.useState(false);
  const [modelOptions, setModelOptions] = React.useState<string[]>([]);
  const [modelOptionsLoading, setModelOptionsLoading] = React.useState(false);
  const [modelOptionsHarness, setModelOptionsHarness] = React.useState<string>();
  const [modelSwitching, setModelSwitching] = React.useState(false);
  const [modelSwitchError, setModelSwitchError] = React.useState<string>();
  const [attachmentMenuOpen, setAttachmentMenuOpen] = React.useState(false);
  // Таймлайн моделей: какую модель выбрал пользователь и когда. Нативная сессия
  // отдаёт только текущую модель, поэтому «с какой моделью отправлено
  // сообщение» без этого таймлайна не восстановить.
  const [modelTimeline, setModelTimeline] = React.useState<ModelTimelineEntry[]>([]);
  const modelTimelineRef = React.useRef<ModelTimelineEntry[]>(modelTimeline);
  modelTimelineRef.current = modelTimeline;
  React.useEffect(() => {
    setModelTimeline(activeKey ? readModelTimeline(window.localStorage, activeKey) : []);
  }, [activeKey]);
  const recordSessionModel = React.useCallback((model: string, at = Date.now()) => {
    if (!activeKey) return;
    const base = readModelTimeline(window.localStorage, activeKey);
    const next = recordModelAt(base, at, model);
    writeModelTimeline(window.localStorage, activeKey, next);
    setModelTimeline(next);
  }, [activeKey]);
  const selectedModel = latestModel(modelTimeline);
  // Микроподпись модели под сообщением: наблюдённая на сообщении модель важнее
  // выбранной, иначе смена модели переписывает подпись старых сообщений.
  const modelCaption = (message?: SessionMessage, fallbackTimestamp?: string): { short: string; full: string } | undefined => {
    const observed = message?.model?.trim();
    const stamp = message?.timestamp ?? fallbackTimestamp;
    const parsed = stamp ? Date.parse(stamp) : Number.NaN;
    const model = observed
      || (Number.isFinite(parsed) ? modelAt(modelTimelineRef.current, parsed) ?? latestModel(modelTimelineRef.current) : undefined)
      || latestModel(modelTimelineRef.current);
    if (!model) return undefined;
    return { short: shortModelLabel(model).replace(/\$(?:max|high|low|enabled)$/, ""), full: modelOptionLabel(model) };
  };
  const [chatMenuOpen, setChatMenuOpen] = React.useState(false);
  const [showScrollToLatest, setShowScrollToLatest] = React.useState(false);
  const chatScrollRef = React.useRef<HTMLDivElement>(null);
  const shouldFollowRef = React.useRef(true), captureReading=React.useRef(()=>{});
  const [chatPage,setChatPage]=React.useState<ChatPage>();
  const [chatError,setChatError]=React.useState("");
  const params=new URLSearchParams({scope,status:listStatusFilter,host:listSettings.hostId||"",folder:listSettings.cwd,project:listSettings.project,harness:listSettings.harness,sort:listSettings.sort,includeFinished:listSettings.showAll?"1":"0",search:sessionSearch,startedBy:sessionSearch.trim()?"":listSettings.startedBy??"mine"});
  for(const pin of sessionPins.pins)params.append("pin",pin);
  const query=params.toString();
  const question=React.useRef(query);
  question.current=query;
  const storedList=useStoredList<ChatPage>(viewCache,copyScope,query,viewCacheSettings.hours>0);
  const chatPageRef=React.useRef<{key:string;page:ChatPage}|undefined>(undefined);
  const requestNumber=React.useRef(0);
  const pendingKey=React.useRef<string|undefined>(undefined);
  const sessionsLastReadRef = React.useRef(0);
  const loadSessions = React.useCallback(async (append=false):Promise<boolean> => {
    const key=question.current;
    const previous=chatPageRef.current?.key===key?chatPageRef.current.page:undefined;
    if(pendingKey.current===key || append && !previous?.nextCursor)return false;
    pendingKey.current=key;
    const id=++requestNumber.current;
    sessionsLastReadRef.current=Date.now();
    setSessionsRefreshing(true);
    const current=()=>question.current===key&&requestNumber.current===id;
    const read=async(limit:number,cursor?:string):Promise<ChatPage>=>{const query=new URLSearchParams(key);query.set("limit",String(limit));if(cursor)query.set("cursor",cursor);try{return await api<ChatPage>("/api/fleet/chats?"+query);}catch(error){if(!current())throw error;return api<ChatPage>("/api/sessions?panel=1&"+query);}};
    try {
      const answer=append?await read(SESSION_LIST_WINDOW,previous!.nextCursor!):await readSessionListWindow(previous?.sessions.length??0,read,current);
      if(!current()||!answer)return false;
      const rows=append && previous ? [...new Map([...previous.sessions,...answer.sessions].map(row=>[draftKey(keyOf(row),row.hostId),row])).values()] : answer.sessions;
      chatPageRef.current={key,page:{...answer,sessions:rows}};
      setChatPage(chatPageRef.current.page);
      setSessions(rows);
      setChatError("");
      setListSettings(current=>nextListSettings(current,answer));
      setActiveKey(current=>selectionAfterSessionRefresh(current,readSessionFromHash(),rows));
      setLoading(answer.warming && !rows.length);
      setSessionsTimingMs(performance.now()-initialSessionsStartedRef.current);
      return !answer.warming;
    } catch(error) {
      if(question.current===key && requestNumber.current===id){setChatError(`Не удалось обновить список чатов. ${readProblem(error)}`.trim());setLoading(false);}
      return false;
    } finally {if(requestNumber.current===id){pendingKey.current=undefined;setSessionsRefreshing(false);}}
  },[]);
  React.useEffect(()=>{
    const timer=setTimeout(()=>{void loadSessions();},100);
    const refresh=setInterval(()=>{if(!document.hidden)void loadSessions();},SESSION_LIST_REFRESH_MS);
    return ()=>{clearTimeout(timer);clearInterval(refresh);};
  },[query,loadSessions]);
  React.useEffect(()=>{if(copyScope&&chatPage&&!chatPage.warming&&!chatPage.partial&&chatPageRef.current?.key===query)void viewCache.put(copyScope,['chat-list',query],cacheableChatPage(chatPage));},[copyScope,query,chatPage,cacheEpoch]);
  const loadMoreSessions=()=>loadSessions(true);
  const {jobs, jobsLoading, jobsError, cancelWarnings, cancellingJobIds, loadJobs, cancelJob, activeJobsCount} = useJobs(api);

  const loadAutopilotOverview = React.useCallback(async () => {
    try {
      const overview = await api<{ global: boolean; harnesses: string[]; sessions: Array<{ harness: string; sessionId: string }> }>("/api/autopilot/overview");
      setAutopilotOverview({ global: Boolean(overview.global), harnesses: Array.isArray(overview.harnesses) ? overview.harnesses : [], sessions: Array.isArray(overview.sessions) ? overview.sessions : [] });
    } catch { /* overview is best-effort; the chat list simply omits the airplane icon */ }
  }, []);
  React.useEffect(() => { void loadAutopilotOverview(); }, [loadAutopilotOverview]);
  React.useEffect(() => {
    const timer = window.setInterval(() => void loadAutopilotOverview(), 15_000);
    return () => window.clearInterval(timer);
  }, [loadAutopilotOverview]);
  React.useEffect(() => { void loadAutopilotPolicy(); }, [loadAutopilotPolicy]);
  React.useEffect(() => {
    const host = activeKey ? pinnedHost(detailPin.current,activeKey,directory.scope) : undefined;
    if (activeKey) window.localStorage.setItem("agent-herder.active-session", sessionAddress(activeKey,host));
    else window.localStorage.removeItem("agent-herder.active-session");
    if(activeKey||!/^#\/session(?:\/|$)/.test(window.location.hash))writeSessionToHash(activeKey,host);
  }, [activeKey,selectionRevision,draftHost,directory.scope,detailsVerified]);
  React.useEffect(() => {
    const followHash = () => {
      const {key,hostId} = restoreAddress(window.location.hash);
      setLinkedTurnId(readTurnFromHash());
      if(key||!/^#\/session(?:\/|$)/.test(window.location.hash))selectSession(key,hostId);else {setActiveKey(undefined);setDeepLinkKey(undefined);}
      setRemoteSelection(undefined);
      setMobileView(key||/^#\/session(?:\/|$)/.test(window.location.hash) ? "chat" : "sessions");
    };
    window.addEventListener("hashchange", followHash);
    return () => window.removeEventListener("hashchange", followHash);
  }, []);
  const routingHost=cacheHost||directory.localHostId; const loadDetails = React.useCallback(async (key: string, hydrateFull = true, pendingLookup = false, poll = false) => {
    const requestId = detailsReadGateRef.current.begin(key, hydrateFull, poll);
    if (requestId === undefined) return;
    const { harness, id } = splitKey(key), requestScope=scopeRef.current.scope;
    const base = `/api/sessions/${encodeURIComponent(harness)}/${encodeURIComponent(id)}/details`;
    const runtimeHostId = pinnedHost(detailPin.current, key, requestScope, resolveDetailHost(sessionCatalogRef.current, harness, id, routingHost));
    const stored=readCachedLocalCopy(viewCache,copyScope,cacheHost,runtimeHostId,harness,id), cached=stored.then(row=>row?.value);
    let liveLoaded=false, fullLoaded=false, readyCache:SessionDetails|undefined; setDetailsError(undefined);
    if(hydrateFull)setDetailsVerified(false);
    void stored.then(row=>{readyCache=row?.value;if(hydrateFull&&row&&detailsReadGateRef.current.isCurrent(requestId)&&!liveLoaded){setDetails(row.value);setCachedDetails(true);setCopyTime(row.savedAt);setDetailsLoading(false);}});
    // Keep the open transcript visible during background refreshes.
    if (hydrateFull) {
      setDetailsFullVerified(false);
      setDetailsLoading(true);
      setDetailsHydrating(false);
      setLatestTimingMs(undefined);
      setHydrateTimingMs(undefined);
      setDetails((current) => current?.session && runtimeHostId && current.session.hostId === runtimeHostId && keyOf(current.session) === key ? current : null);
    }
    try {
      const latestStartedAt = performance.now();
      const latest = await api<SessionDetails>(`${base}?${detailQuery(12, true, runtimeHostId)}`);
      latest.messages = normalizeSessionMessages(latest.messages);
      if (!detailsReadGateRef.current.isCurrent(requestId)) return;
      if(latest.session?.id!==id||latest.session?.harness!==harness||(runtimeHostId!==undefined&&latest.session?.hostId!==runtimeHostId))throw new Error('Не удалось подтвердить выбранную сессию');
      const priorCache = runtimeHostId === latest.session.hostId ? cached : readCachedLocalCopy(viewCache,copyScope,cacheHost,latest.session.hostId,harness,id).then(row=>row?.value);
      const priorPin = detailPin.current;
      detailPin.current = {key, scope:scopeRef.current.scope, hostId:latest.session.hostId};
      captureReading.current();liveLoaded=true;setCachedDetails(false);setDetailsVerified(true);
      setLatestTimingMs(performance.now() - latestStartedAt);
      setDetails(current=>mergeLocalDetailTail(priorPin?.scope===scopeRef.current.scope&&sameLocalDetail(current,latest.session.hostId,harness,id)?current:readyCache,latest));
      const tailCurrent = () => detailsReadGateRef.current.isCurrent(requestId)&&!fullLoaded;
      retainLocalDetailTail(viewCache,copyScope,cacheHost,latest,priorCache,tailCurrent,prefix=>setDetails(current=>tailCurrent()&&sameLocalDetail(current,latest.session.hostId,harness,id)?mergeLocalDetailTail(prefix,current):current));
      setDetailsLoading(false);
      if (!hydrateFull) return;
      setDetailsHydrating(true);
      await new Promise((resolve) => window.setTimeout(resolve, 40));
      if (!detailsReadGateRef.current.isCurrent(requestId)) return;
      const hydrateStartedAt = performance.now();
      const full = await api<SessionDetails>(`${base}?${detailQuery(50, false, latest.session.hostId)}`);
      full.messages = normalizeSessionMessages(full.messages);
      if (!detailsReadGateRef.current.isCurrent(requestId)) return;
      setHydrateTimingMs(performance.now() - hydrateStartedAt);
      if(full.session?.id!==id||full.session?.harness!==harness||full.session?.hostId!==latest.session.hostId)throw new Error('Не удалось подтвердить выбранную сессию');
      captureReading.current();fullLoaded=true;setDetails(full);
      setDetailsFullVerified(true);
      if(copyScope&&full.session.hostId===cacheHost)void viewCache.put(copyScope,{hostId:cacheHost,harness,nativeSessionId:id},cacheableLocalDetails(full));
    } catch (error) {
      if (!detailsReadGateRef.current.isCurrent(requestId)) return;
      setDetailsError(pendingLookup&&!liveLoaded?'Определяю машину сессии. Часть списка ещё не загружена.':(error as Error).message);
    } finally {
      if (detailsReadGateRef.current.isCurrent(requestId)) { setDetailsLoading(false); setDetailsHydrating(false); }
      if (detailsReadGateRef.current.finish(requestId)) void loadDetails(key, false);
    }
  }, [routingHost,viewCache,copyScope,cacheHost]);
  // Browser histories are stale-while-revalidate in BezHarness. A cached
  // transcript is shown immediately; this light poll paints newer replies
  // without reloading the remote Chrome tab or clearing the old messages.
  React.useEffect(() => {
    if (!activeKey || pausesDetailPolling(detailsError) || !/^(chatgpt|zai):/.test(activeKey)) return;
    const timer = window.setInterval(() => { void loadDetails(activeKey, false, false, true); }, 8_000);
    return () => window.clearInterval(timer);
  }, [activeKey, loadDetails, detailsError]);
  React.useEffect(() => {
    if(detailsReadGateRef.current.consumeScopeAdoption(linkedLocalKey,selectionRevision))return;
    if (!linkedLocalKey) {
      detailsReadGateRef.current.invalidate();setDetails(null);setDetailsFullVerified(false);setDetailsLoading(false);setDetailsHydrating(false);setLatestTimingMs(undefined);setHydrateTimingMs(undefined);
      setDetailsError(linkedResolution?.kind==='ambiguous'?'Эта сессия найдена на нескольких машинах. Нужна ссылка с точной машиной.':linkedResolution?.kind==='invalid'?'Некорректная ссылка на сессию.':linkedResolution?.kind==='pending'?'Определяю машину сессии. Часть списка ещё не загружена.':undefined);
      return;
    }
    void loadDetails(linkedLocalKey,true,linkedResolution?.kind==='pending');
  }, [linkedLocalKey, loadDetails, selectionRevision, directory.scope]); useSessionReference(activeKey, selectionRevision, api, selectSession, setDetailsError);
  React.useEffect(() => {
    let sessionTimer = 0;
    let jobTimer = 0;
    let detailTimer = 0;
    const scheduleSessions = (immediate = false) => {
      if (sessionTimer && !immediate) return;
      if (sessionTimer) window.clearTimeout(sessionTimer);
      const refresh = () => {
        sessionTimer = 0;
        if (document.hidden) return;
        const delay = immediate ? 0 : sessionListRefreshDelay(sessionsLastReadRef.current, Date.now());
        if (delay > 0) { sessionTimer = window.setTimeout(refresh, delay); return; }
        void loadSessions().catch(() => {});
      };
      sessionTimer = window.setTimeout(refresh, immediate ? 120 : sessionListRefreshDelay(sessionsLastReadRef.current, Date.now()));
    };
    const scheduleJobs = () => {
      if (jobTimer) return;
      jobTimer = window.setTimeout(() => { jobTimer = 0; void loadJobs(); }, 120);
    };
    const scheduleDetails = () => {
      if (!linkedLocalKey || detailTimer) return;
      detailTimer = window.setTimeout(() => { detailTimer = 0; void loadDetails(linkedLocalKey, false); }, 90);
    };
    const storedCursor = Number.parseInt(window.localStorage.getItem("agent-herder.event-cursor") || "0", 10);
    const cursor = Number.isFinite(storedCursor) && storedCursor > 0 ? storedCursor : 0;
    const stream = new EventSource(`/api/events/stream?after=${cursor}`);
    stream.onmessage = (message) => {
      try {
        const event = JSON.parse(message.data) as { control?: string; latestSequence?: number; sequence?: number; uri?: string; action?: string };
        if (event.control === "reset") {
          if (typeof event.latestSequence === "number") window.localStorage.setItem("agent-herder.event-cursor", String(event.latestSequence));
          scheduleSessions(); scheduleJobs(); scheduleDetails();
          return;
        }
        if (typeof event.sequence === "number") window.localStorage.setItem("agent-herder.event-cursor", String(event.sequence));
        const uri = event.uri || "";
        if (uri.startsWith("herder://jobs")) scheduleJobs();
        if (uri.startsWith("herder://sessions") || uri.startsWith("herder://coordination") || uri.startsWith("herder://human-requests")) {
          scheduleSessions(uri.startsWith("herder://sessions/") && (event.action === "created" || event.action === "deleted"));
          scheduleDetails();
        }
      } catch { /* malformed event; fallback refresh still runs */ }
    };
    return () => {
      stream.close();
      if (sessionTimer) window.clearTimeout(sessionTimer);
      if (jobTimer) window.clearTimeout(jobTimer);
      if (detailTimer) window.clearTimeout(detailTimer);
    };
  }, [linkedLocalKey, loadDetails, loadJobs, loadSessions]);
  React.useLayoutEffect(() => {
    const element = chatScrollRef.current;
    if (!element || !shouldFollowRef.current) return;
    let secondFrame = 0;
    const frame = requestAnimationFrame(() => {
      if (!shouldFollowRef.current) return;
      element.scrollTop = element.scrollHeight;
      secondFrame = requestAnimationFrame(() => {
        if (shouldFollowRef.current) element.scrollTop = element.scrollHeight;
        setShowScrollToLatest(false);
      });
    });
    return () => { cancelAnimationFrame(frame); if (secondFrame) cancelAnimationFrame(secondFrame); };
  }, [activeKey, details?.messages.length, details?.children?.length, outbox, showReasoning, showTools, jsonRendering]);

  const detailTarget = activeKey ? splitKey(activeKey) : undefined;
  const detailAttributes = verifiedDetailAttributes(
    detailTarget && activeKey ? { ...detailTarget, hostId: pinnedHost(detailPin.current, activeKey, directory.scope) } : undefined,
    details?.session, detailsVerified && detailsFullVerified && !cachedDetails && !detailsError && !detailsLoading && !detailsHydrating,
  );
  const activeSessionBase = details?.session && keyOf(details.session) === activeKey ? details.session : sessions.find((session) => keyOf(session) === activeKey);
  // The header of the chat shows the activity the inventory proves, not the
  // status of the catalog, so a working session is not read as idle.
  const activeSession = React.useMemo(()=>{
    if(!activeSessionBase) return activeSessionBase;
    const merged=mergeActiveActivity([activeSessionBase],activity.snapshot.confirmed,{hostId:directory.localHostId})[0];
    return (merged??activeSessionBase) as HerderSession;
  },[activeSessionBase,activity.snapshot.confirmed,directory.localHostId]);
  const refreshPermissionModeState = React.useCallback(async () => {
    const session = activeSession;
    if (!showInspector || !session?.hostId) {
      permissionModeReadOwner.current = undefined;
      setPermissionModeRead(undefined);
      return;
    }
    const owner = JSON.stringify([session.hostId, session.harness, session.id]);
    permissionModeReadOwner.current = owner;
    setPermissionModeRead(undefined);
    setPermissionModeLoading(true);
    try {
      const raw = await api<unknown>(`/api/sessions/${encodeURIComponent(session.harness)}/${encodeURIComponent(session.id)}/permissions?hostId=${encodeURIComponent(session.hostId)}`);
      if (permissionModeReadOwner.current !== owner) return;
      const result = decodeReadonlyPermissionMode(raw, {hostId:session.hostId,harness:session.harness,sessionId:session.id});
      setPermissionModeRead(result);
    } catch (error) {
      if (permissionModeReadOwner.current !== owner) return;
      setPermissionModeRead({ available: false, reason: (error as Error).message });
    } finally {
      if (permissionModeReadOwner.current === owner) setPermissionModeLoading(false);
    }
  }, [activeSession?.hostId, activeSession?.harness, activeSession?.id, showInspector]);
  React.useEffect(() => { void refreshPermissionModeState(); }, [refreshPermissionModeState]);
  // Факты работы сессии нужны только правой панели: пока её нет, панель их не читает.
  const sessionFacts = useSessionFacts(activeSession, showInspector, details?.messages.length ?? 0);
  // Машины флота для блока рабочего места: подпись машины и её точный идентификатор.
  const workTargetHosts = React.useMemo(() => directory.hosts.map((host) => ({ hostId: host.hostId, label: host.label })), [directory.hosts]);
  // Модель, с которой уйдёт следующий ответ: выбранная пользователем иначе
  // текущая нативная. Пока выбранная не совпала с нативной, это видно по подписи.
  const composerModel = selectedModel ?? activeSession?.model;
  const composerModelPending = Boolean(selectedModel && activeSession?.model && selectedModel !== activeSession.model);
  const localTranscriptAddress=React.useMemo<MeshAddress|undefined>(()=>localTranscriptAddressFor(directory.localHostId,activeSession,remoteSelection),[activeSession?.harness,activeSession?.id,activeSession?.remote,directory.localHostId,remoteSelection]);
  const sessionHistoryKnownEmpty = Boolean(detailsVerified && detailsFullVerified && !cachedDetails && activeSession && details
    && details.session?.id === activeSession.id && details.session?.harness === activeSession.harness
    && details.messages.length === 0 && details.history?.complete === true && details.history.source !== "unavailable");
  const localTranscriptKey=localTranscriptAddress?JSON.stringify([localTranscriptAddress.hostId,localTranscriptAddress.harness,localTranscriptAddress.nativeSessionId]):"";
  const localTranscriptOwnerRef=React.useRef<TranscriptRequestOwner|null>(null);if(!localTranscriptOwnerRef.current)localTranscriptOwnerRef.current=new TranscriptRequestOwner(localTranscriptKey);localTranscriptOwnerRef.current.setSession(localTranscriptKey);
  const [localTranscript,setLocalTranscript]=React.useState<TranscriptView>(),[localTranscriptError,setLocalTranscriptError]=React.useState(""),[localTranscriptLoading,setLocalTranscriptLoading]=React.useState(false);
  const currentLocalTranscript=localTranscriptAddress?transcriptForAddress(localTranscript,localTranscriptAddress):undefined;
  const {rememberPosition,scrolledUp}=useHistoryScroll(chatScrollRef,currentLocalTranscript), capture=useReadingAnchor(chatScrollRef,activeKey,currentLocalTranscript??details); captureReading.current=()=>{if(!shouldFollowRef.current)capture();};
  const readLocalTranscript=React.useCallback(async(cursor?:string,update:TranscriptUpdate=cursor===undefined?"replace":"older")=>{
    const address=localTranscriptAddress;if(!address)return;
    const key=JSON.stringify([address.hostId,address.harness,address.nativeSessionId]),owner=localTranscriptOwnerRef.current!;
    if(update==="replace")owner.cancel(key);
    const token=owner.begin(key);if(!token)return;
    const owns=()=>owner.isCurrent(token);
    setLocalTranscriptError("");setLocalTranscriptLoading(true);
    try{
      const response=await fetchIntegratorTranscriptPage({address,expectedHostId:address.hostId,cursor,latest:latestHistoryHarnesses.has(address.harness)});
      if(!owns())return;
      captureReading.current();if(response.transcript.order==="latest" && (cursor || update==="refresh"))rememberPosition(update==="refresh");
      setLocalTranscript(current=>mergeTranscriptPageIfCurrent(current,response.transcript,owner,token,update));
    }catch(error){if(owns()){const message=error instanceof Error?error.message:"Свежая история сессии недоступна.";setLocalTranscriptError(current=>transcriptValueIfCurrent(current,message,owner,token));}}
    finally{if(owner.finish(token))setLocalTranscriptLoading(current=>transcriptValueIfCurrent(current,false,owner,token));}
  },[localTranscriptAddress,rememberPosition]);
  React.useEffect(()=>{
    setLocalTranscript(undefined);setLocalTranscriptError("");
    if(!localTranscriptAddress)return;
    if(sessionHistoryKnownEmpty){setLocalTranscriptLoading(false);return;}
    void readLocalTranscript();
    return()=>localTranscriptOwnerRef.current?.cancel(localTranscriptKey);
  },[localTranscriptKey,readLocalTranscript,sessionHistoryKnownEmpty]);
  useHistoryUpdates(localTranscriptAddress&&latestHistoryHarnesses.has(localTranscriptAddress.harness)?localTranscriptKey:"",
    detailsVerified&&!cachedDetails&&details&&details.session?.id===localTranscriptAddress?.nativeSessionId&&details.session?.harness===localTranscriptAddress?.harness
      ? details.messages.at(-1)?.id??"" : undefined,
    !!currentLocalTranscript&&!localTranscriptLoading,()=>void readLocalTranscript(undefined,"refresh"));
  const turnFocusKey=linkedTurnId&&localTranscriptAddress?JSON.stringify([localTranscriptAddress.hostId,localTranscriptAddress.harness,localTranscriptAddress.nativeSessionId,linkedTurnId]):"";
  const turnFocusPagesRef=React.useRef<{key:string;pages:number}>({key:"",pages:0});
  const turnFocusExhausted=turnFocusKey!==""&&turnFocusPagesRef.current.key===turnFocusKey&&turnFocusPagesRef.current.pages>=20;
  React.useEffect(()=>{
    if(!turnFocusKey||!currentLocalTranscript||!linkedTurnId)return;
    if(turnFocusPagesRef.current.key!==turnFocusKey)turnFocusPagesRef.current={key:turnFocusKey,pages:0};
    const exactIndex=firstEventIndexForTurn(currentLocalTranscript.events,linkedTurnId);
    if(exactIndex!==undefined){
      const event=currentLocalTranscript.events[exactIndex];
      const target=Array.from(chatScrollRef.current?.querySelectorAll<HTMLElement>("[data-turn-id]")??[]).find(element=>element.dataset.turnId===event.turnId);
      target?.scrollIntoView({block:"center"});
      return;
    }
    if(currentLocalTranscript.nextCursor&&!localTranscriptLoading&&turnFocusPagesRef.current.pages<20){
      turnFocusPagesRef.current.pages++;
      void readLocalTranscript(currentLocalTranscript.nextCursor);
    }
  },[turnFocusKey,currentLocalTranscript,linkedTurnId,localTranscriptLoading,readLocalTranscript]);
  const {autopilotSession, autopilotSessionSaving, autopilotSessionError, toggleAutopilotSession, inheritAutopilotSession, refreshAutopilotSession,
    sessionAutostart, sessionAutostartSaving, sessionAutostartError, toggleSessionAutostart, inheritSessionAutostart, refreshSessionAutostart} = useSessionAutomation(api, activeSession);
  const freshPage=chatPageRef.current?.key===query&&!(chatPage?.warming&&storedList)?chatPage:undefined, currentPage=freshPage??storedList?.value;
  const listOptions=chatPage?.options??{hosts:[],cwds:[],projects:[],harnesses:[]};
  const effectiveListSettings=currentPage?.applied??chatFilters(params,listOptions);
  const visibleSessionEntries=React.useMemo(()=>{
    const rows=currentPage?.sessions??[];
    const parents=new Map(rows.map(r=>[keyOf(r),r.meta?.parentSessionKey]));
    const hasChildren=new Set(parents.values());
    return rows.flatMap(session=>{
      let ancestor=session.meta?.parentSessionKey;
      const seen=new Set<string>();
      while(ancestor && parents.has(ancestor) && !seen.has(ancestor)){
        if(collapsedChildren.has(ancestor) && !sessionPins.pins.includes(sessionPinKey(session)??""))return [];
        seen.add(ancestor);ancestor=parents.get(ancestor);
      }
      return [{session,depth:seen.size,hasChildren:hasChildren.has(keyOf(session))}];
    });
  },[currentPage,collapsedChildren,sessionPins.pins]);
  const quickFilterCounts=currentPage?.counts;
  React.useEffect(() => {
    // Nobody chose a chat yet: the start page shows the welcome, not a chat picked for the person.
    if (currentPage && shouldClearSelection(activeKey, deepLinkKey, visibleSessionEntries.map(({session}) => keyOf(session)))) selectSession(undefined);
  }, [activeKey, visibleSessionEntries, deepLinkKey, selectSession]);
  const saveAutopilotPolicy = () => automation.saveAutopilotPolicy(activeSession ? refreshAutopilotSession : undefined);
  const toggleContinuationHarness = (harness: AutocontinueHarness) => automation.toggleContinuationHarness(harness, activeSession?.harness === harness ? refreshSessionAutostart : undefined);
  React.useEffect(() => { if (automationSettings) void loadRuntimeModels(); }, [automationSettings, loadRuntimeModels]);
  const toggleGlobalContinuation = () => automation.toggleGlobalContinuation(activeSession && AUTOCONTINUE_HARNESSES.has(activeSession.harness) ? refreshSessionAutostart : undefined);
  const openCreateSession = () => {
    void creation.prepare(sessions, selectedCreationHostId, listSettings.cwd);
    setShowJobs(false);
    setWorkSection(undefined);
    setShowStatistics(false);
    setShowQuota(false);
    setAutomationSettings(undefined);
    setMobileView("chat");
    setShowFleet(false);
    setRemoteSelection(undefined);
    setShowCreateSession(true);
  };
  const createNewSession = () => creation.createNewSession((harness, sessionId, hostId, task) => {
    setListSettings((current) => ({ ...current, harness, cwd: "", sort: current.sort, showAll: true }));
    const key = `${harness}:${sessionId}`;
    selectSession(key, hostId);
    setMobileView("chat");
    setSelectedCreationHostId(undefined);
    // The first message takes the road of every other one: a queued or lost answer stays visible in the chat.
    const inputId = newInputId();
    void submitOutboxEntry(key, task, "queue", inputId, [], { inputId, sessionKey: key, hostId, text: task, mode: "queue", createdAt: Date.now(), status: "ready" });
    // The active-key effect loads this exact chat while the list refreshes.
    // A slow unrelated adapter must not leave the user in the old chat.
    void loadSessions();
  });

  const {statistics, statisticsLoading, statisticsError, statisticsDays, loadStatistics, changeStatisticsDays} = useStatistics(api, showStatistics);
  const page = showSearch ? "search" : showProjects ? settingsTab : showFleet ? "machines" : workSection ? workSection : showJobs ? "jobs" : showStatistics ? "statistics" : showQuota ? "quota" : automationSettings || "chat";
  React.useEffect(()=>{
    if(!shouldRestoreSessionLink(page)){setRemoteSelection(undefined);return;}
    if(!linkedResolution)return;
    if(linkedResolution.kind==='remote'){
      const address=linkedResolution.address;
      setRemoteSelection(current=>current&&JSON.stringify(current)===JSON.stringify(address)?current:address);
      const key=`mesh:${JSON.stringify([address.hostId,address.harness,address.nativeSessionId])}`;
      writeSessionToHash(key);setDeepLinkKey(key);setActiveKey(key);setMobileView('chat');
    }else{
      setRemoteSelection(undefined);
      if(linkedResolution.kind==='local'&&linkedResolution.key!==activeKey){setDeepLinkKey(linkedResolution.key);setActiveKey(linkedResolution.key);}
    }
  },[linkedResolution,activeKey,page]);
  const pageRef = React.useRef<HerderPage>(readPage());
  React.useEffect(() => {
    if (pageRef.current === page) return;
    pageRef.current = page;
    const url = new URL(window.location.href);
    url.pathname = pagePath(page);
    url.searchParams.delete("page");
    if (page !== "questions") url.searchParams.delete("question"); if (page !== "unfinished") url.searchParams.delete("plan");
    if (page !== "search") for (const key of ["q","harness","from","to","project"]) url.searchParams.delete(key);
    history.pushState(null, "", url);
  }, [page]);
  React.useEffect(() => { const path = window.location.pathname === "/" ? legacyPagePath(window.location.search) : undefined; if (!path) return; const url = new URL(window.location.href); url.pathname = path; url.searchParams.delete("page"); history.replaceState(null, "", url); }, []);
  React.useEffect(() => {
    const followPage = () => {
      const next = readPage(); pageRef.current = next; goToRef.current(next);
      if (next === "search") setAdvancedSearchQuery(new URLSearchParams(window.location.search).get("q") || undefined);
    };
    window.addEventListener("popstate", followPage);
    return () => window.removeEventListener("popstate", followPage);
  }, []);
  /** Единственный переход между разделами: меню, шторка «Ещё» и кнопка «Назад» браузера. */
  const goTo = (next: HerderPage) => {
    const open = screensOf(next);
    setShowSearch(open.search); setShowFleet(open.fleet);
    setShowJobs(open.jobs); setWorkSection(open.work); setShowStatistics(open.statistics); setShowQuota(open.quota);
    setShowProjects(open.settingsTab !== undefined); if (open.settingsTab) setSettingsTab(open.settingsTab);
    setAutomationSettings(open.automation);
    setShowCreateSession(false); setShowSessionSearch(false); setChatMenuOpen(false); setMobileView("chat");
    if (next !== "chat") setRemoteSelection(undefined);
  };
  const goToRef = React.useRef(goTo); goToRef.current = goTo;

  const runAction = async (action: "resume" | "stop" | "recover") => {
    if(!detailsVerified||cachedDetails)return;
    if (!activeKey || (action === "resume" && resumeSending) || (action === "stop" && stopSending)) return;
    if (action === "resume") setResumeSending(true);
    if (action === "stop") { setStopSending(true); setStopError(undefined); }
    if (action === "stop" && activeSession?.hostId) messageDispatcherRef.current.cancelPending(draftKey(activeKey, activeSession.hostId));
    const { harness, id } = splitKey(activeKey);
    try {
      if (action === "stop" && nativeCapabilities?.stableInputIdRequired) {
        if (!activeSession?.hostId || activeSession.harness !== harness || activeSession.id !== id) throw new Error("Сессия остановки не подтверждена.");
        const lastInput = details?.messages.slice().reverse().find(message => message.role === "user");
        await requestBrowserStop({ hostId: activeSession.hostId, harness, id }, lastInput?.id, window.localStorage);
        await loadSessions();
        await loadDetails(activeKey);
        return;
      }
      if (action === "resume" && ["codex", "zcode", "fast-agent"].includes(harness)) {
        const intent = planContinuation(continuationEntries(outboxRef.current, activeSession?.hostId), activeKey);
        if (!intent.alreadyPending && !messageDispatcherRef.current.hasPending(intent.inputId)) {
          await submitOutboxEntry(activeKey, intent.text, "queue", intent.inputId);
        }
        return;
      }
      const result = await api<{ job?: HerderJob }>(`/api/sessions/${encodeURIComponent(harness)}/${encodeURIComponent(id)}/${action}`, { method: "POST", body: JSON.stringify({ humanRequested: action !== "stop", ...(action === "resume" && (harness === "codex" || harness === "zcode" || harness === "fast-agent") ? { message: "Продолжи текущую задачу в этой же сессии. Если задача уже завершена, кратко сообщи результат." } : {}) }) });
      if (action === "recover" && result.job) {
        setShowJobs(true);
        setShowStatistics(false);
        setShowQuota(false);
        await loadJobs();
        return;
      }
      await loadSessions();
      await loadDetails(activeKey);
    } catch (error) {
      if (action === "stop") setStopError((error as Error).message);
      else throw error;
    } finally {
      if (action === "resume") setResumeSending(false);
      if (action === "stop") setStopSending(false);
    }
  };
  // Тема применяется мгновенно: меняется только атрибут темы у документа, данные не перезапрашиваются.
  const selectTheme = (next: HerderTheme) => {
    applyTheme(document.documentElement, next);
    writeTheme(window.localStorage, next);
    setTheme(next);
  };
  // capabilities.modelSwitch решает, показывать ли чип вообще: неподдерживаемый харнесс прячем.
  React.useEffect(() => {
    let cancelled = false;
    void api<{ adapters?: CabinetAdapter[] }>("/api/adapters")
      .then((result) => { if (!cancelled) setHarnessAdapters(Array.isArray(result.adapters) ? result.adapters : []); })
      .catch(() => { if (!cancelled) setHarnessAdapters([]); });
    return () => { cancelled = true; };
  }, []);
  const modelSwitchHarness = activeSession?.harness && modelSwitchSupported(harnessAdapters, activeSession.harness) ? activeSession.harness : undefined;
  const serviceTierControl = useServiceTierControl({
    sessionId: activeSession?.id ?? "",
    hostId: directory.localHostId ?? "",
    request: api,
    enabled: activeSession?.harness === "codex" && !remoteSelection && Boolean(directory.localHostId)
      && (!activeSession.hostId || activeSession.hostId === directory.localHostId),
  });
  const loadModelOptions = React.useCallback(async (harness: string) => {
    setModelOptionsLoading(true);
    setModelSwitchError(undefined);
    try {
      const result = await api<{ models?: string[] }>(`/api/models?harness=${encodeURIComponent(harness)}`);
      setModelOptions(Array.isArray(result.models) ? result.models : []);
      setModelOptionsHarness(harness);
    } catch (error) {
      setModelOptions([]);
      setModelSwitchError(`Не удалось загрузить список моделей: ${(error as Error).message}`);
    } finally {
      setModelOptionsLoading(false);
    }
  }, []);
  const toggleModelMenu = () => {
    if (modelMenuOpen) { setModelMenuOpen(false); return; }
    if (!modelSwitchHarness) return;
    setModelMenuOpen(true);
    setModelSwitchError(undefined);
    void loadModelOptions(modelSwitchHarness);
  };
  const changeSessionModel = async (model: string) => {
    if (!detailsVerified || cachedDetails || !activeKey || !modelSwitchHarness || modelSwitching) return;
    setModelSwitching(true);
    setModelSwitchError(undefined);
    try {
      const outcome = await requestModelChange(fetch, splitKey(activeKey).harness, splitKey(activeKey).id, model);
      if (!outcome.ok) { setModelSwitchError(outcome.message); return; }
      // Выбор пользователя фиксируем сами: нативная сессия обновит свою модель
      // не сразу, и без записи сообщение ушло бы со старой подписью.
      recordSessionModel(model);
      setModelMenuOpen(false);
      await loadDetails(activeKey);
    } catch (error) {
      setModelSwitchError(`Не удалось сменить модель: ${(error as Error).message}`);
    } finally {
      setModelSwitching(false);
    }
  };
  React.useEffect(() => { setModelMenuOpen(false); setModelSwitchError(undefined); }, [activeKey]);
  React.useEffect(() => { setAttachmentMenuOpen(false); }, [activeKey]);
  const readOnlySession = !detailsVerified || cachedDetails || activeSession?.meta?.readOnly === true;
  const archivedSession = activeSession?.status === "archived" || activeSession?.meta?.archived === true;
  const visualizationUrl = activeSession
    ? `/api/sessions/${encodeURIComponent(activeSession.harness)}/${encodeURIComponent(activeSession.id)}/visualization`
    : undefined;
  const latestMessage = details?.messages[details.messages.length - 1];
  const latestToolPart = [...(latestMessage?.parts || [])].reverse().find((part) => part.type === "tool_call" || part.type === "tool_result");
  // очередь отправленных сообщений активной сессии; композер остаётся свободным, пока сообщения в полёте
  const scopedOutbox = React.useMemo(() => hostOutbox(outbox, activeSession?.hostId), [outbox, activeSession?.hostId]);
  const [deliveredImageProof, setDeliveredImageProof] = React.useState<{sessionKey:string;messages:SessionMessage[];entries:OutboxEntry[];matches:Map<string,Set<string>>}>();
  React.useEffect(() => {
    if (!activeKey || !details?.session || keyOf(details.session) !== activeKey) return;
    const sessionKey=activeKey, messages=details.messages, entries=scopedOutbox;
    let cancelled=false;
    void resolveDeliveredImages(messages,entries,sessionKey).then(matches=>{
      if (!cancelled) setDeliveredImageProof({sessionKey,messages,entries,matches});
    });
    return ()=>{cancelled=true;};
  }, [activeKey,details?.messages,scopedOutbox]);
  const currentImageProof = deliveredImageProof && deliveredImageProof.sessionKey === activeKey && deliveredImageProof.messages === details?.messages && deliveredImageProof.entries === scopedOutbox ? deliveredImageProof.matches : undefined;
  const chatDelivery = projectDeliveredChat(details?.session && keyOf(details.session) === activeKey ? details.messages : [], scopedOutbox, activeKey || '', currentImageProof);
  const activeOutbox = chatDelivery.pending.slice().sort((left, right) => right.createdAt - left.createdAt);
  const nativeCapabilities = harnessAdapters.find(adapter => adapter.id === activeSession?.harness)?.capabilities;
  const supportsSteer = activeSession?.harness === "codex" || nativeCapabilities?.steer === true;
  const attachmentTarget = {hostId:activeSession?.hostId,harness:activeSession?.harness,sessionId:activeSession?.id};
  const attachmentControlRef = React.useRef<AttachmentControls>({imageInput:false,fileInput:false}), attachmentEpoch = useAttachmentEpoch(activeKey,draftHost);
  const {imageInput:supportsImages,fileInput:supportsFiles} = attachmentControlRef.current = attachmentControls(details?.attachmentDelivery, attachmentTarget, Boolean(!readOnlySession && details?.session && details.session.hostId === attachmentTarget.hostId && keyOf(details.session) === activeKey));
  const uploadImages = async (files: FileList | null, kind: "image" | "file" = "image") => {
    if (!files?.length || !activeKey || imageUploading || attachmentsBlocked(attachmentControlRef.current, attachmentTarget, [{kind}])) return;
    const targetKey = activeKey, { harness, id } = splitKey(targetKey), selected = attachmentControlRef.current, epoch = attachmentEpoch.current;
    setImageUploading(true); setImageError(undefined);
    try { await uploadComposerAttachments(files, selected, composerImages, (file, dataBase64) => { if(!sameAttachmentOwner(selected,attachmentControlRef.current) || attachmentsBlocked(attachmentControlRef.current,attachmentTarget,[{kind}])) throw new Error(attachmentUnavailable); return api<UploadedImage>(kind === "image" ? "/api/session-images" : "/api/session-files", { method: "POST", body: JSON.stringify({ harness, sessionId: id, hostId:selected.target?.hostId, instanceRef:selected.instanceRef, sessionRef:selected.sessionRef, fileName: file.name, mimeType: file.type || "application/octet-stream", dataBase64 }) }); }, (image, prepared) => setComposerImages(current => current.some(item => item.id === image.id) ? current : [...current, {...image,reducedPhotoBytes:prepared.reducedBytes}]), {kind,current:()=>attachmentEpoch.current===epoch?attachmentControlRef.current:undefined}); }
    catch (error) { if (activeKeyRef.current === targetKey && attachmentEpoch.current === epoch) setImageError((error as Error).message); }
    finally { setImageUploading(false); if (imageInputRef.current) imageInputRef.current.value = ""; if (fileInputRef.current) fileInputRef.current.value = ""; }
  };
  // пока режим не выбран вручную — steer там, где харнесс его понимает (codex), иначе очередь
  const effectiveDeliveryMode: DeliveryMode = supportsSteer ? (deliveryModePinned ? deliveryMode : "steer") : "queue";
  const selectDeliveryMode = (mode: DeliveryMode) => {
    setDeliveryMode(mode);
    setDeliveryMenuOpen(false);
    setDeliveryModePinned(true);
    writeDefaultDeliveryMode(window.localStorage, mode);
    writeDeliveryModePinned(window.localStorage, true);
  };
  // один и тот же переключатель в меню чата и в инспекторе сессии, ровно как переключатель темы
  const deliveryModeChoice = (
    <div><div className="theme-choice" role="group" aria-label="Режим отправки сообщений">
      <button type="button" className={effectiveDeliveryMode === "steer" ? "active" : ""} aria-pressed={effectiveDeliveryMode === "steer"} disabled={!supportsSteer} title={supportsSteer ? "Вставить сообщение в текущий ход агента" : "Этот харнесс не умеет вставлять сообщения в текущий ход — сообщение уйдёт в очередь"} onClick={() => selectDeliveryMode("steer")}>{deliveryModeLabel("steer")}</button>
      <button type="button" className={effectiveDeliveryMode === "queue" ? "active" : ""} aria-pressed={effectiveDeliveryMode === "queue"} onClick={() => selectDeliveryMode("queue")}>{deliveryModeLabel("queue")}</button>
    </div><small className="settings-help">«В текущий ход» передаёт уточнение при ближайшей возможности работающего агента. «После ответа» запускает сообщение, когда текущая работа завершится.</small>{!supportsSteer && <small className="settings-help">Эта среда принимает сообщения после ответа агента; вставка в текущий ход недоступна.</small>}</div>
  );
  const sending = activeOutbox.some((entry) => entry.status === "sending");
  const isResumeMode = !composer.trim() && !composerImages.length && !sending
    && activeSession?.status !== "running"
    && (activeSession?.status === "stopped" || activeSession?.status === "error" || activeSession?.meta?.humanStopHeld === true);
  const runningSince = activeSession?.status === "running" ? runningSinceMs(activeSession) : undefined;
  const latestToolAction = activeSession?.status === "running" && latestToolPart ? toolActionLabel(latestToolPart.name) : undefined;
  const sessionActivity = sending
    ? { kind: "thinking", label: "Отправляю сообщения…" }
    : activeSession?.status === "running"
      ? { kind: latestToolAction ? "tool" : "thinking", label: latestToolAction || "" }
      : !activeSession?.needsPermission && activeSession?.status === "needs_input"
        ? { kind: "waiting", label: waitingQuestion(latestMessage) }
        : undefined;
  const submitOutboxEntry = async (sessionKey: string, text: string, mode: DeliveryMode, inputId: string, images?: UploadedImage[], original?: OutboxEntry) => {
    const { harness, id } = splitKey(sessionKey);
    const prior = original ?? outboxRef.current.find(entry => entry.inputId === inputId);
    const selectedHost = detailsVerified && details?.session?.harness === harness && details.session.id === id ? details.session.hostId : undefined;
    const hostId = deliveryHost(prior, selectedHost, resolveDetailHost(sessionCatalogRef.current, harness, id));
    if (prior && !hostId) return setOutbox(current => updateOutboxEntry(current, inputId, { status: "failed", nonRetryable: true, error: "В сохранённой записи нет адреса машины. Откройте нужный чат и создайте новое сообщение." }));
    if (attachmentsBlocked(attachmentControlRef.current, {hostId,harness,sessionId:id}, images)) return setOutbox(current => prior ? updateOutboxEntry(current, prior.inputId, {status:prior.status,note:attachmentUnavailable}) : current);
    const next = appendOutboxEntry(outboxRef.current, { inputId, sessionKey, ...(hostId && { hostId }), text, images, mode, createdAt: Date.now(), status: "ready" });
    setOutbox(next);
    if (!writeStoredOutbox(window.localStorage, next)) {
      setOutbox((current) => updateOutboxEntry(current, inputId, { status: "failed", error: "Не удалось сохранить предпросмотр. Сообщение не отправлено; освободите место в истории отправки." }));
      return;
    }
    if (!hostId) return setOutbox(current => updateOutboxEntry(current, inputId, { status: "failed", nonRetryable: true, error: "Не удалось подтвердить машину выбранной сессии." }));
    shouldFollowRef.current = true; setShowScrollToLatest(false);
    await messageDispatcherRef.current.run(draftKey(sessionKey, hostId), async () => {
    const latestEntry=outboxRef.current.find(item=>item.inputId===inputId);
    if(latestEntry){text=latestEntry.text;images=latestEntry.images;}
    if (attachmentsBlocked(attachmentControlRef.current, {hostId,harness,sessionId:id}, images)) return setOutbox(current => updateOutboxEntry(current,inputId,{status:"ready",note:attachmentUnavailable}));
    const attempted = beginOutboxAttempt(window.localStorage, outboxRef.current, inputId);
    if (!attempted) {
      setOutbox((current) => updateOutboxEntry(current, inputId, { status: "ready", note: "Не удалось сохранить состояние отправки. Сообщение не отправлено; повторите после освобождения места." }));
      return;
    }
    setOutbox(attempted);
    let responded = false;
    try {
      const response = await fetch(`/api/sessions/${encodeURIComponent(harness)}/${encodeURIComponent(id)}/message`, { method: "POST", headers: { "content-type": "application/json" }, signal: AbortSignal.timeout(30_000), body: JSON.stringify({ message: text, mode, humanRequested: true, inputId, ...(hostId && { hostId }), ...(images?.length ? { attachmentIds: images.map(image => image.id) } : {}) }) });
      responded = true;
      const payload: unknown = await response.json().catch(() => undefined);
      setOutbox((current) => updateOutboxEntry(current, inputId, classifyMessageDelivery(payload, response.ok)));
      const queuedJobId = readOutboxJobId(payload);
      if (queuedJobId) setOutbox((current) => withOutboxJobId(current, inputId, queuedJobId));
    } catch (error) {
      setOutbox((current) => updateOutboxEntry(current, inputId, responded
        ? { status: "failed", error: error instanceof Error ? error.message : String(error) }
        : deliveryConnectionFailure(error)));
    }
    if (responded && activeKeyRef.current === sessionKey) void loadDetails(sessionKey).catch(() => undefined);
    }, { inputId, onCancelled: () => setOutbox((current) => updateOutboxEntry(current, inputId, { status: "ready", note: "Чат остановлен. Это сообщение не отправлено; отправьте его явно, если хотите продолжить." })) });
  };
  const sendMessage = async (mode: DeliveryMode = effectiveDeliveryMode) => {
    if (!activeKey || !draftHost || draftHost !== activeSession?.hostId || readOnlySession || imageUploading || (!composer.trim() && !composerImages.length)) return;
    if(queueEdit){await saveQueueEdit();return;}
    if (attachmentsBlocked(attachmentControlRef.current, attachmentTarget, composerImages)) return setImageError(attachmentUnavailable);
    const draft = composer;
    const text = draft.trim() || (activeSession?.harness === "chatgpt" && nativeCapabilities?.stableInputIdRequired ? "" : "Посмотрите прикреплённый файл.");
    const images = composerImages; setComposerImages([]);
    setComposer((current) => current === draft ? "" : current);
    // Модель, с которой уходит это сообщение: выбранная пользователем иначе
    // текущая нативная. Фиксируем до отправки, чтобы подпись не зависела от
    // того, как быстро сессия обновит свою модель.
    const sendingModel = selectedModel ?? currentModelOption(activeSession?.model, modelOptions) ?? activeSession?.model;
    if (sendingModel) recordSessionModel(sendingModel);
    await submitOutboxEntry(activeKey, text, mode, newInputId(), images);
  };
  const appendVoiceTranscript = (transcript: string, targetKey: string) => {
    if (activeKeyRef.current !== targetKey) return;
    setComposer((current) => current ? `${current}${current.endsWith("\n") ? "" : "\n"}${transcript}` : transcript);
    window.requestAnimationFrame(() => {
      const input = composerTextareaRef.current;
      if (input && activeKeyRef.current === targetKey) { input.focus(); input.setSelectionRange(input.value.length, input.value.length); }
    });
  };
  const canOfferSendMode = !queueEdit && !isResumeMode && Boolean(activeKey) && !readOnlySession && !imageUploading && Boolean(composer.trim() || composerImages.length);
  const chooseSendMode = (mode: DeliveryMode) => {
    selectDeliveryMode(mode);
    void sendMessage(mode);
  };
  const clickSendButton = (mode?: DeliveryMode) => {
    if (submitComposerGoal(mode)) return;
    if (isResumeMode && !queueEdit) void runAction("resume");
    else if (mode) chooseSendMode(mode);
    else void sendMessage();
  };
  const retryOutboxEntry = async (inputId: string) => {
    const entry = outbox.find((item) => item.inputId === inputId);
    if (!entry || messageDispatcherRef.current.hasPending(inputId) || (entry.status !== "ready" && (entry.status !== "failed" || entry.nonRetryable === true))) return;
    await submitOutboxEntry(entry.sessionKey, entry.text, entry.mode, entry.inputId, entry.images, entry);
  };
  const dismissOutboxEntry = (inputId: string) => setOutbox((current) => removeOutboxEntry(current, inputId));
  const cancelQueueEdit=()=>{
    if(!queueEdit)return;
    setComposer(queueEdit.draft);setComposerImages(queueEdit.images);setQueueEdit(undefined);setQueueEditError('');
  };
  const editOutboxEntry=(inputId:string)=>{
    const entry=outboxRef.current.find(item=>item.inputId===inputId);
    if(!entry||!canEditQueuedEntry(entry)||activeKeyRef.current!==entry.sessionKey||!draftHost||entry.hostId!==draftHost)return;
    setQueueEditError('');
    const prior=queueEdit;
    setQueueEdit({inputId,sessionKey:entry.sessionKey,draft:prior?.draft??composer,images:prior?.images??composerImages});
    setComposer(entry.text);setComposerImages(entry.images??[]);
  };
  const saveQueueEdit=()=>{
    const edit=queueEdit,entry=edit&&outboxRef.current.find(item=>item.inputId===edit.inputId);
    if(!edit||!entry||edit.sessionKey!==activeKey||!composer.trim())return;
    if(!canEditQueuedEntry(entry)||!draftHost||entry.hostId!==draftHost){setQueueEditError('Сообщение уже передаётся агенту — изменить его нельзя');return;}
    const text=composer.trim(),edited={...entry,text};
    setOutbox(current=>current.map(item=>item.inputId===entry.inputId?edited:item));
    setComposer(edit.draft);setComposerImages(edit.images);setQueueEdit(undefined);setQueueEditError('');
    if(!messageDispatcherRef.current.hasPending(entry.inputId))void submitOutboxEntry(entry.sessionKey,text,entry.mode,entry.inputId,entry.images,edited);
  };
  // jobId строки достаётся и из ответа POST, и из message-status: после перезагрузки отмена
  // работает без повторной отправки сообщения.
  const resolveOutboxJobId = async (entry: OutboxEntry): Promise<string | undefined> => {
    if (entry.jobId) return entry.jobId;
    try {
      const response = await fetch(outboxStatusUrl(entry.sessionKey, entry.inputId, entry.hostId), { signal: AbortSignal.timeout(15_000) });
      if (!response.ok) return undefined;
      const jobId = readOutboxJobId(await response.json());
      if (jobId) setOutbox((current) => withOutboxJobId(current, entry.inputId, jobId));
      return jobId;
    } catch {
      return undefined;
    }
  };
  // Удаляем строку только при подтверждённой отмене; отсутствие jobId не доказывает недоставку.
  const cancellationUncertain = { status: "unknown", nonRetryable: true, note: "Не удалось подтвердить задачу доставки. Исход неизвестен — не повторяйте отправку без проверки." } as const;
  const cancelQueuedDelivery = async (entry: OutboxEntry): Promise<CancelOutcome | "no-job"> => {
    const jobId = await resolveOutboxJobId(entry);
    if (!jobId) return "no-job";
    try {
      await fetch(`/api/jobs/${encodeURIComponent(jobId)}/cancel`, { method: "POST", signal: AbortSignal.timeout(15_000) });
      for (let attempt = 0; attempt < 12; attempt++) {
        const response = await fetch(`/api/jobs/${encodeURIComponent(jobId)}`, { signal: AbortSignal.timeout(10_000) });
        if (!response.ok) return "failed";
        const payload = await response.json().catch(() => undefined) as { job?: { state?: unknown; result?: unknown } } | undefined;
        const job = payload?.job;
        if (job && isTerminalJobState(job.state)) return cancelOutcomeOfJob(job);
        await new Promise((resolve) => setTimeout(resolve, 500));
      }
      return "failed";
    } catch {
      return "failed";
    }
  };
  const beginOutboxCancel = (inputId: string) => {
    if (cancellingOutboxRef.current.has(inputId)) return false;
    cancellingOutboxRef.current.add(inputId);
    setCancellingOutbox(new Set(cancellingOutboxRef.current));
    return true;
  };
  const endOutboxCancel = (inputId: string) => {
    cancellingOutboxRef.current.delete(inputId);
    setCancellingOutbox(new Set(cancellingOutboxRef.current));
  };
  const deleteOutboxEntry = async (inputId: string) => {
    const entry = outboxRef.current.find((item) => item.inputId === inputId);
    if (!entry || !canDeleteOutboxEntry(entry) || !beginOutboxCancel(inputId)) return;
    messageDispatcherRef.current.cancelInput(draftKey(entry.sessionKey, entry.hostId), inputId);
    try {
      const outcome = await cancelQueuedDelivery(entry);
      if (outcome === "cancelled" || (outcome === "no-job" && entry.status === "ready")) {
        dismissOutboxEntry(inputId);
        if(queueEdit?.inputId===inputId)cancelQueueEdit();
      }
      else if (outcome === "delivered") setOutbox((current) => updateOutboxEntry(current, inputId, { status: "delivered", note: "Сообщение уже доставлено агенту — удалить его нельзя." }));
      else if (outcome === "no-job") setOutbox((current) => updateOutboxEntry(current, inputId, cancellationUncertain));
      else setOutbox((current) => updateOutboxEntry(current, inputId, { status: entry.status, note: "Не удалось отменить доставку. Сообщение осталось в очереди." }));
    } finally {
      endOutboxCancel(inputId);
    }
  };
  // «Отправить сейчас»: сначала отменяем ожидание в очереди, и только если сообщение
  // фактически не ушло — отправляем его повторно как steer с новым inputId.
  const steerOutboxEntry = async (inputId: string) => {
    const entry = outboxRef.current.find((item) => item.inputId === inputId);
    if (entry && !deliveryHost(entry)) return setOutbox(current => updateOutboxEntry(current, inputId, { status: entry.status, note: "Нет адреса исходной машины. Очередь не изменена." }));
    if (entry && attachmentsBlocked(attachmentControlRef.current, {hostId:entry.hostId,harness:splitKey(entry.sessionKey).harness,sessionId:splitKey(entry.sessionKey).id}, entry.images)) return setOutbox(current => updateOutboxEntry(current,inputId,{status:entry.status,note:attachmentUnavailable}));
    if (!entry || !canSteerOutboxEntry(entry, splitKey(entry.sessionKey).harness, harnessAdapters.find(adapter => adapter.id === splitKey(entry.sessionKey).harness)?.capabilities?.steer === true) || !beginOutboxCancel(inputId)) return;
    messageDispatcherRef.current.cancelInput(draftKey(entry.sessionKey, entry.hostId), inputId);
    try {
      const outcome = await cancelQueuedDelivery(entry);
      if (outcome === "delivered") {
        setOutbox((current) => updateOutboxEntry(current, inputId, { status: "delivered", note: "Сообщение уже доставлено — отправлять повторно нельзя." }));
        return;
      }
      if (outcome !== "cancelled") {
        setOutbox((current) => updateOutboxEntry(current, inputId, outcome === "no-job" && entry.status === "ready" ? { status: entry.status, note: "Сообщение ещё не отправлялось — просто отправляю его в текущий ход." } : outcome === "no-job" ? cancellationUncertain : { status: entry.status, note: "Не удалось отменить очередь — режим доставки не изменён." }));
        if (outcome !== "no-job" || entry.status !== "ready") return;
      }
      if (attachmentsBlocked(attachmentControlRef.current, {hostId:entry.hostId,harness:splitKey(entry.sessionKey).harness,sessionId:splitKey(entry.sessionKey).id}, entry.images)) return setOutbox(current=>updateOutboxEntry(current,inputId,{status:"ready",note:attachmentUnavailable}));
      dismissOutboxEntry(inputId);
      await submitOutboxEntry(entry.sessionKey, entry.text, "steer", newInputId(), entry.images, entry);
    } finally {
      endOutboxCancel(inputId);
    }
  };
  const checkOutboxEntry = async (entry: OutboxEntry) => {
    try {
      const response = await fetch(outboxStatusUrl(entry.sessionKey, entry.inputId, entry.hostId), { signal: AbortSignal.timeout(15_000) });
      if (!response.ok) throw new Error('Receipt unavailable');
      const payload: unknown = await response.json();
      const patch = reconcileMessageStatus(payload, response.ok);
      if (!entry.hostId) window.alert(outboxStatusLabel(patch.status));
      setOutbox((current) => updateOutboxEntry(current, entry.inputId, patch));
      const checkedJobId = readOutboxJobId(payload);
      if (checkedJobId) setOutbox((current) => withOutboxJobId(current, entry.inputId, checkedJobId));
    } catch { if (!entry.hostId) window.alert('Квитанция недоступна. Состояние отправки не изменено.'); }
  };
  const scrollToBottom = () => {
    const element = chatScrollRef.current;
    if (!element) return;
    shouldFollowRef.current = true;
    setShowScrollToLatest(false);
    element.scrollTo({ top: element.scrollHeight, behavior: "smooth" });
  };
  const readOlderLocalPage = (top = 0) => {
    if (currentLocalTranscript?.order === "latest" && currentLocalTranscript.nextCursor && shouldLoadOlder(top, currentLocalTranscript.nextCursor, localTranscriptLoading)) {
      void readLocalTranscript(currentLocalTranscript.nextCursor);
    }
  };
  const handleChatScroll = () => {
    const element = chatScrollRef.current;
    if (!element) return;
    const following = element.scrollHeight - element.scrollTop - element.clientHeight < 120;
    if (scrolledUp(element)) readOlderLocalPage(element.scrollTop);
    shouldFollowRef.current = following;
    setShowScrollToLatest(!following && element.scrollHeight > element.clientHeight);
  };
  React.useEffect(() => {
    // Escape закрывает самый верхний открытый слой: меню чата, диалог
    // настроек, поиск, инспектор. Раньше слой слышал Escape только пока был
    // открыт меню чата — шторку инспектора было не закрыть с клавиатуры.
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (chatMenuOpen) { setChatMenuOpen(false); return; }
      if (automationSettings !== undefined) { setAutomationSettings(undefined); setShowQuota(false); return; }
      if (showSessionSearch) { setShowSessionSearch(false); return; }
      if (showInspector) closeSessionInspector();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [chatMenuOpen, automationSettings, showSessionSearch, showInspector]);
  React.useEffect(() => {
    if (!chatMenuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null;
      if (!target) return;
      if (!target.closest(".chat-menu") && !target.closest(".nav-menu-toggle") && !target.closest(".mobile-automation-button")) setChatMenuOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown);
    return () => window.removeEventListener("pointerdown", onPointerDown);
  }, [chatMenuOpen]);

  React.useEffect(() => {
    const dialog = automationDialogRef.current;
    if (!automationSettings || !dialog) return;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    const focusable = () => [...dialog.querySelectorAll<HTMLElement>('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), summary, [href], [tabindex]:not([tabindex="-1"])')].filter((element) => element.getClientRects().length > 0);
    focusable()[0]?.focus();
    const trapFocus = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        setAutomationSettings(undefined);
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusable();
      if (items.length === 0) return;
      const index = items.indexOf(document.activeElement as HTMLElement);
      const next = event.shiftKey ? (index <= 0 ? items.length - 1 : index - 1) : (index < 0 || index === items.length - 1 ? 0 : index + 1);
      event.preventDefault();
      items[next]?.focus();
    };
    dialog.addEventListener("keydown", trapFocus);
    return () => {
      dialog.removeEventListener("keydown", trapFocus);
      const returnTarget = previous && previous !== document.body && previous.isConnected && previous.getClientRects().length > 0
        ? previous
        : [...document.querySelectorAll<HTMLElement>(".codex-navigation .nav-menu-toggle, .header-actions .mobile-automation-button")].find((element) => element.getClientRects().length > 0);
      returnTarget?.focus();
    };
  }, [automationSettings]);

  const openSessionInspector = (returnTo?: "autocontinue" | "autopilot") => {
    setSessionSettingsReturn(returnTo);
    setAutomationSettings(undefined);
    setShowInspector(true);
    setChatMenuOpen(false);
  };
  const closeSessionInspector = () => {
    setShowInspector(false);
    if (sessionSettingsReturn) setAutomationSettings(sessionSettingsReturn);
    setSessionSettingsReturn(undefined);
  };

  const activeHarnessSupportsAutopilot = !activeSession || activeSession.harness in AUTOPILOT_HARNESS_LABELS;
  const activeHarnessSupportsAutocontinue = !activeSession || AUTOCONTINUE_HARNESSES.has(activeSession.harness);
  const activeAutopilotEnabled = activeSession
    ? (autopilotSession?.enabled ?? false)
    : Boolean(autopilotPolicyDraft?.enabled);
  const activeAutocontinueEnabled = activeSession
    ? (sessionAutostart?.enabled ?? false)
    : Boolean(runtimeSettingsDraft?.enabled);

  const pageLink = (page: HerderPage): string => pagePath(page);
  // Один список настроек на весь экран: и меню чата, и шестерёнка в шапке
  // открывают один и тот же набор настроек.
  const menuLink = (page: HerderPage, label: string, note?: string) => <a className="quiet-button" key={page} href={pageLink(page)}
    onClick={(event) => { if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return; event.preventDefault(); goTo(page); }}>{label}{note && <small>{note}</small>}</a>;
  const chatMenuContent = (
    <>
      <div className="menu-sections"><span className="chat-menu-section">Разделы</span>{phoneMenuSections().map(id => menuLink(id, SECTIONS[id].label))}</div>
      <span className="chat-menu-section">Автоматизация</span>
      {menuLink("autocontinue", "Автопродолжение", activeAutocontinueEnabled ? "включено" : "выключено")}
      {menuLink("autopilot", "Автопилот", activeAutopilotEnabled ? "включён" : "выключен")}
      {menuLink("launch-policy", "Запуск новых чатов")}
      {activeKey && <button className="quiet-button" onClick={() => { goTo("chat"); openSessionInspector(); }}>Настройки этого чата</button>}
      <span className="chat-menu-section">Вид переписки</span><label><input type="checkbox" checked={showReasoning} onChange={(event) => setShowReasoning(event.target.checked)} /> Размышления</label><label><input type="checkbox" checked={showTools} onChange={(event) => setShowTools(event.target.checked)} /> Инструменты</label><label><input type="checkbox" checked={jsonRendering} onChange={(event) => setJsonRendering(event.target.checked)} /> JSON-ответы как JSON</label><label><input type="checkbox" checked={collapseLongMessages} onChange={(event) => setCollapseLongMessages(event.target.checked)} /> Сворачивать длинные сообщения</label><label><input type="checkbox" checked={groupThinkingTools} onChange={(event) => setGroupThinkingTools(event.target.checked)} /> Группировать размышления и инструменты</label><span className="chat-menu-section">Тема</span><div className="theme-choice" role="group" aria-label="Тема оформления"><button type="button" className={theme === "dark" ? "active" : ""} aria-pressed={theme === "dark"} onClick={() => selectTheme("dark")}>Тёмная</button><button type="button" className={theme === "light" ? "active" : ""} aria-pressed={theme === "light"} onClick={() => selectTheme("light")}>Светлая</button></div><span className="chat-menu-section">Отправка</span>{deliveryModeChoice}
    </>
  );

  const clearSessionFilters = () => {
    setSessionSearch("");
    setListSettings({hostId:"",cwd:"",project:"",harness:"",sort:"activity",showAll:true,startedBy:""});
    setScope("all");
    setListStatusFilter("all");
  };
  const goalScope = activeKey && activeSession ? draftKey(activeKey, activeSession.hostId ?? draftHost) : undefined;
  React.useEffect(() => {
    setGoalCommandIssue(undefined);
  }, [goalScope]);
  const goalAllowed = !!goalScope && !showCreateSession && !readOnlySession && !archivedSession && !remoteSelection
    && (!activeSession?.hostId || activeSession.hostId === directory.localHostId);
  const nativeGoalAllowed = goalAllowed && supportsComposerGoal(activeSession?.harness);
  const submitComposerGoal = (mode?: DeliveryMode) => {
    if (queueEdit) return false;
    const decision = composerGoalDecision(composer, activeSession?.harness, goalAllowed);
    if (decision === "ordinary") return false;
    if (decision === "send") {
      setGoalCommandIssue(undefined);
      if (mode) chooseSendMode(mode);
      else void sendMessage();
    } else setGoalCommandIssue(goalScope ?? activeKey);
    return true;
  };
  const openNativeGoal = () => {
    if (!nativeGoalAllowed || queueEdit) return;
    setAttachmentMenuOpen(false);
    setComposer(prefillComposerGoal);
    window.requestAnimationFrame(() => {
      const input = composerTextareaRef.current;
      if (input) { input.focus(); input.setSelectionRange(input.value.length, input.value.length); }
    });
  };
  const goalCommandUnavailable = !!goalCommandIssue && goalCommandIssue === (goalScope ?? activeKey) && parseComposerGoal(composer) !== null;

  const dedicatedSection = page !== "chat", remoteHost=remoteSelection && (directory.hosts.find(h=>h.hostId===remoteSelection.hostId)??{hostId:remoteSelection.hostId,label:remoteSelection.hostId,state:"stale" as const,fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]});
  const sectionPage = dedicatedSection && !automationSettings;
  const showSessionList = (toggle = false) => {
    setWorkSection(undefined);
    setLayoutField("chatListOpen", toggle && !dedicatedSection ? !layout.chatListOpen : true);
    setMobileView("sessions");
    setShowSearch(false);
    setShowFleet(false);
    setShowJobs(false);
    setShowStatistics(false);
    setShowQuota(false);
    setAutomationSettings(undefined);
    setShowProjects(false);
  };
  const openListed = (key: string, selected: SessionListSession) => { setWorkSection(undefined); setShowProjects(false); setAutomationSettings(undefined); setShowSearch(false); setShowFleet(false); if(selected.remote&&selected.hostId){setRemoteSelection({hostId:selected.hostId,harness:selected.harness,nativeSessionId:selected.id});setMobileView("chat");return;}setRemoteSelection(undefined);shouldFollowRef.current = true; setShowScrollToLatest(false); setShowStatistics(false); setShowJobs(false); selectSession(key, selected.hostId); setMobileView("chat"); }; const hasSessionFilters = scope !== "all" || listStatusFilter !== "all" || !listSettings.showAll || Boolean(sessionSearch || listSettings.hostId || listSettings.cwd || listSettings.project || listSettings.harness);
  return <main className={`oc-app ${dedicatedSection || mobileView === "chat" ? "mobile-chat-active" : "mobile-sessions-active"} ${(!showInspector || !activeKey || workSection || showStatistics || showJobs || showQuota || showSearch || showProjects || automationSettings || remoteSelection || showFleet || showCreateSession) ? "no-inspector" : ""} ${layout.chatListOpen && !dedicatedSection ? "" : "no-sessions"} ${dedicatedSection ? "section-only" : ""}`}>
    <CodexNavigation active={sectionOfPage(page)} chatsOpen={layout.chatListOpen} menuOpen={chatMenuOpen}
      onSection={(id) => id === "chat" ? showSessionList(true) : goTo(id)}
      onNew={() => { goTo("chat"); void openCreateSession(); }}
      onMenu={() => setChatMenuOpen((value) => !value)} />
    {chatMenuOpen && <div className="chat-menu nav-flyout" aria-label="Меню разделов"><button type="button" className="chat-menu-close" aria-label="Закрыть меню" title="Закрыть меню" onClick={() => setChatMenuOpen(false)}>×</button>{chatMenuContent}</div>}
    {!dedicatedSection && <SessionList activityRows={activity.error ? [] : activity.snapshot.confirmed} scope={scope} onScope={setScope} onClearFilters={clearSessionFilters} onCreate={openCreateSession} error={chatError} pending={listStillComing(currentPage)} pins={sessionPins.pins} pinScope={directory.scope} onPin={sessionPins.toggle} pinError={sessionPins.error} onAdvancedSearch={(query) => { setAdvancedSearchQuery(query || undefined); setShowSessionSearch(false); setShowSearch(true); setMobileView("chat"); }} cacheSettings={viewCacheSettings} onCacheSettings={changeCacheSettings} onCacheClear={()=>{void viewCache.clear();if(cachedDetails)setDetails(null);setCacheEpoch(n=>n+1);}} directoryStatus={(!freshPage&&storedList?storedCopyLabel(storedList.savedAt):"") || directory.error || (currentPage?.partial?"Показаны чаты машин, которые на связи.":"") ||(directory.pending?"Обновляю названия чатов…":directory.stale?"Показан сохранённый список, свежий подтягивается.":directory.partial?"Часть машин ещё не передала полный список.":"")} onLoadMore={directory.more&&!directory.pending?()=>void directory.load(true):undefined} entries={visibleSessionEntries} activeKey={remoteSelection?`mesh:${JSON.stringify([remoteSelection.hostId,remoteSelection.harness,remoteSelection.nativeSessionId])}`:activeKey} loading={loading&&!currentPage} refreshing={sessionsRefreshing && (!loading||!!currentPage)} settings={effectiveListSettings} settingsOpen={showSessionSettings} searchOpen={showSessionSearch} searchQuery={sessionSearch} options={listOptions} collapsedChildren={collapsedChildren} onSearchChange={setSessionSearch} onSettingsToggle={() => setShowSessionSettings((value) => !value)} onSettingsChange={(patch) => setListSettings((current) => ({ ...current, ...patch }))} onToggleChildren={(key) => setCollapsedChildren((current) => { const next = new Set(current); if (next.has(key)) next.delete(key); else next.add(key); return next; })} loadedCount={currentPage?.sessions.length??0} total={currentPage?.total} onLoadMoreSessions={currentPage?.nextCursor?()=>{void loadMoreSessions();}:undefined} quickCounts={quickFilterCounts} quickStatus={listStatusFilter} onQuickStatusChange={setListStatusFilter}
      activeHost={remoteSelection?.hostId ?? draftHost} isSessionOnAutopilot={isSessionOnAutopilot} onSelect={openListed} />}
    {showProjects && <SettingsScreen onOpenAutomationSettings={(section) => { setShowProjects(false); setAutomationSettings(section); }} tab={settingsTab} onTabChange={setSettingsTab} onOpenLaunchSettings={() => { setShowProjects(false); setAutomationSettings("launch-policy"); }} />}
{showSearch && <PageFrame section="search"><RagSearchView initialQuery={advancedSearchQuery} onInitialQueryApplied={consumeAdvancedSearchInitialQuery} onOpenSession={(harness, id) => { setShowSearch(false); setShowFleet(false); setShowJobs(false); setShowStatistics(false); setShowQuota(false); selectSession(`${harness}:${id}`); setMobileView("chat"); }} /></PageFrame>}
    {showFleet && <PageFrame section="machines"><FleetCabinet defaultHostId={selectedCreationHostId} onSelectedHostChange={setSelectedCreationHostId} onNewChat={openCreateSession} onOpenChat={(chat) => { goTo("chat"); selectSession(`${chat.harness}:${chat.nativeSessionId}`, chat.hostId); }} activityRows={activity.snapshot.confirmed} /></PageFrame>}
    {remoteSelection&&remoteHost&&<RemoteSessionView key={JSON.stringify(remoteSelection)+copyScope+cacheEpoch} groupWork={groupThinkingTools} renderMessage={(message,elapsedMs)=>!hasVisibleMessage(message,showReasoning,showTools)?null:serviceNoteLabel(message)?<ServiceNote label={serviceNoteLabel(message)!} message={message}/>:<CollapsibleMessage elapsedMs={elapsedMs} message={message} showReasoning={showReasoning} showTools={showTools} jsonRendering={jsonRendering} collapseLongMessages={collapseLongMessages} groupThinkingTools={groupThinkingTools}/>} address={remoteSelection} host={remoteHost} scope={copyScope} cache={viewCache} onClose={()=>{setRemoteSelection(undefined);setMobileView("sessions");}}/>}
    {workSection && <PageFrame section={workSection}>{workSection === "workflows" ? <WorkflowScreen /> : workSection === "logs" ? <LogsConsole /> : workSection === "questions" ? <HumanQuestionInbox request={api} /> : workSection === "resources" ? <ResourcesPage request={api} /> : <ProgressScreen cache={viewCache} scope={copyScope}/>}</PageFrame>}
    {showJobs && <PageFrame section="jobs"><JobsView jobs={jobs} loading={jobsLoading} error={jobsError} cancelWarnings={cancelWarnings} cancellingJobIds={cancellingJobIds} onRefresh={() => void loadJobs()} onCancel={(jobId) => void cancelJob(jobId)} /></PageFrame>}
    {showQuota && <PageFrame section="quota"><ClaudeSigninPanel /><SubscriptionLimits request={api} /><QuotaPanel /><JobCosts request={api} /><CodexQuotaSettings /></PageFrame>}
    {showStatistics && <PageFrame section="statistics"><StatisticsView statistics={statistics} loading={statisticsLoading} error={statisticsError} days={statisticsDays} onDays={changeStatisticsDays} onRefresh={() => void loadStatistics(statisticsDays, true)} /></PageFrame>}
    {!sectionPage && <section className="chat-pane" {...detailAttributes} style={remoteSelection?{display:'none'}:undefined}>
      {activeSession?.hostId && !activeSession.remote && activeSession.meta?.humanStopHeld !== true && !remoteSelection && !showCreateSession &&
        detailAttributes["data-details-verified"]==="true" && detailAttributes["data-host-id"]===activeSession.hostId && detailAttributes["data-harness"]===activeSession.harness && detailAttributes["data-native-session-id"]===activeSession.id &&
        <AutopilotChoiceStatus key={JSON.stringify([activeSession.hostId,activeSession.harness,activeSession.id])} target={{hostId:activeSession.hostId,harness:activeSession.harness,sessionId:activeSession.id}}/>}
      {!detailsLoading && !cachedDetails && ["chatgpt", "zai"].includes(activeSession?.harness || "")
        && ["unavailable","unknown-draft"].includes(details?.history?.source||"")
        && <ChatRead failure={details?.history?.source==='unknown-draft'?'Отправка первого сообщения не подтверждена.':'История чата недоступна.'} retry={()=>activeKey && void loadDetails(activeKey)}/>}
      <ChatHeader data={{showCreateSession, activeSession, showSessionList, loading, detailsLoading, detailsHydrating, setListSettings, setMobileView, setLayoutField, SHOW_DEBUG_TIMINGS, sessionsTimingMs, activeKey, latestTimingMs, hydrateTimingMs, remoteSelection, workTargetHosts, directory, layout, chatMenuContent, loadSessions, loadDetails, dedicatedSection, showInspector, setSessionSettingsReturn, setShowInspector}} />
      {automationSettings && <AutomationSettingsDialog data={{automationSettings, automationDialogRef, setAutomationSettings, setShowProjects, sessionAutostart, autopilotSession, activeSession, activeHarnessSupportsAutocontinue, activeHarnessSupportsAutopilot, openSessionInspector, settings: {...automation, saveAutopilotPolicy, toggleGlobalContinuation, toggleContinuationHarness}}} />}
      {!!details?.children?.length && <details className="subagents-panel"><summary>Субагенты <span>{details.children.length}</span></summary><div className="subagents-list">{details.children.map((child) => <button className="subagent-row" key={keyOf(child)} onClick={() => { selectSession(keyOf(child)); setMobileView("chat"); }}><span className={`status-dot status-${statusClass(child.status)}`} /><span><strong>{child.title || child.id}</strong><small>{typeof child.meta?.agentRole === "string" ? child.meta.agentRole : statusLabel(child.status)} · {child.id}</small></span></button>)}</div></details>}
      {!showCreateSession && <div className="chat-scroll" ref={chatScrollRef} onScroll={handleChatScroll}
        onWheel={event=>{if(event.deltaY<0&&event.currentTarget.scrollTop===0)readOlderLocalPage();}}>
        <div className="message-column" role="log" aria-busy={detailsHydrating} aria-live="polite" aria-relevant="additions text" aria-label="Переписка">
          {!details && detailsError && <ChatOpenProblem error={detailsError} onRetry={()=>sessionReference(activeKey) ? reselect() : linkedLocalKey ? void loadDetails(linkedLocalKey) : void loadSessions()}/>}
          {cachedDetails&&details&&copyTime!==undefined&&<p className="cached-view-notice" role="status">{storedCopyLabel(copyTime)}</p>}{!details && !detailsError && activeKey && <ChatRead key={activeKey} retry={()=>linkedLocalKey ? void loadDetails(linkedLocalKey) : void loadSessions()}/>}
          {!details && !detailsError && !activeKey && /^#\/session(?:\/|$)/.test(window.location.hash) ? <ChatOpenProblem error="Некорректная ссылка на чат."/> : !details && !detailsError && !activeKey && <ChatWelcome entries={visibleSessionEntries} total={listStillComing(currentPage)?undefined:currentPage?.total} filtered={hasSessionFilters} onCreate={openCreateSession} onShowAll={clearSessionFilters} onOpen={openListed}/>}
          {detailsHydrating && details && !details.messages.length && activeKey && <ChatRead retry={()=>void loadDetails(activeKey)}/>}
          {!detailsLoading&&!detailsHydrating&&!cachedDetails&&!detailsFullVerified&&detailsVerified&&activeKey&&detailTarget&&sameLocalDetail(details,pinnedHost(detailPin.current,activeKey,directory.scope),detailTarget.harness,detailTarget.id)&&!currentLocalTranscript&&<p role="status" className="cached-view-notice">История загружена не полностью. <button type="button" onClick={()=>void loadDetails(activeKey)}>Повторить</button></p>}
          {currentLocalTranscript?.order==="latest"&&currentLocalTranscript.nextCursor&&<button type="button" className="quiet-button" disabled={localTranscriptLoading} onClick={()=>readOlderLocalPage()}>Загрузить более ранние события</button>}
          {localTranscriptAddress&&!sessionHistoryKnownEmpty&&!detailsError&&<div className="local-transcript-controls"><button type="button" className="quiet-button" disabled={localTranscriptLoading} onClick={()=>void readLocalTranscript()}>Обновить историю</button>{localTranscriptLoading&&<span role="status">Загружаю историю сессии…</span>}</div>}
          {!detailsLoading&&sessionHistoryKnownEmpty&&<p className="empty-chat" role="status">Сессия пока пустая. Сообщений ещё нет.</p>}
          <HistoryRoleWarning count={currentLocalTranscript?.unknownRoleCount}/>
          {localTranscriptError&&!sessionHistoryKnownEmpty&&!detailsError&&<p role="alert" className="remote-chat-error">{localTranscriptError}</p>}
          {linkedTurnId&&turnFocusKey&&currentLocalTranscript&&firstEventIndexForTurn(currentLocalTranscript.events,linkedTurnId)===undefined&&<p role="status">{currentLocalTranscript.nextCursor?(turnFocusExhausted?"Связанное сообщение пока не найдено. Загрузите следующую страницу истории.":"Ищу точное сообщение по ссылке…"):currentLocalTranscript.complete?"Связанное сообщение не найдено в истории этой сессии.":"История продолжается; точное сообщение пока не найдено. Загрузите следующую страницу истории."}</p>}
          {currentLocalTranscript ? turnRows(currentLocalTranscript.events.map(event=>({...integratorEventDisplay(event),event})),groupThinkingTools).map(({message,attribution,visualRole,event,elapsedMs},index)=>{
            if(!hasVisibleMessage(message,showReasoning,showTools))return null;
            const noteLabel=serviceNoteLabel(message);
            const transcriptCaption = modelCaption(message);
            return <article className={`message ${visualRole}`} key={message.id??index} data-turn-id={event.turnId} data-event-id={event.eventId} {...readingMarker(message)}><div className="message-meta" tabIndex={0}><span>{attribution}</span><time>{formatTime(message.timestamp||"")}</time>{transcriptCaption && <span className="message-model" title={transcriptCaption.full}>{transcriptCaption.short}</span>}</div>{noteLabel?<ServiceNote label={noteLabel} message={message}/>:<CollapsibleMessage elapsedMs={elapsedMs} message={message} showReasoning={showReasoning} showTools={showTools} jsonRendering={jsonRendering} collapseLongMessages={collapseLongMessages} groupThinkingTools={groupThinkingTools}/>}</article>;
          }) : groupSessionMessages(turnRows(chatDelivery.messages.map(message=>({message})),groupThinkingTools).map(r=>({...r.message,elapsedMs:r.elapsedMs}))).map((group, groupIndex, groups) => {
            const visible = joinAssistantTurnMessages(group.messages.filter((message) => hasVisibleMessage(message, showReasoning, showTools)), (message) => Boolean(serviceNoteLabel(message)));
            if (visible.length === 0) return null;
            const isLastAssistant = group.role === "assistant" && groupIndex === groups.length - 1;
            const groupCaption = modelCaption(visible[0], group.timestamp);
            return <article className={`message ${group.role}`} key={group.id} {...readingMarker(visible[0])}><div className="message-meta" tabIndex={0}><span>{group.role === "user" ? "Вы" : group.role === "tool" ? "Инструмент" : "Агент"}</span><time>{formatTime(group.timestamp || "")}</time>{groupCaption && <span className="message-model" title={groupCaption.full}>{groupCaption.short}</span>}</div>{visible.map((message, index) => {
              const noteLabel = serviceNoteLabel(message);
              return noteLabel ? <ServiceNote key={message.id} label={noteLabel} message={message} /> : <CollapsibleMessage key={message.id} message={message} showReasoning={showReasoning} showTools={showTools} jsonRendering={jsonRendering} collapseLongMessages={collapseLongMessages} groupThinkingTools={groupThinkingTools} elapsedMs={(message as SessionMessage & {elapsedMs?:number}).elapsedMs} forceExpanded={isLastAssistant && index === visible.length - 1} />;
            })}</article>;
          })}
          {currentLocalTranscript?.nextCursor&&currentLocalTranscript.order!=="latest"&&<button type="button" className="quiet-button" disabled={localTranscriptLoading} onClick={()=>void readLocalTranscript(currentLocalTranscript.nextCursor??undefined)}>Загрузить следующую страницу истории</button>}
        </div>
      </div>}
      {!showCreateSession && showScrollToLatest && <button className="scroll-latest" aria-label="Прокрутить к последним" onClick={scrollToBottom}>↓</button>}
      {activeSession?.needsPermission && !remoteSelection && !showCreateSession && <NativePermissionStrip key={JSON.stringify([activeSession.hostId,activeSession.harness,activeSession.id,activeSession.permissionDetails?.id])} session={activeSession} onRefresh={()=>{void loadSessions();if(activeKey)void loadDetails(activeKey,false);}}/>}
      {!dedicatedSection && <ComposerStack data={{
        goalAllowed, goalCommandUnavailable, outbox, dismissOutboxEntry, checkOutboxEntry, currentLocalTranscript, detailsVerified,
        cachedDetails, details, activeKey, activeSession, sending, activeOutbox, scopedOutbox,
        creation, sessionActivity, runningSince, cancellingOutbox, messageDispatcherRef, harnessAdapters, steerOutboxEntry,
        deleteOutboxEntry, editOutboxEntry, retryOutboxEntry, queueEdit, cancelQueueEdit, queueEditError, createNewSession,
        submitComposerGoal, isResumeMode, runAction, sendMessage, directory, setShowFleet,
        supportsImages, readOnlySession, imageInputRef, setAttachmentMenuOpen, uploadImages, supportsFiles, fileInputRef,
        attachmentMenuOpen, imageUploading, nativeGoalAllowed, openNativeGoal, attachmentControlRef, openCreateSession, effectiveDeliveryMode,
        deliveryMenuOpen, setDeliveryMenuOpen, deliveryModeChoice, composerImages, imageError, setComposerImages, archivedSession,
        composerTextareaRef, composer, setComposer, serviceTierControl, composerModel, modelSwitchHarness, modelMenuOpen,
        modelSwitching, toggleModelMenu, composerModelPending, modelSwitchError, modelOptionsLoading, modelOptionsHarness, modelOptions,
        changeSessionModel, appendVoiceTranscript, stopError, stopSending, supportsSteer, canOfferSendMode, clickSendButton
      }} />}
    </section>}
    {!dedicatedSection && activeKey && showInspector && !showCreateSession && <SessionInspector data={{activeKey, activeSession, sessionSettingsReturn, closeSessionInspector, sessionAutostart, sessionAutostartSaving, sessionAutostartError, inheritSessionAutostart, toggleSessionAutostart, autopilotSession, autopilotSessionSaving, autopilotSessionError, autopilotPolicyDraft, inheritAutopilotSession, toggleAutopilotSession, permissionModeLoading, permissionModeRead, refreshPermissionModeState, sessionFacts, selectedModel, details, remoteSelection, detailAttributes, detailsVerified, cachedDetails, visualizationUrl, sending, runAction, detailsError}} />}
  </main>;
}

function BrowserViewCache(){const [viewCacheSettings,setViewCacheSettings]=React.useState(()=>readViewCacheSettings(window.localStorage));const settings=React.useRef(viewCacheSettings);settings.current=viewCacheSettings;const [viewCache]=React.useState(()=>new SessionViewCache(indexedViewCacheStore(),()=>settings.current));const {identity,generation}=useCacheIdentity(viewCache);return <App key={generation} {...{viewCacheSettings,setViewCacheSettings,viewCache,identity}}/>;}
createRoot(document.getElementById("root")!).render(<AppErrorBoundary><BrowserViewCache/></AppErrorBoundary>);
