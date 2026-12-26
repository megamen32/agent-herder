import * as React from "react";
import {sessionKey as keyOf, type SessionListSession} from "./session-list.js";
import {SessionMetadata, hasModelSource} from "./session-metadata.js";
import {ReadonlyPermissionModeFacts, type ReadonlyPermissionModeRead} from "./native-permission.js";
import {SessionActivityPanel} from "./session-activity-panel.js";
import {NamedSessionStopStatus} from "./state-separation-rows.js";
import {QuotaRecoveryControls} from "./quota-recovery-controls.js";
import {dotDisplayActivity, dotDisplayLabel} from "./fleet/RemoteSessionView.js";
import {emptyInspectorText} from "./session-error-text.js";
import {modelSourceLabel} from "./model-chip.js";
import {AUTOPILOT_HARNESS_LABELS, AUTOCONTINUE_HARNESSES, type AutopilotHarness} from "./harness-automation-settings.js";
import type {DetailAttributes} from "./session-detail-identity.js";
import type {SessionMessageView} from "../types/index.js";
import type {MeshAddress} from "../mesh/protocol.js";

/** The four states of one work-target operation; the same states the MCP tool returns. */
export type SessionTargetState = "updated" | "unchanged" | "unreachable" | "unsupported";

/** Receipt of one work-target operation, exactly as the server answers it. */
export type SessionTargetReceipt = {
  sessionId: string;
  harness: string;
  hostId: string;
  cwd: string;
  previous: { hostId: string; cwd: string };
  state: SessionTargetState;
  reason?: string;
};

/** How the result is shown to the owner. */
export type SessionTargetOutcome = { state: SessionTargetState; message: string; tone: "ok" | "neutral" | "error" };

/** A machine of the fleet with the label the owner knows it by. */
export type WorkTargetHost = { hostId: string; label: string };

/** The live session whose work place is shown. */
export type WorkTargetSession = { id: string; harness: string; cwd: string; hostId?: string };

/** One file the agent changed, as the server proves it. */
export type SessionFileFact = { path: string; operation: string };

/** One child session, as the owner reads it. */
export type SessionSubagentFact = { id: string; name: string; named: boolean; role?: string; status: string };

/** What the session inspector knows for certain about the session. */
export type SessionInspectFacts = {
  model: { native?: string };
  lastAction: { label: string; tool?: string; at?: string } | null;
  files: SessionFileFact[];
  worktreeFiles: string[];
  subagents: { count: number; items: SessionSubagentFact[] };
  history: { source: string; complete: boolean };
};

/**
 * The machine labels the owner already knows. A raw host id says nothing about
 * which machine it is, so the fleet names them in words.
 */
const MACHINE_LABELS: Record<string, string> = {
  "roomhacker-server-100": "Сервер 100",
  "server-100": "Сервер 100",
  "roomhacker-server-88": "Сервер 88",
  "server-88": "Сервер 88",
  "roomhacker-server-44": "Сервер 44",
  "server-44": "Сервер 44",
  "roomhacker-mac-mini": "Mac Mini",
  "mac-mini": "Mac Mini",
  "roomhacker-mac-m1": "Mac M1",
  "mac-m1": "Mac M1",
};

/** The machine a session works on, named in the owner's words. */
export function machineLabel(hostId: string | undefined, hostLabel?: string): string {
  if (!hostId) return hostLabel || "Машина не подтверждена";
  const known = MACHINE_LABELS[hostId.toLowerCase()];
  if (known) return known;
  return hostLabel || hostId;
}

/** The status of a child session, in the owner's words. */
export function subagentStatusLabel(status: string): string {
  const labels: Record<string, string> = {
    running: "Работает",
    idle: "Ожидает запуска",
    needs_input: "Ждёт ответа",
    stopped: "Остановлена",
    completed: "Завершена",
    error: "Ошибка",
  };
  return labels[status] || status;
}

/**
 * The one model line the owner reads. A pending next-answer model is not the
 * same fact as the model the session runs on now, so it is marked apart.
 */
export function modelRows(native: string | undefined, pending: string | undefined): { label: string; value: string; pending?: boolean }[] {
  const current = native?.trim() || "";
  const next = pending?.trim() || "";
  const rows: { label: string; value: string; pending?: boolean }[] = [{ label: "Модель", value: current || "не подтверждена" }];
  if (next && next !== current) rows.push({ label: "Следующий ответ", value: next, pending: true });
  return rows;
}

/**
 * Human-facing result of one operation. An unreachable machine never reads as
 * success: it says the machine is unreachable and why.
 */
export function sessionTargetOutcome(receipt: SessionTargetReceipt): SessionTargetOutcome {
  switch (receipt.state) {
    case "updated":
      return { state: "updated", message: "Рабочая машина и каталог обновлены", tone: "ok" };
    case "unchanged":
      return { state: "unchanged", message: "Ничего не изменилось", tone: "neutral" };
    case "unreachable":
      return { state: "unreachable", message: `Машина недоступна: ${receipt.reason ?? "причина неизвестна"}`, tone: "error" };
    case "unsupported":
      return { state: "unsupported", message: `Эта машина не поддерживает смену рабочего места: ${receipt.reason ?? "причина неизвестна"}`, tone: "error" };
  }
}

/** Machine label of the owner; the raw id stays visible next to it. */
export function workTargetHostLabel(hosts: WorkTargetHost[], hostId: string): string {
  const found = hosts.find((host) => host.hostId.toLowerCase() === hostId.toLowerCase());
  return found?.label ?? hostId;
}

/** The body of one work-target operation; an empty field keeps the current value. */
export function workTargetRequestBody(
  session: { id: string; harness: string },
  hostId: string,
  cwd: string,
): { sessionId: string; harness: string; hostId?: string; cwd?: string } {
  const machine = hostId.trim();
  const directory = cwd.trim();
  return {
    sessionId: session.id,
    harness: session.harness,
    ...(machine ? { hostId: machine } : {}),
    ...(directory ? { cwd: directory } : {}),
  };
}

/** Reads the effective work target of a live session; an unreadable session has no target. */
export async function readWorkTarget(session: { id: string; harness: string }): Promise<SessionTargetReceipt | undefined> {
  try {
    const query = new URLSearchParams({ sessionId: session.id, harness: session.harness });
    const response = await fetch(`/api/session-target?${query.toString()}`, { headers: { accept: "application/json" }, cache: "no-store" });
    if (!response.ok) return undefined;
    const body = await response.json().catch(() => undefined) as SessionTargetReceipt | undefined;
    return body && typeof body.hostId === "string" && typeof body.cwd === "string" ? body : undefined;
  } catch {
    return undefined;
  }
}

/** Applies the work target and returns the honest receipt of the server. */
export async function applyWorkTarget(
  session: { id: string; harness: string },
  hostId: string,
  cwd: string,
): Promise<{ receipt?: SessionTargetReceipt; error?: string }> {
  try {
    const response = await fetch("/api/session-target", {
      method: "POST",
      headers: { "content-type": "application/json", accept: "application/json" },
      body: JSON.stringify(workTargetRequestBody(session, hostId, cwd)),
    });
    const payload = await response.json().catch(() => undefined) as (SessionTargetReceipt & { error?: string }) | undefined;
    if (!response.ok) return { error: payload?.error ?? `Запрос отклонён (${response.status})` };
    if (!payload || typeof payload.state !== "string") return { error: "Сервер не вернул состояние рабочего места." };
    return { receipt: payload };
  } catch (error) {
    return { error: `Не удалось применить рабочее место: ${(error as Error).message}` };
  }
}

/** Value of the machine select that asks for a machine outside the known fleet. */
const CUSTOM_HOST = "__custom__";

/** What a conversion of a working session into OpenCode actually achieved. */
export type SessionConvertOutcome = {
  ok: boolean;
  /** The conversation was carried over: how many messages, and where. */
  transferred: { messageCount?: number; targetSessionId?: string; targetPath?: string };
  /** Whether the running OpenCode server serves that new session. */
  visibleInOpenCode: boolean;
  /** Which refusal it was, when the new session is not visible. */
  visibilityCause?: string;
  /** Why the new session is or is not visible, in the owner's words. */
  visibilityNote: string;
  /** The original session stays exactly where it was. */
  stayed: { sessionId: string; harness: string; path?: string };
  error?: string;
};

/**
 * What the owner reads after a conversion.
 *
 * A conversion that the running OpenCode server does not serve is never read
 * as a success: the text says the conversation was carried over, then says
 * that the owner will not see it and why.
 */
export function convertOutcomeText(outcome: SessionConvertOutcome): string {
  if (!outcome.ok) return outcome.error || "Перевод не удался.";
  const count = outcome.transferred.messageCount;
  const where = outcome.transferred.targetPath ? ` в ${outcome.transferred.targetPath}` : "";
  const carried = count !== undefined ? `Перенесено сообщений: ${count}${where}.` : `Перевод выполнен${where}.`;
  if (outcome.visibleInOpenCode) return `${carried} Новая сессия видна в работающем OpenCode. Исходная сессия Codex осталась на месте.`;
  const cause = outcome.visibilityNote || "причина не названа";
  return `${carried} Переведено, но живой OpenCode её не показывает — причина: ${cause}. Исходная сессия Codex осталась на месте.`;
}

/** The owner sees what the action changes before pressing it. */
export function convertActionHint(): string {
  return "Переносит переписку этой сессии Codex в новую сессию OpenCode. Исходная сессия Codex остаётся на месте.";
}

/**
 * Converts a working session into OpenCode through the mechanism BezHarness
 * already has. The answer the owner gets says what was carried over and
 * whether the new session is visible — never more than was proven.
 */
export async function convertSessionToOpenCode(session: { id: string; harness: string }): Promise<SessionConvertOutcome> {
  try {
    const response = await fetch(`/api/sessions/${encodeURIComponent(session.harness)}/${encodeURIComponent(session.id)}/convert`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ to: "opencode" }),
    });
    const body = await response.json().catch(() => undefined) as Partial<SessionConvertOutcome> | undefined;
    if (!response.ok || !body) {
      return {
        ok: false,
        transferred: {},
        visibleInOpenCode: false,
        visibilityNote: "",
        stayed: { sessionId: session.id, harness: session.harness },
        error: body?.error || `Сервер ответил ошибкой ${response.status}.`,
      };
    }
    return {
      ok: true,
      transferred: body.transferred || {},
      visibleInOpenCode: body.visibleInOpenCode === true,
      visibilityCause: body.visibilityCause,
      visibilityNote: body.visibilityNote || "",
      stayed: body.stayed || { sessionId: session.id, harness: session.harness },
      error: body.error,
    };
  } catch (error) {
    return {
      ok: false,
      transferred: {},
      visibleInOpenCode: false,
      visibilityNote: "",
      stayed: { sessionId: session.id, harness: session.harness },
      error: `Перевод не удался: ${error instanceof Error ? error.message : String(error)}`,
    };
  }
}

/** Reads what the session inspector can prove about this session. */
export async function readSessionInspectFacts(session: { id: string; harness: string }): Promise<SessionInspectFacts | undefined> {
  try {
    const query = new URLSearchParams({ sessionId: session.id, harness: session.harness });
    const response = await fetch(`/api/sessions/${encodeURIComponent(session.harness)}/${encodeURIComponent(session.id)}/inspect`, { headers: { accept: "application/json" }, cache: "no-store" });
    if (!response.ok) return undefined;
    const body = await response.json().catch(() => undefined) as SessionInspectFacts | undefined;
    return body && typeof body === "object" ? body : undefined;
  } catch {
    return undefined;
  }
}

/**
 * The block that answers "what is the agent doing now", "which files did it
 * change" and "who are the subagents". What the server cannot prove is said
 * plainly instead of being invented.
 *
 * The block lives in the inspector of the right panel: the chat itself keeps
 * its height for the conversation. Every long list is folded behind its own
 * summary, so the panel shows the count first and the details on demand.
 */
export function SessionInspectBlock({ facts, pendingModel }: { facts?: SessionInspectFacts; pendingModel?: string; loading?: boolean }) {
  if (!facts) {
    return <section className="inspector-facts" aria-label="Работа по сессии">
      <span className="eyebrow">РАБОТА ПО СЕССИИ</span>
      <p className="inspector-facts-empty">Данных о работе сессии пока нет — обновите сессию.</p>
    </section>;
  }
  const rows = modelRows(facts.model.native, pendingModel);
  const files = facts.files.length ? facts.files : facts.worktreeFiles.map((path) => ({ path, operation: "Изменение файлов" }));
  const shown = files.slice(0, 200);
  return <section className="inspector-facts" aria-label="Работа по сессии">
    <span className="eyebrow">РАБОТА ПО СЕССИИ</span>
    <dl>
      {rows.map((row) => <React.Fragment key={row.label}>
        <dt>{row.label}</dt>
        <dd className={row.pending ? "inspector-facts-pending" : undefined}>{row.value}</dd>
      </React.Fragment>)}
      <dt>Сейчас</dt>
      <dd>{facts.lastAction ? `${facts.lastAction.label}${facts.lastAction.tool ? ` · ${facts.lastAction.tool}` : ""}` : "действий пока нет"}</dd>
    </dl>
    <details className="inspector-fold" open>
      <summary>Файлы <span>{files.length}</span></summary>
      {files.length
        ? <ul className="inspector-facts-files">{shown.map((file) => <li key={file.path} title={file.path}>{file.path}</li>)}</ul>
        : <p className="inspector-facts-empty">изменённых файлов не зафиксировано</p>}
      {files.length > shown.length && <small className="settings-hint">Показаны первые {shown.length} из {files.length}.</small>}
    </details>
    <details className="inspector-fold">
      <summary>Субагенты <span>{facts.subagents.count}</span></summary>
      {facts.subagents.count
        ? <ul className="inspector-facts-subagents">{facts.subagents.items.map((child) => <li key={child.id}>
          <strong>{child.name}</strong>
          <small>{[child.role, subagentStatusLabel(child.status)].filter(Boolean).join(" · ")}</small>
        </li>)}</ul>
        : <p className="inspector-facts-empty">дочерних сессий нет</p>}
    </details>
  </section>;
}

/** Фокус наш, если он внутри поповера или на самой шестерёнке. */
function focusIsOurs(popover: HTMLElement | null, gear: HTMLElement | null): boolean {
  const active = document.activeElement;
  if (!active) return false;
  return Boolean(popover?.contains(active) || gear?.contains(active));
}

/** Может ли элемент принять фокус — чтобы не отнимать его у того, куда кликнули. */
function canTakeFocus(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  return target.matches("a[href], button, input, select, textarea, [tabindex]");
}

/**
 * The work target of one live session: the machine it works on and the
 * directory it works in. The server owns the truth — this block shows it and
 * asks for a change, and it never presents an unreachable machine as done.
 */
export function SessionWorkTarget({ session, hosts, localHostId, onApplied, showConvert = true, expanded = false, onExpandedChange, settingsMenu }: {
  session: WorkTargetSession;
  hosts: WorkTargetHost[];
  localHostId?: string;
  onApplied?: (receipt: SessionTargetReceipt) => void;
  showConvert?: boolean;
  /** The header of the chat is folded by default; the owner unfolds it when the work place matters. */
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
  /** The menu of every setting of the panel; the small gear of the header opens it. */
  settingsMenu?: React.ReactNode;
}) {
  const [current, setCurrent] = React.useState({ hostId: session.hostId ?? localHostId ?? "", cwd: session.cwd });
  const [hostId, setHostId] = React.useState(current.hostId);
  const [cwd, setCwd] = React.useState(current.cwd);
  const [custom, setCustom] = React.useState(false);
  const [customHostId, setCustomHostId] = React.useState("");
  const [outcome, setOutcome] = React.useState<SessionTargetOutcome>();
  const [error, setError] = React.useState<string>();
  const [pending, setPending] = React.useState(false);
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [converting, setConverting] = React.useState(false);
  const [convertResult, setConvertResult] = React.useState<string>();
  const gearRef = React.useRef<HTMLButtonElement>(null);
  const popoverRef = React.useRef<HTMLDivElement>(null);
  // Фокус вернётся на шестерёнку, только если он был наш и его не забрал другой элемент.
  const restoreFocusRef = React.useRef(false);

  const convert = async () => {
    setConverting(true);
    setConvertResult(undefined);
    try {
      const outcome = await convertSessionToOpenCode({ id: session.id, harness: session.harness });
      setConvertResult(convertOutcomeText(outcome));
    } finally {
      setConverting(false);
    }
  };

  // The declared work target is the truth; the session row only knows where it started.
  React.useEffect(() => {
    let live = true;
    const fallback = { hostId: session.hostId ?? localHostId ?? "", cwd: session.cwd };
    setCurrent(fallback);
    setHostId(fallback.hostId);
    setCwd(fallback.cwd);
    setCustom(false);
    setCustomHostId("");
    setOutcome(undefined);
    setError(undefined);
    void readWorkTarget({ id: session.id, harness: session.harness }).then((receipt) => {
      if (!live || !receipt) return;
      setCurrent({ hostId: receipt.hostId, cwd: receipt.cwd });
      setHostId(receipt.hostId);
      setCwd(receipt.cwd);
    });
    return () => { live = false; };
  }, [session.id, session.harness]);

  // Пока поповер открыт, Escape закрывает его, а клик мимо — тоже.
  React.useEffect(() => {
    if (!settingsOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      // Фокус возвращается на шестерёнку, только если он ещё наш.
      restoreFocusRef.current = focusIsOurs(popoverRef.current, gearRef.current);
      setSettingsOpen(false);
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (popoverRef.current?.contains(target)) return;
      if (gearRef.current?.contains(target)) return;
      // Клик мимо: закрываем. Фокус отдаём тому, куда кликнули, если он его умеет принять.
      restoreFocusRef.current = !canTakeFocus(target) && focusIsOurs(popoverRef.current, gearRef.current);
      setSettingsOpen(false);
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("pointerdown", onPointerDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("pointerdown", onPointerDown);
    };
  }, [settingsOpen]);

  // Фокус живёт в поповере, пока поповер открыт, и возвращается на шестерёнку, когда его закрывают.
  React.useEffect(() => {
    if (settingsOpen) {
      const popover = popoverRef.current;
      // Поповер мог не отрисоваться вовсе (нет меню) — тогда фокус трогать нечего.
      if (!popover) return;
      const first = popover.querySelector<HTMLElement>("button, input, select, [tabindex]");
      first?.focus();
      return;
    }
    // Закрытие: фокус возвращается на шестерёнку, только если он был наш.
    const active = document.activeElement;
    // Фокус потерян вместе с удалённым поповером — значит вернуть его надо.
    const lost = !active || active === document.body;
    if (restoreFocusRef.current && (focusIsOurs(popoverRef.current, gearRef.current) || lost)) {
      gearRef.current?.focus();
    }
    restoreFocusRef.current = false;
  }, [settingsOpen]);

  // The facts of the session live in the inspector of the right panel, not here.

  const knownHosts = hosts.slice();
  if (current.hostId && !knownHosts.some((host) => host.hostId.toLowerCase() === current.hostId.toLowerCase())) {
    knownHosts.push({ hostId: current.hostId, label: current.hostId });
  }
  const effectiveHostId = custom ? customHostId.trim() : hostId;

  const apply = async () => {
    setPending(true);
    setOutcome(undefined);
    setError(undefined);
    const result = await applyWorkTarget({ id: session.id, harness: session.harness }, effectiveHostId, cwd);
    setPending(false);
    if (result.error || !result.receipt) {
      setError(result.error ?? "Сервер не вернул состояние рабочего места.");
      return;
    }
    const receipt = result.receipt;
    setOutcome(sessionTargetOutcome(receipt));
    if (receipt.state !== "updated") return;
    // Only an applied target becomes the current one; a refused target keeps the old place.
    setCurrent({ hostId: receipt.hostId, cwd: receipt.cwd });
    setHostId(receipt.hostId);
    setCwd(receipt.cwd);
    setCustom(false);
    setCustomHostId("");
    onApplied?.(receipt);
  };

  return <section className={`work-target ${expanded ? "work-target-open" : "work-target-closed"}`} aria-label="Рабочая машина">
    <div className="work-target-bar">
      <button type="button" className="work-target-caret-button" aria-expanded={expanded}
        aria-label={expanded ? "Свернуть рабочую машину" : "Развернуть рабочую машину"}
        title={expanded ? "Свернуть рабочую машину" : "Развернуть рабочую машину"}
        onClick={() => onExpandedChange?.(!expanded)}>
        <svg className="work-target-caret" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <path d="M9 5l7 7-7 7" />
        </svg>
      </button>
      <button type="button" className="work-target-summary" aria-expanded={expanded} onClick={() => onExpandedChange?.(!expanded)}
        title={expanded ? "Свернуть рабочую машину" : "Развернуть рабочую машину"}>
        <span className="work-target-label">Рабочая машина</span>
        <strong>{machineLabel(current.hostId, workTargetHostLabel(hosts, current.hostId))}</strong>
        <code title={current.cwd || "каталог не задан"}>{current.cwd || "каталог не задан"}</code>
      </button>
      <div className="work-target-bar-actions">
        <button type="button" className="icon-button work-target-settings" aria-label="Настройки" title="Настройки панели"
          aria-haspopup="true" ref={gearRef}
          aria-expanded={settingsOpen} onClick={() => {
            // Закрываем через шестерёнку — фокус возвращается на неё.
            restoreFocusRef.current = settingsOpen;
            setSettingsOpen((value) => !value);
          }}>
          <svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.6">
            <path d="M4 7h10M18 7h2M4 12h4M12 12h8M4 17h12M20 17h0" />
            <circle cx="16" cy="7" r="2" /><circle cx="10" cy="12" r="2" /><circle cx="18" cy="17" r="2" />
          </svg>
        </button>
      </div>
      {settingsOpen && settingsMenu && <div className="work-target-popover" role="group" aria-label="Настройки панели"
        ref={popoverRef}>{settingsMenu}</div>}
    </div>
    {expanded && <div className="work-target-details">
      <div className="work-target-current">
        <span className="eyebrow">РАБОЧАЯ МАШИНА</span>
        <strong>{machineLabel(current.hostId, workTargetHostLabel(hosts, current.hostId))}</strong>
        <code title={current.hostId}>{current.hostId || "машина не подтверждена"}</code>
        <small>Каталог: <code title={current.cwd}>{current.cwd || "не задан"}</code></small>
        <p className="work-target-hint">Рабочий каталог агента на этой машине. Папка проекта сессии — «Папка» в панели сессии; это другая величина.</p>
      </div>
      <div className="work-target-form">
        <label>Машина
          <select aria-label="Рабочая машина" value={custom ? CUSTOM_HOST : hostId} onChange={(event) => {
            const value = event.target.value;
            if (value === CUSTOM_HOST) { setCustom(true); return; }
            setCustom(false);
            setHostId(value);
          }}>
            {knownHosts.map((host) => <option key={host.hostId} value={host.hostId}>{host.label} · {host.hostId}</option>)}
            <option value={CUSTOM_HOST}>Другая машина…</option>
          </select>
        </label>
        {custom && <label>Машина (hostId)
          <input aria-label="Идентификатор рабочей машины" value={customHostId} placeholder="например, server-44"
            onChange={(event) => setCustomHostId(event.target.value)} />
        </label>}
        <label>Рабочий каталог агента
          <input aria-label="Рабочий каталог" value={cwd} onChange={(event) => setCwd(event.target.value)} />
        </label>
        <button type="button" className="quiet-button" disabled={pending} onClick={() => void apply()}>
          {pending ? "Применяем…" : "Применить"}
        </button>
      </div>
      {outcome && <p className={`work-target-result work-target-${outcome.tone}`} role="status">{outcome.message}</p>}
      {error && <p className="work-target-result work-target-error" role="alert">{error}</p>}
      {showConvert && session.harness === "codex" && <div className="work-target-convert">
        <span className="eyebrow">ПЕРЕВОД В OPENCODE</span>
        <p className="work-target-hint">{convertActionHint()}</p>
        <button type="button" className="quiet-button" disabled={converting} onClick={() => void convert()}>
          {converting ? "Переводим…" : "Перевести сессию в OpenCode"}
        </button>
        {convertResult && <p className="work-target-result" role="status">{convertResult}</p>}
      </div>}
    </div>}
  </section>;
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
  permissionModeLoading: boolean; permissionModeSaving: boolean; permissionModeRead?: ReadonlyPermissionModeRead;
  permissionModeChoice: string; permissionModeError?: string; permissionModeAttempts: readonly { status: "unknown" | "accepted" }[];
  refreshPermissionModeState: () => Promise<void>; setPermissionModeChoice: (mode: string) => void; applyPermissionMode: () => Promise<void>;
  sessionFacts?: SessionInspectFacts; selectedModel?: string; details: {session: HerderSession; messages: SessionMessageView[]} | null;
  remoteSelection?: MeshAddress; detailAttributes: DetailAttributes; detailsVerified: boolean; cachedDetails: boolean;
  visualizationUrl?: string; sending: boolean; runAction: (action: "resume" | "stop" | "recover") => Promise<void>; detailsError?: string;
};

export function SessionInspector({data}: {data: SessionInspectorData}) {
  const {activeKey, activeSession, sessionSettingsReturn, closeSessionInspector, sessionAutostart, sessionAutostartSaving, sessionAutostartError, inheritSessionAutostart, toggleSessionAutostart, autopilotSession, autopilotSessionSaving, autopilotSessionError, autopilotPolicyDraft, inheritAutopilotSession, toggleAutopilotSession, permissionModeLoading, permissionModeSaving, permissionModeRead, permissionModeChoice, permissionModeError, permissionModeAttempts, refreshPermissionModeState, setPermissionModeChoice, applyPermissionMode, sessionFacts, selectedModel, details, remoteSelection, detailAttributes, detailsVerified, cachedDetails, visualizationUrl, sending, runAction, detailsError} = data;
  return <aside className="inspector-pane" id="session-inspector" aria-labelledby="session-inspector-title"><div className="inspector-heading"><h2 id="session-inspector-title">Сводка сессии</h2><button className={sessionSettingsReturn ? "quiet-button" : "icon-button"} onClick={closeSessionInspector} aria-label={sessionSettingsReturn ? "Вернуться к общим настройкам" : "Закрыть сводку сессии"}>{sessionSettingsReturn ? "← К общим настройкам" : "×"}</button></div>{activeSession ? <><div className="inspector-overview"><div className="inspector-title">{cleanSessionTitle(activeSession.title) || activeSession.title || activeSession.id}</div><div className="inspector-status"><span className={`status-dot status-${statusClass(dotDisplayActivity(activeSession) ?? activeSession.status)}`} /><span className={`status-label status-${statusClass(dotDisplayActivity(activeSession) ?? activeSession.status)}`}>{activeSession.meta?.humanStopHeld === true ? "Явная остановка — автоматика приостановлена" : (dotDisplayLabel(activeSession) ?? statusLabel(activeSession.status))}</span></div><dl><dt>Агент</dt><dd>{activeSession.harness}</dd><dt>Папка</dt><dd title={activeSession.cwd}>{lastSegment(activeSession.cwd)}</dd>{activeSession.messageCount !== undefined && <><dt>Сообщения</dt><dd>{activeSession.messageCount}</dd></>}{activeSession.durationSec !== undefined && <><dt>Длительность</dt><dd>{formatDuration(activeSession.durationSec)}</dd></>}{hasModelSource(activeSession.model) && <><dt>Источник</dt><dd title={activeSession.model}>{modelSourceLabel(activeSession.model)}</dd></>}{metaNumber(activeSession, ["total_tokens", "totalTokens", "tokens"]) !== undefined && <><dt>Токены</dt><dd>{metaNumber(activeSession, ["total_tokens", "totalTokens", "tokens"])}</dd></>}<><dt>Траты</dt><dd>{typeof activeSession.costUsd === "number" ? `$${activeSession.costUsd.toFixed(4)}` : "среда не сообщает"}</dd></></dl></div>
      <details className="inspector-section"><summary>Управление и автопилот</summary><div className="inspector-section-body">{sessionAutostart && <div className="autopilot-control session-autostart-control"><div><span className="eyebrow">АВТОПРОДОЛЖЕНИЕ</span><strong>{sessionAutostart.enabled ? "Включено" : "Выключено"}</strong><small>{sessionAutostart.source === "session" ? "Отдельная настройка этой сессии. Переключатель применяется сразу только здесь." : sessionAutostart.source === "harness" ? `Сейчас наследуется общая настройка для ${activeSession.harness}. Нажатие создаст исключение только для этой сессии и применится сразу.` : sessionAutostart.source === "global" ? "Сейчас наследуется общий переключатель. Нажатие создаст исключение только для этой сессии и применится сразу." : "Используется значение по умолчанию. Нажатие создаст отдельную настройку только для этой сессии и применится сразу."}</small>{sessionAutostart.source === "session" && <button className="inherit-button" disabled={sessionAutostartSaving} onClick={() => void inheritSessionAutostart()}>Использовать общую настройку {activeSession.harness}</button>}</div><button className={`switch-control ${sessionAutostart.enabled ? "enabled" : ""}`} role="switch" aria-checked={sessionAutostart.enabled} aria-label="Автопродолжение для текущей сессии" disabled={sessionAutostartSaving} onClick={() => void toggleSessionAutostart()}><span /></button></div>}{sessionAutostartError && <small className="autopilot-error">{sessionAutostartError}</small>}{["opencode", "zcode"].includes(activeSession.harness) && <QuotaRecoveryControls session={{harness: activeSession.harness, id: activeSession.id, cwd: activeSession.cwd}} />}{autopilotSession && <div className="autopilot-control"><div><span className="eyebrow">АВТОПИЛОТ</span><strong>{autopilotSession.enabled ? "Включён" : "Выключен"}</strong><small>{autopilotSession.source === "session" ? "Отдельная настройка этой сессии. Переключатель применяется сразу только здесь." : autopilotSession.source === "policy" ? (autopilotPolicyDraft?.enabled && !autopilotPolicyDraft.harnesses.includes(activeSession.harness as AutopilotHarness) ? `${AUTOPILOT_HARNESS_LABELS[activeSession.harness as AutopilotHarness]} выключен в общих настройках сред. Нажатие включит автопилот только для этой сессии и применится сразу.` : "Сейчас наследуется общая настройка автопилота. Нажатие создаст исключение только для этой сессии и применится сразу.") : autopilotSession.source === "plugin-default" ? "Сейчас наследуется настройка среды. Нажатие создаст исключение только для этой сессии и применится сразу." : "По умолчанию выключен. Нажатие включит автопилот только для этой сессии и применится сразу."}</small>{autopilotSession.source === "session" && <button className="inherit-button" disabled={autopilotSessionSaving} onClick={() => void inheritAutopilotSession()}>Использовать общую настройку</button>}</div><button className={`switch-control ${autopilotSession.enabled ? "enabled" : ""}`} role="switch" aria-checked={autopilotSession.enabled} aria-label="Автопилот для текущей сессии" disabled={autopilotSessionSaving} onClick={() => void toggleAutopilotSession()}><span /></button></div>}{autopilotSessionError && <small className="autopilot-error">{autopilotSessionError}</small>}{!AUTOCONTINUE_HARNESSES.has(activeSession.harness) && <p className="settings-help">Автопродолжение после сбоя в этой среде пока недоступно. Можно продолжить сессию вручную.</p>}</div></details>
      <details className="inspector-section"><summary>Разрешения и диагностика</summary><div className="inspector-section-body"><section className="permission-mode-control" aria-label="Режим разрешений сессии"><div className="permission-mode-heading"><span className="eyebrow">РЕЖИМ РАЗРЕШЕНИЙ</span><button className="quiet-button" disabled={permissionModeLoading || permissionModeSaving} onClick={() => void refreshPermissionModeState()}>{permissionModeLoading ? "Читаю…" : "Обновить"}</button></div>{permissionModeLoading && !permissionModeRead ? <small>Читаю состояние выбранной сессии…</small> : permissionModeRead?.available && permissionModeRead.permissionState ? <><ReadonlyPermissionModeFacts state={permissionModeRead.permissionState}/>{permissionModeRead.permissionState.scope === "session" && permissionModeRead.permissionState.canSetMode && (permissionModeRead.permissionState.supportedModes?.length ?? 0) > 0 ? <div className="permission-mode-editor"><label>Выбрать режим<select aria-label="Режим разрешений сессии" value={permissionModeChoice} onChange={(event) => setPermissionModeChoice(event.target.value)} disabled={permissionModeSaving || permissionModeRead.permissionState.pendingRequests.length > 0}><option value="" disabled>Выберите режим</option>{permissionModeRead.permissionState.supportedModes!.map((mode) => <option key={mode} value={mode}>{mode}</option>)}</select></label><button className="quiet-button" disabled={permissionModeSaving || permissionModeLoading || permissionModeRead.permissionState.pendingRequests.length > 0 || !permissionModeRead.permissionState.currentMode || permissionModeChoice === permissionModeRead.permissionState.currentMode} onClick={() => void applyPermissionMode()}>{permissionModeSaving ? "Применяю…" : "Применить к этой сессии"}</button>{permissionModeRead.permissionState.pendingRequests.length > 0 && <small>Сначала обработайте ожидающие запросы разрешений.</small>}</div> : <small>{permissionModeRead.permissionState.scope !== "session" ? `Среда сообщает область «${permissionModeRead.permissionState.scope}»; менять общий режим из панели сессии нельзя.` : permissionModeRead.permissionState.canSetMode ? "Среда не сообщила доступные режимы для этой сессии." : "Нативное управление режимом для этой сессии недоступно."}</small>}</> : <small>{permissionModeRead?.reason || "Нативное состояние режима недоступно для этой среды."}</small>}{permissionModeError && <small className="permission-mode-error">{permissionModeError}</small>}{permissionModeAttempts.some((attempt) => attempt.status === "unknown") && <small>Есть попытка с неизвестным исходом. Её inputId сохранён; автоматического повтора не будет.</small>}</section>{activeSession?.harness === "minimax-code" && activeSession.hostId && <MinimaxExecPolicyPanel key={`${activeSession.hostId}/${activeSession.id}`} session={activeSession} />}<SessionInspectBlock facts={sessionFacts} pendingModel={selectedModel} /></div></details>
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
