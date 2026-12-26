import * as React from "react";
import {sessionKey as keyOf, type SessionListSession} from "./session-list.js";
import {SessionMetadata, hasModelSource} from "./session-metadata.js";
import {ReadonlyPermissionModeFacts, type ReadonlyPermissionModeRead} from "./native-permission.js";
import {NamedSessionStopStatus} from "./state-separation-rows.js";
import {QuotaRecoveryControls} from "./quota-recovery-controls.js";
import {dotDisplayActivity, dotDisplayLabel} from "./fleet/RemoteSessionView.js";
import {emptyInspectorText} from "./session-error-text.js";
import {modelSourceLabel} from "./model-chip.js";
import {AUTOPILOT_HARNESS_LABELS, AUTOCONTINUE_HARNESSES, runAutomationWrite, type AutopilotHarness} from "./harness-automation-settings.js";
import type {DetailAttributes} from "./session-detail-identity.js";
import type {MeshAddress} from "../mesh/protocol.js";
import {SessionInspectBlock, type SessionInspectFacts} from "./session-work-target.js";
import type { SessionMessageView } from "../types/index.js";
import { activityMoment, activityTime, mcpToolUsage, sessionActivityEvents, type McpToolUsage } from "./session-activity.js";

/**
 * The work of the session, as the owner reads it in the inspector.
 *
 * Two questions live here: what the session changed and in which order, and
 * which MCP tools it called. Both are read from the transcript the panel
 * already holds; nothing is measured a second time.
 */

/** The moment of an event, in the owner's words. */
function moment(at: string | undefined): string {
  const day = activityMoment(at);
  const time = activityTime(at);
  return day ? `${day} · ${time}` : "";
}

/** The tools of the session, counted once each. */
export function McpUsageBlock({ usage, read }: { usage: McpToolUsage[]; read: boolean }) {
  return <details className="inspector-fold">
    <summary>MCP <span>{read ? usage.length : "—"}</span></summary>
    {usage.length
      ? <ul className="inspector-mcp-list">{usage.map((entry) => <li key={entry.name} title={entry.name}>
        <strong>{entry.name}</strong><small>{entry.count} вызовов</small>
      </li>)}</ul>
      : <p className="inspector-facts-empty">{read
        ? "вызовов MCP не зафиксировано"
        : "переписка не загружена — вызовы MCP появятся вместе с историей"}</p>}
  </details>;
}

/** The timeline of the work of the session. */
export function ActivityTimelineBlock({ messages }: { messages: readonly SessionMessageView[] | undefined }) {
  const events = React.useMemo(() => sessionActivityEvents(messages), [messages]);
  const shown = events.slice(-60).reverse();
  // Переписка прочитана и пуста — это не то же, что переписки нет: панель
  // говорит «действий не было», а не «панель ничего не знает».
  const read = messages !== undefined;
  return <details className="inspector-fold">
    <summary>Таймлайн изменений <span>{read ? events.length : "—"}</span></summary>
    {shown.length
      ? <ol className="inspector-timeline">{shown.map((event, index) => <li key={`${event.at || "x"}-${index}`} className={`timeline-kind-${event.kind}`}>
        <span className="timeline-time">{moment(event.at)}</span>
        <span className="timeline-body">
          <strong>{event.label}</strong>
          <small>{event.tool}{event.paths.length ? ` · ${event.paths.length} файл(ов)` : ""}</small>
        </span>
      </li>)}</ol>
      : <p className="inspector-facts-empty">{read
        ? "инструменты в переписке не вызывались"
        : "переписка не загружена — таймлайн появится, когда панель прочитает историю сессии"}</p>}
    {events.length > shown.length && <small className="settings-hint">Показаны последние {shown.length} из {events.length}.</small>}
  </details>;
}

/** The whole work of the session: the timeline and the MCP tools. */
export function SessionActivityPanel({ messages }: { messages: readonly SessionMessageView[] | undefined }) {
  const usage = React.useMemo(() => mcpToolUsage(messages), [messages]);
  // Переписка прочитана и пуста — это не то же, что переписки нет: панель
  // говорит «действий не было», а не «панель ничего не знает».
  const read = messages !== undefined;
  return <>
    <ActivityTimelineBlock messages={messages} />
    <McpUsageBlock usage={usage} read={read} />
  </>;
}

export type HerderSession = SessionListSession & {
  lastMessage?: string;
  model?: string;
  needsPermission?: boolean;
  permissionDetails?: {id:string;type:string;toolName?:string;description:string;details?:string};
  messageCount?: number;
  durationSec?: number;
  /** Траты сессии в долларах, если их сообщила среда. */
  costUsd?: number;
};
export type WebAutopilotSession = { harness: string; sessionId: string; enabled: boolean; source: "session" | "policy" | "plugin-default" | "default"; cwd?: string; updatedAt?: string };
export type WebSessionAutostart = { harness: string; sessionId: string; enabled: boolean; source: "session" | "harness" | "global" | "default"; cwd?: string; updatedAt?: string };
type AutomationScope = Pick<HerderSession, "harness" | "id">;
type SessionAutomationValue = WebAutopilotSession | WebSessionAutostart;
type SessionAutomationObservation<T> = {scope?: AutomationScope; value?: T; error?: string};
type SessionAutomationPatch<T> = Partial<Pick<SessionAutomationObservation<T>, "value" | "error">>;
type AutomationApi = <T>(path: string, init?: RequestInit) => Promise<T>;

export function sessionAutomationView<T extends SessionAutomationValue>(scope: AutomationScope | undefined, observation: SessionAutomationObservation<T>): SessionAutomationPatch<T> {
  if (!scope || observation.scope !== scope) return {};
  const value = observation.value;
  return {value: value?.harness === scope.harness && value.sessionId === scope.id ? value : undefined, error: observation.error};
}
export function sessionAutomationTransition<T>(current: SessionAutomationObservation<T>, scope: AutomationScope, patch: SessionAutomationPatch<T>): SessionAutomationObservation<T> {
  return current.scope === scope ? {...current, ...patch} : current;
}

/** The server stores policy by harness/id. A different visit needs a read, not the earlier receipt. */
export function revisitNeedsAutomationRead(origin: AutomationScope, current: AutomationScope | undefined): boolean {
  return Boolean(current && current !== origin && current.harness === origin.harness && current.id === origin.id);
}

function useScopedAutomation<T extends SessionAutomationValue>(api: AutomationApi, scope: AutomationScope | undefined, cwd: string, resource: "autopilot" | "session-autostart", supported: boolean) {
  const [observation, setObservation] = React.useState<SessionAutomationObservation<T>>({});
  const [saving, setSaving] = React.useState(false);
  const gate = React.useRef(false);
  const readEpoch = React.useRef(0);
  const latest = React.useRef<{scope: AutomationScope; cwd: string; read: () => Promise<void>} | undefined>(undefined);
  const current = sessionAutomationView(scope, observation);
  const path = scope ? `/api/${resource}/sessions/${encodeURIComponent(scope.harness)}/${encodeURIComponent(scope.id)}` : "";
  // Metadata may arrive later for the same legacy policy key without starting a new visit.
  const currentCwd = () => {
    const visit = latest.current;
    return visit && visit.scope === scope ? visit.cwd : cwd;
  };
  const query = () => `${path}?cwd=${encodeURIComponent(currentCwd())}`;
  const apply = (patch: SessionAutomationPatch<T>) => {
    if (scope) setObservation(previous => sessionAutomationTransition(previous, scope, patch));
  };
  const read = async () => {
    const epoch = ++readEpoch.current;
    try {
      const value = await api<T>(query());
      if (epoch === readEpoch.current) apply({value, error: undefined});
    } catch (error) {
      if (epoch === readEpoch.current) apply({value: undefined, error: (error as Error).message});
    }
  };
  React.useLayoutEffect(() => {
    latest.current = scope && supported ? {scope, cwd, read} : undefined;
    return () => { latest.current = undefined; };
  }, [scope, supported, cwd]);
  React.useEffect(() => {
    setObservation({scope});
    if (!scope || !supported) return;
    void read();
    return () => { readEpoch.current++; };
  }, [scope, supported]);
  const refresh = async () => {
    if (scope) apply({value: await api<T>(query())});
  };
  const write = async (inherit: boolean) => {
    if (!scope || (!inherit && !current.value)) return;
    await runAutomationWrite(gate, async () => {
      setSaving(true);
      apply({error: undefined});
      try {
        const value = inherit
          ? await api<T>(query(), {method: "DELETE"})
          : await api<T>(path, {method: "PUT", body: JSON.stringify({enabled: !current.value!.enabled, cwd: currentCwd()})});
        apply({value});
      } catch (error) {
        apply({error: (error as Error).message});
      } finally {
        const visit = latest.current;
        if (visit && revisitNeedsAutomationRead(scope, visit.scope)) await visit.read();
        setSaving(false);
      }
    });
  };
  return {...current, saving, refresh, toggle: () => write(false), inherit: () => write(true)};
}

/** Session policy reads and writes keep the selection that originated them, including after global saves. */
export function useSessionAutomation(api: AutomationApi, session: HerderSession | undefined) {
  // A new visit gets a new token even when it returns to the same native id.
  const scope = React.useMemo<AutomationScope | undefined>(() => session ? {
    harness: session.harness, id: session.id,
  } : undefined, [session?.harness, session?.id]);
  const autopilot = useScopedAutomation<WebAutopilotSession>(api, scope, session?.cwd ?? "", "autopilot", Boolean(scope && scope.harness in AUTOPILOT_HARNESS_LABELS));
  const autostart = useScopedAutomation<WebSessionAutostart>(api, scope, session?.cwd ?? "", "session-autostart", Boolean(scope && AUTOCONTINUE_HARNESSES.has(scope.harness)));
  return {
    autopilotSession: autopilot.value, autopilotSessionSaving: autopilot.saving, autopilotSessionError: autopilot.error,
    toggleAutopilotSession: autopilot.toggle, inheritAutopilotSession: autopilot.inherit, refreshAutopilotSession: autopilot.refresh,
    sessionAutostart: autostart.value, sessionAutostartSaving: autostart.saving, sessionAutostartError: autostart.error,
    toggleSessionAutostart: autostart.toggle, inheritSessionAutostart: autostart.inherit, refreshSessionAutostart: autostart.refresh,
  };
}

const lastSegment = (value?: string) => {
  if (!value) return "";
  const parts = value.split("/").filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : value;
};
const formatDuration = (seconds?: number) => {
  if (!Number.isFinite(seconds)) return "—";
  const total = Math.max(0, Math.round(seconds as number));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  return hours ? `${hours} ч ${minutes} мин` : `${minutes} мин ${total % 60} с`;
};
const metaNumber = (session: HerderSession, keys: string[]) => {
  for (const key of keys) {
    const value = session.meta?.[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
  }
  return undefined;
};


/** Current App-owned inspector values and callbacks; no separate state or authority. */
type SessionInspectorData = {
  activeKey: string; activeSession?: HerderSession;
  sessionSettingsReturn?: "autocontinue" | "autopilot"; closeSessionInspector: () => void;
  sessionAutostart?: WebSessionAutostart; sessionAutostartSaving: boolean; sessionAutostartError?: string;
  inheritSessionAutostart: () => Promise<void>; toggleSessionAutostart: () => Promise<void>;
  autopilotSession?: WebAutopilotSession; autopilotSessionSaving: boolean; autopilotSessionError?: string;
  autopilotPolicyDraft?: { enabled: boolean; harnesses: AutopilotHarness[] };
  inheritAutopilotSession: () => Promise<void>; toggleAutopilotSession: () => Promise<void>;
  permissionModeLoading: boolean; permissionModeRead?: ReadonlyPermissionModeRead;
  refreshPermissionModeState: () => Promise<void>;
  sessionFacts?: SessionInspectFacts; selectedModel?: string; details: {session: HerderSession; messages: SessionMessageView[]} | null;
  remoteSelection?: MeshAddress; detailAttributes: DetailAttributes; detailsVerified: boolean; cachedDetails: boolean;
  visualizationUrl?: string; sending: boolean; runAction: (action: "resume" | "stop" | "recover") => Promise<void>; detailsError?: string;
};

export function SessionInspector({data}: {data: SessionInspectorData}) {
  const {activeKey, activeSession, sessionSettingsReturn, closeSessionInspector, sessionAutostart, sessionAutostartSaving, sessionAutostartError, inheritSessionAutostart, toggleSessionAutostart, autopilotSession, autopilotSessionSaving, autopilotSessionError, autopilotPolicyDraft, inheritAutopilotSession, toggleAutopilotSession, permissionModeLoading, permissionModeRead, refreshPermissionModeState, sessionFacts, selectedModel, details, remoteSelection, detailAttributes, detailsVerified, cachedDetails, visualizationUrl, sending, runAction, detailsError} = data;
  return <aside className="inspector-pane" id="session-inspector" aria-labelledby="session-inspector-title"><div className="inspector-heading"><h2 id="session-inspector-title">Сводка сессии</h2><button className={sessionSettingsReturn ? "quiet-button" : "icon-button"} onClick={closeSessionInspector} aria-label={sessionSettingsReturn ? "Вернуться к общим настройкам" : "Закрыть сводку сессии"}>{sessionSettingsReturn ? "← К общим настройкам" : "×"}</button></div>{activeSession ? <><div className="inspector-overview"><div className="inspector-title">{cleanSessionTitle(activeSession.title) || activeSession.title || activeSession.id}</div><div className="inspector-status"><span className={`status-dot status-${statusClass(dotDisplayActivity(activeSession) ?? activeSession.status)}`} /><span className={`status-label status-${statusClass(dotDisplayActivity(activeSession) ?? activeSession.status)}`}>{activeSession.meta?.humanStopHeld === true ? "Явная остановка — автоматика приостановлена" : (dotDisplayLabel(activeSession) ?? statusLabel(activeSession.status))}</span></div><dl><dt>Агент</dt><dd>{activeSession.harness}</dd><dt>Папка</dt><dd title={activeSession.cwd}>{lastSegment(activeSession.cwd)}</dd>{activeSession.messageCount !== undefined && <><dt>Сообщения</dt><dd>{activeSession.messageCount}</dd></>}{activeSession.durationSec !== undefined && <><dt>Длительность</dt><dd>{formatDuration(activeSession.durationSec)}</dd></>}{hasModelSource(activeSession.model) && <><dt>Источник</dt><dd title={activeSession.model}>{modelSourceLabel(activeSession.model)}</dd></>}{metaNumber(activeSession, ["total_tokens", "totalTokens", "tokens"]) !== undefined && <><dt>Токены</dt><dd>{metaNumber(activeSession, ["total_tokens", "totalTokens", "tokens"])}</dd></>}<><dt>Траты</dt><dd>{typeof activeSession.costUsd === "number" ? `$${activeSession.costUsd.toFixed(4)}` : "среда не сообщает"}</dd></></dl></div>
      <details className="inspector-section"><summary>Управление и автопилот</summary><div className="inspector-section-body">{sessionAutostart && <div className="autopilot-control session-autostart-control"><div><span className="eyebrow">АВТОПРОДОЛЖЕНИЕ</span><strong>{sessionAutostart.enabled ? "Включено" : "Выключено"}</strong><small>{sessionAutostart.source === "session" ? "Отдельная настройка этой сессии. Переключатель применяется сразу только здесь." : sessionAutostart.source === "harness" ? `Сейчас наследуется общая настройка для ${activeSession.harness}. Нажатие создаст исключение только для этой сессии и применится сразу.` : sessionAutostart.source === "global" ? "Сейчас наследуется общий переключатель. Нажатие создаст исключение только для этой сессии и применится сразу." : "Используется значение по умолчанию. Нажатие создаст отдельную настройку только для этой сессии и применится сразу."}</small>{sessionAutostart.source === "session" && <button className="inherit-button" disabled={sessionAutostartSaving} onClick={() => void inheritSessionAutostart()}>Использовать общую настройку {activeSession.harness}</button>}</div><button className={`switch-control ${sessionAutostart.enabled ? "enabled" : ""}`} role="switch" aria-checked={sessionAutostart.enabled} aria-label="Автопродолжение для текущей сессии" disabled={sessionAutostartSaving} onClick={() => void toggleSessionAutostart()}><span /></button></div>}{sessionAutostartError && <small className="autopilot-error">{sessionAutostartError}</small>}{["opencode", "zcode"].includes(activeSession.harness) && <QuotaRecoveryControls session={{harness: activeSession.harness, id: activeSession.id, cwd: activeSession.cwd}} />}{autopilotSession && <div className="autopilot-control"><div><span className="eyebrow">АВТОПИЛОТ</span><strong>{autopilotSession.enabled ? "Включён" : "Выключен"}</strong><small>{autopilotSession.source === "session" ? "Отдельная настройка этой сессии. Переключатель применяется сразу только здесь." : autopilotSession.source === "policy" ? (autopilotPolicyDraft?.enabled && !autopilotPolicyDraft.harnesses.includes(activeSession.harness as AutopilotHarness) ? `${AUTOPILOT_HARNESS_LABELS[activeSession.harness as AutopilotHarness]} выключен в общих настройках сред. Нажатие включит автопилот только для этой сессии и применится сразу.` : "Сейчас наследуется общая настройка автопилота. Нажатие создаст исключение только для этой сессии и применится сразу.") : autopilotSession.source === "plugin-default" ? "Сейчас наследуется настройка среды. Нажатие создаст исключение только для этой сессии и применится сразу." : "По умолчанию выключен. Нажатие включит автопилот только для этой сессии и применится сразу."}</small>{autopilotSession.source === "session" && <button className="inherit-button" disabled={autopilotSessionSaving} onClick={() => void inheritAutopilotSession()}>Использовать общую настройку</button>}</div><button className={`switch-control ${autopilotSession.enabled ? "enabled" : ""}`} role="switch" aria-checked={autopilotSession.enabled} aria-label="Автопилот для текущей сессии" disabled={autopilotSessionSaving} onClick={() => void toggleAutopilotSession()}><span /></button></div>}{autopilotSessionError && <small className="autopilot-error">{autopilotSessionError}</small>}{!AUTOCONTINUE_HARNESSES.has(activeSession.harness) && <p className="settings-help">Автопродолжение после сбоя в этой среде пока недоступно. Можно продолжить сессию вручную.</p>}</div></details>
      <details className="inspector-section"><summary>Разрешения и диагностика</summary><div className="inspector-section-body"><section className="permission-mode-control" aria-label="Режим разрешений сессии"><div className="permission-mode-heading"><span className="eyebrow">РЕЖИМ РАЗРЕШЕНИЙ</span><button className="quiet-button" disabled={permissionModeLoading} onClick={() => void refreshPermissionModeState()}>{permissionModeLoading ? "Читаю…" : "Обновить"}</button></div>{permissionModeLoading && !permissionModeRead ? <small>Читаю состояние выбранной сессии…</small> : permissionModeRead?.available && permissionModeRead.permissionState ? <><ReadonlyPermissionModeFacts state={permissionModeRead.permissionState}/><small>Режим показан только для чтения. Изменение режима доступно через нативное окно, если среда это поддерживает.</small></> : <small>{permissionModeRead?.reason || "Нативное состояние режима недоступно для этой среды."}</small>}</section>{activeSession?.harness === "minimax-code" && activeSession.hostId && <MinimaxExecPolicyPanel key={`${activeSession.hostId}/${activeSession.id}`} session={activeSession} />}<SessionInspectBlock facts={sessionFacts} pendingModel={selectedModel} /></div></details>
      <SessionActivityPanel messages={details?.messages} />{activeSession.hostId && !remoteSelection && !activeSession.remote && <NamedSessionStopStatus target={{hostId:activeSession.hostId,harness:activeSession.harness,sessionId:activeSession.id}} verified={Boolean(detailAttributes["data-details-verified"]==="true" && detailAttributes["data-host-id"]===activeSession.hostId && detailAttributes["data-harness"]===activeSession.harness && detailAttributes["data-native-session-id"]===activeSession.id)} />}{activeSession.hostId && <SessionMetadata sessionId={activeSession.id} harness={activeSession.harness} hostId={activeSession.hostId} renameVerified={Boolean(!remoteSelection && !activeSession.remote && detailAttributes["data-details-verified"]==="true" && detailAttributes["data-host-id"]===activeSession.hostId && detailAttributes["data-harness"]===activeSession.harness && detailAttributes["data-native-session-id"]===activeSession.id)} verified={Boolean(detailsVerified && !cachedDetails && details?.session && keyOf(details.session)===activeKey && details.session.hostId===activeSession.hostId)} />}{activeSession.messageCount === 0 && <div className="inspector-empty-metrics">Пока нет сообщений. Отправьте сообщение или продолжите сессию.</div>}<div className="inspector-actions">{visualizationUrl && <a className="quiet-button" href={visualizationUrl} target="_blank" rel="noreferrer" title="История сообщений и изменений файлов — в новой вкладке">Визуализация ↗</a>}{(["chatgpt","zai"].includes(activeSession.harness)
  ? activeSession.meta?.stopVisible === true
  : (activeSession.status === "running" || sending))
  && <button className="stop-button" onClick={() => void runAction("stop")}>Остановить</button>}{(!sending && activeSession.status !== "running" && (activeSession.status === "stopped" || activeSession.status === "error" || activeSession.meta?.humanStopHeld === true)) && <button className="primary-button" onClick={() => void runAction("resume")}>Возобновить работу</button>}{activeSession.status === "error" && <button className="quiet-button" onClick={() => void runAction("recover")}>Восстановить</button>}</div></> : <div className="empty-inspector">{emptyInspectorText(activeKey, detailsError)}</div>}</aside>;
}

export const statusLabel = (status: string) => {
  switch (status) {
    case "running": return "Работает";
    case "needs_input": return "Ждёт ответа";
    case "waiting": return "Ожидает выбора";
    case "error": return "Ошибка";
    case "idle": return "Ожидает ввода";
    case "stopped":
    case "completed": return "Остановлена";
    case "archived": return "В архиве";
    default: return status;
  }
};
export const statusClass = (status: string) => {
  switch (status) {
    case "running": return "running";
    case "waiting":
    case "needs_input": return "waiting";
    case "error": return "error";
    case "idle": return "idle";
    default: return "stopped";
  }
};
const stripServiceMarkers = (raw: string): { text: string; attachments: number } => {
  let text = raw;
  let attachments = 0;
  const requestMatch = text.match(/##\s*My\s+request:\s*/i);
  if (requestMatch && requestMatch.index !== undefined) text = text.slice(requestMatch.index + requestMatch[0].length);
  const filesMatch = text.match(/#\s*Files\s+(?:mentioned|pasted)\s+by\s+the\s+user[^\n]*\n?/i);
  if (filesMatch && filesMatch.index !== undefined) {
    const after = text.slice(filesMatch.index + filesMatch[0].length);
    const listBlock = after.match(/^[ \t]*[-*][ \t]+[^\n]*\n?/m);
    if (listBlock) {
      const listEnd = after.indexOf(listBlock[0]) + (after.slice(after.indexOf(listBlock[0])).match(/^(?:[ \t]*[-*][ \t]+[^\n]*\n?)+/)?.[0].length ?? listBlock[0].length);
      attachments = (after.slice(after.indexOf(listBlock[0]), listEnd).match(/[-*]/g) || []).length;
      text = text.slice(0, filesMatch.index) + after.slice(listEnd);
    } else text = text.slice(0, filesMatch.index) + after;
  }
  text = text
    .replace(/##\s*codex-clipboard-\S*/gi, "")
    .replace(/Image\s+attachment:\s*(?:true|false)/gi, "")
    .replace(/Distinguish\s+instructions\s+in\s+attached\s+documents[^\n]*/gi, "");
  text = text.replace(/^#{1,6}[ \t]*/gm, "").replace(/<agent-herder-[^>]*>/g, " ");
  return { text, attachments };
};
export const cleanSessionTitle = (raw?: string): string => {
  if (!raw) return "";
  const { text, attachments } = stripServiceMarkers(raw);
  const lines = text.split("\n").map((line) => line.trim()).filter(Boolean);
  const chosen = lines.find((line) => !/^[-*+]\s/.test(line) && !/^</.test(line)) || lines[0] || "";
  const clean = chosen.replace(/^[-*+]\s*/, "").trim();
  return `${attachments > 0 ? `📎 ${attachments} ф. ` : ""}${clean}`.trim();
};
const cleanPreview = (raw?: string): string => {
  if (!raw) return "";
  const { text } = stripServiceMarkers(raw);
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > 120 ? `${flat.slice(0, 120)}…` : flat;
};
export const formatLoadTiming = (value?: number) => {
  if (value === undefined || !Number.isFinite(value)) return "—";
  if (value < 1000) return `${Math.round(value)}ms`;
  return `${(value / 1000).toFixed(value < 10_000 ? 1 : 0)}s`;
};

type MinimaxExecPolicyMode = "unset" | "smart" | "full" | "off";
type MinimaxExecPolicy = { target: { hostId: string; harness: "minimax-code"; sessionId: string }; scope: "next_herder_cli_exec"; mode: MinimaxExecPolicyMode; revision: number; updatedAt: string };
type MinimaxExecPolicyRead = { available: boolean; policy?: MinimaxExecPolicy; nativeMode?: { state: "unknown"; reason: string }; error?: string };
function MinimaxExecPolicyPanel({ session }: { session: { hostId?: string; harness: string; id: string } }) {
  const [read, setRead] = React.useState<MinimaxExecPolicyRead>();
  const [choice, setChoice] = React.useState<MinimaxExecPolicyMode>("unset");
  const [loading, setLoading] = React.useState(true);
  const [saving, setSaving] = React.useState(false);
  const [error, setError] = React.useState("");
  const refresh = React.useCallback(async () => {
    setLoading(true);
    try {
      const response = await fetch(`/api/sessions/minimax-code/${encodeURIComponent(session.id)}/herder-exec-policy`, { cache: "no-store", signal: AbortSignal.timeout(10_000) });
      const next = await response.json().catch(() => undefined) as MinimaxExecPolicyRead | undefined;
      if (!response.ok || !next?.available || !next.policy) throw new Error(next?.error || "Настройка политики недоступна.");
      setRead(next);
      setChoice(next.policy.mode);
      setError("");
    } catch (cause) { setRead(undefined); setError(cause instanceof Error ? cause.message : "Настройка политики недоступна."); }
    finally { setLoading(false); }
  }, [session.id]);
  React.useEffect(() => { void refresh(); }, [refresh, session.hostId]);
  const save = React.useCallback(async () => {
    if (!session.hostId || !read?.policy || saving) return;
    setSaving(true); setError("");
    try {
      const response = await fetch(`/api/sessions/minimax-code/${encodeURIComponent(session.id)}/herder-exec-policy`, {
        method: "PUT", headers: { "content-type": "application/json" }, signal: AbortSignal.timeout(10_000),
        body: JSON.stringify({ hostId: session.hostId, expectedRevision: read.policy.revision, mode: choice }),
      });
      const receipt = await response.json().catch(() => undefined) as { state?: string; policy?: MinimaxExecPolicy; error?: string } | undefined;
      if (!response.ok || receipt?.state !== "configured" || !receipt.policy) throw new Error(receipt?.error || "Настройка не сохранена.");
      setRead((current) => current ? { ...current, policy: receipt.policy } : current);
      setChoice(receipt.policy.mode);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Настройка не сохранена.");
      await refresh();
    } finally { setSaving(false); }
  }, [session.hostId, session.id, read?.policy, choice, saving, refresh]);
  const label = (mode: MinimaxExecPolicyMode) => mode === "unset" ? "Как сейчас (без override)" : mode === "full" ? "Полный доступ" : mode === "off" ? "Без инструментов" : "Smart";
  return <section className="permission-mode-control" aria-label="Политика запусков MiniMax через BezHarness">
    <div className="permission-mode-heading"><span className="eyebrow">ЗАПУСКИ ЧЕРЕЗ HERDER</span><button className="quiet-button" disabled={loading || saving} onClick={() => void refresh()}>{loading ? "Читаю…" : "Обновить"}</button></div>
    <div className="permission-mode-facts"><span>Текущий native режим</span><strong>неизвестен</strong><span>Для новых запусков через BezHarness</span><strong>{read?.policy ? label(read.policy.mode) : "не загружено"}</strong></div>
    <small>Политика применяется только к точному MiniMax CLI fallback. Если доступен Desktop путь, отправка с ненулевой политикой будет остановлена; BezHarness не переключает транспорт молча. Native режим сессии это не меняет.</small>
    {read?.policy && <div className="permission-mode-editor"><label>Политика следующих запусков<select aria-label="Политика запусков MiniMax через BezHarness" value={choice} onChange={(event) => setChoice(event.target.value as MinimaxExecPolicyMode)} disabled={saving || loading}><option value="unset">{label("unset")}</option><option value="smart">{label("smart")}</option><option value="full">{label("full")}</option><option value="off">{label("off")}</option></select></label><button className="quiet-button" disabled={saving || loading || choice === read.policy.mode} onClick={() => void save()}>{saving ? "Сохраняю…" : "Сохранить для BezHarness"}</button><small>Версия настройки: {read.policy.revision}. Изменение блокируется, пока отправка в эту сессию уже принята.</small></div>}
    {error && <small className="permission-mode-error">{error}</small>}
  </section>;
}
