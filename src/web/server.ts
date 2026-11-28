import { sessionMessagesResourceUri } from "../herder-resource-uris.js";
import { LOCAL_RECOVERY_WAIT_PATH, observeInstalledRecoveryWait } from "../process-wait-gate.js";
import { CANONICAL_RUNTIME_STATUS_PATH, CanonicalRuntimeStatusError, parseCanonicalRuntimeStatusRequest, type CanonicalRuntimeStatusSource } from "../canonical-runtime-status.js";
import {incidentSessionPolicy} from '../automation/incident-session-router.js';
import { recordProjectLifecycle, type IntegrationWake } from "../project-integration.js";
import { hostname as releaseAuthorityHost } from "node:os";
import { projectReleaseLeases, terminalReleaseAt } from "../project-release-lease.js";
import {startActiveFleetInventoryOwner} from '../active-session-fleet.js';
import {sessionQuickDetailsCache} from "./session-details-cache.js";
import { isLeafAllowedByOwnerRule } from "../model-launch-policy.js";
import {startActiveInventoryOwner} from "../active-session-inventory.js";
import {listActiveSessions} from "../mcp/active-session-tools.js";
import {readMinimaxThreadGoals} from "../adapters/minimax-code-thread-goals.js";
import {orderSessionListForPanel} from "../session-listing.js";
import type { BackgroundAutopilotStop } from "../autopilot/background-stop.js";
import type { AutopilotRunnerInput } from "../autopilot-runner.js";
import { projectSessionInventory } from "./session-inventory.js";
import { isRestrictedProjectPath } from "../web-ui/model-status.js";
import { SessionImageStore } from "../session-images.js";
import { validBrowserInputId } from "../adapters/canonical-browser-actions.js";
import { getDefaultMcpClientTokenStore } from "../mcp/client-token-store.js";
import { getDefaultMcpOAuthTokenStore, MCP_OAUTH_OWNER_SCOPE, type McpOAuthTokenStore } from "../mcp/oauth-token-store.js";
import { MCP_OAUTH_ISSUER, MCP_OAUTH_PRM_URL, MCP_OAUTH_RESOURCE } from "../mcp/oauth-constants.js";
import { homedir, hostname, userInfo } from "node:os";
import { UserMessageDelivery, type UserMessageRoute } from "../user-message-delivery.js";
import { MinimaxExecPolicyConflict, isMinimaxExecPolicyMode } from "../permission-control/minimax-exec-policy.js";
import { TRUSTED_MESH_MCP_CLIENT_ID, TRUSTED_MESH_MCP_SCOPE } from "../mesh/authenticated-ingress.js";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { execFile } from "node:child_process";
import { readFile, readdir } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { basename, dirname, extname, isAbsolute, join, normalize, resolve, sep } from "node:path";
import { promisify } from "node:util";
import type { HarnessType } from "session-convert";
import { LineageStore } from "../lineage-store.js";
import { SessionNotFoundError, SessionSupervisor } from "../session-supervisor.js";
import type { AgentSession, HarnessAdapter, SessionDetails } from "../types/index.js";
import { sessionShortId } from "../session-short-id.js";
import type { AgentHerderSessionConverter, ConvertSessionInput } from "../session-convert.js";
import { askHuman, HumanRequestLockUnavailableError, HumanRequestRegistry, resumeHumanRequestOnce } from "../human-request/index.js";
import { boundedHumanAnswer } from "../human-request/resume-admission.js";
import type { ProjectLaunchDispatcher } from "../automation/project-launch-dispatch.js";
import type { IntegratorFleetRuntime } from "../integrator-fleet-runtime.js";
import { NOTICEPLACE_HEALTH_AUTHORIZED, NOTICEPLACE_HEALTH_PURPOSE, hasNoticeplaceHealthBearer, qualifyNoticeplaceHealthModel, validateNoticeplaceHealthLaunch } from "../automation/noticeplace-health-launch.js";
import { buildSessionProgress } from "../health-progress.js";
import { buildIntegratorProgress } from "../integrator-progress.js";
import { deliverStaleRunningQuestion } from "../human-request/notice-question.js";
import { loadAskHumanProducer, type AskHumanProducer } from "../human-request/ask-human-producer.js";
import { hasPermissionReplyContextRef, parsePermissionReplyContextRef, readCanonicalNoticePermissionAnswer } from "../permission-control/notice-bridge.js";
import { hasNativeUserInputContextRef, parseNativeUserInputContextRef } from "../human-request/native-user-input-notice.js";
import { completeNativeUserInputNotice } from "../human-request/native-user-input-completion.js";
import { hasAsyncUserInputContextRef, parseAsyncUserInputContextRef } from "../human-request/async-user-input-notice.js";
import { completeAsyncUserInputNotice } from "../human-request/async-user-input-completion.js";
import { respondToNativePermission } from "../permission-control/reply.js";
import { sessionInspectFacts, type SessionInspectFacts } from "../session-visualization.js";
// РЕШЕНО 24.10.2026 слиянием (лист L19): его WIP добавил `reportStaleRunningSession` (устаревшая сессия -> ровно один вопрос оператору) и импорты `buildIntegratorProgress` / `deliverStaleRunningQuestion` / `loadAskHumanProducer` / `lifecycleEntryFor` — всё это сохранено автослиянием без конфликта; спорный хунк — только импорт нашего инспектора сессии `sessionInspectFacts` (L68), он нужен инспектору.
  // ORCHESTRATOR-CONFLICT: src/web/server.ts:27 — его три импорта (buildIntegratorProgress/deliverStaleRunningQuestion/loadAskHumanProducer) сохранены; добавлен наш sessionInspectFacts (инспектор сессии).
import { NoticeplaceHealthObserver } from "../automation/noticeplace-health-observer.js";
import { appendHealthRefusalAudit, healthRefusalAuditPath, type HealthReasonRefusal } from "../automation/health-reason-codes.js";
import { resolveLaunchHealthPlan } from "../automation/noticeplace-health-policy.js";
import { readArmedHealthCandidates, recoverNoticeplaceHealthObservation } from "../automation/noticeplace-health-recovery.js";
import { createMiniMaxQuotaPreflight } from "../automation/minimax-quota-preflight.js";
import { healthModelForHarness, normalizeHealthExecution } from "../health-remediation.js";
import { convertHermesExport } from "../hermes-conversion.js";
import { AgentResumeClient, type ResumeReceipt, type ResumeTransportRequest } from "../resume-transport.js";
import type { ResumeAfterBackend, ResumeAfterWait } from "../resume-after.js";
import type { CadenceSchedule, CadenceScheduler } from "../cadence-scheduler.js";
import { ChoiceRegistry, ChoiceRegistryLockUnavailableError, type PendingChoice } from "../autopilot/choice-registry.js";
import { AutopilotPolicyRevisionConflictError, AutopilotPolicyStore } from "../autopilot/policy-store.js";
import { parseNoticeIncident, readIncidentBinding, NoticeIncidentBindingError, isHealthPlanId, HEALTH_PLAN_IDS, type HealthPlanId } from "../autopilot/notice-incident.js";
import { noticeplaceAttemptOutcome } from '../automation/noticeplace-attempt-outcome.js';
import { resolveAutopilotStateDir } from "../autopilot/state-dir.js";
import { HarnessRuntimeSettingsError, HarnessRuntimeSettingsStore, harnessRuntimeView, type HarnessRuntimeView } from "../harness-runtime-settings.js";
import { AutopilotSessionStore, isAutopilotHarness, parseNoticeAttempt, readGoalSnapshot, type AutopilotHarness } from "../autopilot/session-store.js";
import { GoalStore } from "../autopilot/goal-store.js";
import type { CanonicalAutomationClient } from "../canonical-herder.js";
import { nativeAutopilotCommand } from "../autopilot/native-command.js";
import { parseChatCommand, type ChatCommandPipeline } from "../autopilot/chat-commands.js";
import { browserChatInventorySummary } from "../adapters/browser-chat-inventory-cache.js";
import { autopilotGoalApi, recordGoalHumanInput, stopGoalForSession } from "./autopilot-goal-api.js";
import { isMcpConnectionOwnerRequest as isPanelOwnerRequest } from "./fleet-wiring.js";
import { codexSelectorKey, createCodexSelectorFromStopSession, effectivePolicyAllowsTarget } from "../autopilot/policy.js";
import type { AutoCompactService, AutoCompactStore } from "../autocontinue/auto-compact.js";
import type { OperatorCohortEnrollmentTarget, OperatorContinuationEnrollmentTarget, SessionAutostartStore } from "../autopilot/unfinished-session-launcher.js";
import { AutomationLaunchPolicyStore, LaunchPolicyConflictError, MAX_MODEL_LENGTH, appendLaunchPolicyAudit, findProjectRoute, launchPolicyAuditRecord, validateAutomationLaunchPolicy } from "../automation-launch-policy.js";
import { bearerToken, sameSecret } from "../secret-compare.js";
import {
  ALL_SCOPES,
  AutomationDisarmStore,
  AUTOMATION_CANNOT_CHANGE_DISARM_REASON,
  automationDisarmEtag,
  buildAutomationDisarmStateSummary,
  buildAutomationDisarmSummary,
  humanWorkKeys,
  readFleetDisarmState,
  setAutomationDisarm,
  setAutomationDisarmRecord,
} from "../automation-disarm/index.js";
import { DirectFleetDisarmTransport } from "../automation-disarm/direct-transport.js";
import { AUTOMATION_CANNOT_CHANGE_PROHIBITIONS_REASON, HOOK_KINDS, HooksService, isHookKind, type HookKind } from "../hooks/index.js";
import {
  hooksReading,
  prohibitionsReading,
  quotaPolicyReading,
  readNetworkPauseReading,
  readSeparatedStateView,
  sessionStopReading,
  sessionStopUnknown,
} from "../hooks/state-separation-read.js";
import type { FleetDisarmNodeResult, FleetDisarmTransport } from "../automation-disarm/service.js";
import type { AutomationDisarmDocument } from "../automation-disarm/state.js";
import { renderSessionGraph } from "../session-visualization.js";
import { boundedCoordinationContext, coordinationNotes, type CoordinationConflict, type CoordinationNote } from "../coordination-notes.js";
import { sessionTargetRequest } from "../session-target.js";
import { lifecycleEntryFor, markLifecycleEvent, type SessionLifecycleEvent } from "../session-lifecycle.js";
import { getAgentActivityStatistics, withSessionPortfolioStatistics } from "../session-statistics.js";
import { createMcpHandler, type McpServer } from "@modelcontextprotocol/server";
import { createHash } from "node:crypto";
import { assertModelAllowedForDirectory, assertModelAllowedForProjectRoute } from "../project-model-gate.js";
import { toNodeHandler, type NodeMcpRequestHandler } from "@modelcontextprotocol/node";
import type { AdapterRegistry } from "../adapter-registry.js";
import {
  composeSessionTitle,
  mergeSessionLabel,
  readSessionLabel,
  writeSessionLabel,
  SESSION_LABEL_LIMITS,
} from "../session-labels.js";
import { completionStatus, refreshCodexTurn } from "../session-completion.js";
import { publishHealthRefusal, type HerderEventBus } from "../herder-events.js";
import type { HerderJobRegistry } from "../herder-jobs.js";
import { checkCodexQuota, loadCodexQuotaPolicy, saveCodexQuotaPolicy } from "../codex-quota-guard.js";
import { handleQuotaLensRequest } from "./quota-lens.js";
import { createSettingsApi } from "./settings-api.js";
import { SettingsStore } from "./settings-store.js";
import {
  CommonSettingsStateStore,
  DirectCommonSettingsTransport,
  hooksLeverFromStore,
  readCommonSettingsConfig,
  readOwnerDocument,
  restoreCommonSettingsLocalValues,
  type HooksProhibitionsStoreLike,
} from "../common-settings/index.js";
import { defaultFleetConfirmationPeers } from "./settings-fleet-confirmation.js";
import { getS21Ownership } from "../s21-resource-ownership.js";
import { getHumanStopStore } from "../human-stop-store.js";
import { deferredMessages, renderDeferredMessages } from "../deferred-messages.js";
import { agentHerderRag } from "../rag-search.js";
import {startSessionSearchBackground} from '../session-search-worker.js';
import { handleIntegratorSessionTranscript } from "../integrator-session-route.js";
import { COMPOSER_TRANSCRIPTION_PATH, ComposerTranscriptionError, readComposerAudioUpload, transcribeComposerAudio, type ComposerTranscriber } from "./composer-transcription.js";
import type {SessionQueueControlGateway} from "../session-queue-control-gateway.js";
import { handleMcpConnectionRequest } from "./mcp-connection-api.js";
import { handleMcpOAuthRequest } from "./mcp-oauth-api.js";

/** How many skipped sessions of one recovery are named in the operator's log. */
const MAX_LOGGED_SKIP_REASONS = 50;

export interface WebDependencies {
  projectIntegrationWake?: IntegrationWake;
  sessionImageStore?: SessionImageStore;
  adapters: Map<string, HarnessAdapter>;
  converter: Pick<AgentHerderSessionConverter, "convert"> & Partial<Pick<AgentHerderSessionConverter, "read">>;
  lineageStore?: LineageStore;
  humanRequests?: HumanRequestRegistry;
  adapterRegistry?: AdapterRegistry;
  mcpServerFactory?: (context?: { authInfo?: unknown }) => McpServer;
  mcpAuthToken?: string;
  /** Isolated OAuth storage seam for HTTP protocol tests; production uses the owner state directory. */
  mcpOAuthTokenStore?: McpOAuthTokenStore;
  allowOwnerLoopbackMcp?: boolean;
  /** Read-only proof from the process-owned canonical scheduler and wait gate. */
  canonicalRuntimeStatus?: CanonicalRuntimeStatusSource;
  canonicalClient?: CanonicalAutomationClient;
  herderEvents?: HerderEventBus;
  choiceRegistry?: ChoiceRegistry;
  choiceResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>;
  /** Canonical human-answer resume shared with the native MCP resolve surface. */
  humanResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>;
  /** Canonical Notice answer reader transport; injectable only for isolated tests. */
  noticeAnswerFetch?: typeof fetch;
  /** Ordered per-project harness routes with their durable attempt log. */
  projectLaunchDispatch?: ProjectLaunchDispatcher;
  choiceQuery?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>;
  /** Cancels the still-waiting resume_after wake bound to an answered HumanRequest. */
  humanRequestJoin?: (requestId: string, reason: string) => Promise<number>;
  autopilotPolicyStore?: AutopilotPolicyStore;
  autopilotSessionStore?: AutopilotSessionStore;
  /** Chat commands of the harness chats (/pilot): shared by the composer
   * path and the browser turn observer. */
  chatCommands?: ChatCommandPipeline;
  /** Observation clock override for isolated factory tests; production uses its normal interval. */
  noticeplaceHealthObservationIntervalMs?: number;
  sessionAutostartStore?: SessionAutostartStore;
  autoCompactService?: AutoCompactService;
  autoCompactStore?: AutoCompactStore;
  automationLaunchPolicyStore?: AutomationLaunchPolicyStore;
  /** The settings of the product: a test names its own store, the runtime keeps its own files. */
  settingsStore?: SettingsStore;
  /**
   * The store of the lever of the prohibitions of the hooks.
   *
   * The lever belongs to the hooks and is not rewritten here: the store is
   * passed as it is, and the common settings read it and write it through it.
   * A node without the lever has no common lever either.
   */
  hooksProhibitionsStore?: HooksProhibitionsStoreLike;
  backgroundAutopilotStop?: BackgroundAutopilotStop;
  autopilotSweepIntervalMs?: number;
  sessionVisualizer?: (details: SessionDetails) => Promise<string>;
  sessionObservationIntervalMs?: number;
  jobs?: HerderJobRegistry;
  /** Read/control the process-owned one-shot scheduled wakes. */
  resumeAfter?: ResumeAfterBackend;
  /** Read/control the process-owned repeating exact-session cadence. */
  cadence?: CadenceScheduler;
  /** Reuse the process-owned canonical delivery core across HTTP and MCP ingress. */
  userMessageDelivery?: UserMessageDelivery;
  /** Reuse the same native-owner queue control as MCP. */
  sessionQueueControl?: SessionQueueControlGateway;
  /** Reuse the process-owned supervisor when the daemon starts observation before HTTP. */
  supervisor?: SessionSupervisor;
  /** Resolve exact H34-bound native addresses before owner-HTTP session access. */
  integratorRuntime?: Pick<IntegratorFleetRuntime, "adapterForSession">;
  /** Build an ordinary supervisor facade over a request-owned adapter map. */
  scopedSupervisorFactory?: (adapters: Map<string, HarnessAdapter>) => SessionSupervisor;
  /** Disable local observer lifecycle when a process-owned supervisor already manages it. */
  sessionObservationManagedExternally?: boolean;
  /** The durable owner state of the automation lever; the runtime store by default. */
  automationDisarmStore?: AutomationDisarmStore;
  /** The port that carries one owner decision to the other fleet nodes. */
  automationDisarmTransport?: FleetDisarmTransport;
  /** Optional profile-scoped fleet API; its handler authenticates each request. */
  fleetHttpGuard?: (request: IncomingMessage, response: ServerResponse) => Promise<boolean>;
  fleetApiHandler?: (request: IncomingMessage, response: ServerResponse) => Promise<boolean>;
  /** Isolated route seam for contract tests; production uses the fixed Whisper consumer. */
  composerTranscriber?: ComposerTranscriber;
}

export type AutopilotSweepOutcome = {
  requestId?: string;
  status: "resumed" | "failed" | "human-required";
  reason?: string;
};

type ScheduledTaskKind = "cadence" | "resume-after";
type ScheduledTaskAction = "pause" | "disable" | "cancel";
type ScheduledTaskView = {
  id: string;
  kind: ScheduledTaskKind;
  state: string;
  harness: string;
  sessionId: string;
  sessionTitle: string | null;
  project: string | null;
  requestId: string | null;
  message: string;
  createdAt: string | null;
  dueAt: string | null;
  lastWakeAt: string | null;
  sequence: number | null;
  reason: string | null;
  overdue: boolean;
  actions: ScheduledTaskAction[];
};

function scheduledTaskMessage(message: string): string {
  const compact = message.replace(/\s+/gu, " ").trim();
  return compact.length > 240 ? compact.slice(0, 237) + "…" : compact;
}

async function scheduledTaskView(
  kind: ScheduledTaskKind,
  row: CadenceSchedule | ResumeAfterWait,
  supervisor: SessionSupervisor,
): Promise<ScheduledTaskView> {
  const cadenceRow = kind === "cadence" ? row as CadenceSchedule : undefined;
  const resumeRow = kind === "resume-after" ? row as ResumeAfterWait : undefined;
  // Cadence rows created before the harness field was introduced are Codex
  // rows. Do not fall through to the resume-after owner when projecting one
  // of those legacy cadence records: that hides the whole source behind an
  // unrelated undefined-owner error.
  const harness = kind === "cadence" ? (cadenceRow?.harness || "codex") : resumeRow!.owner.harness;
  const sessionId = cadenceRow?.sessionId ?? resumeRow!.owner.sessionId;
  const session = await supervisor.getSession(harness, sessionId).catch(() => null);
  const dueAt = cadenceRow?.nextAt ?? resumeRow?.scheduledAt ?? null;
  const active = kind === "cadence"
    ? !["paused", "complete"].includes(row.state)
    : !["resumed", "cancelled", "delivery_failed", "delivery_blocked"].includes(row.state);
  const overdue = active && Boolean(dueAt && Number.isFinite(Date.parse(dueAt)) && Date.parse(dueAt) <= Date.now());
  const actions: ScheduledTaskAction[] = kind === "cadence"
    ? active ? ["pause", "disable"] : []
    : active ? ["cancel"] : [];
  return {
    id: row.id,
    kind,
    state: row.state,
    harness,
    sessionId,
    sessionTitle: session?.title ?? null,
    project: session?.cwd ?? null,
    requestId: cadenceRow?.requestId ?? resumeRow?.canonical?.requestKey ?? null,
    message: scheduledTaskMessage(row.message),
    createdAt: cadenceRow?.activatedAt ?? resumeRow?.createdAt ?? null,
    dueAt,
    lastWakeAt: cadenceRow?.lastWakeAt ?? null,
    sequence: cadenceRow?.sequence ?? null,
    reason: row.reason ?? null,
    overdue,
    actions,
  };
}

async function readScheduledTaskViews(
  cadence: CadenceScheduler | undefined,
  resumeAfter: ResumeAfterBackend | undefined,
  supervisor: SessionSupervisor,
): Promise<{ tasks: ScheduledTaskView[]; errors: Array<{ source: ScheduledTaskKind; error: string }> }> {
  const tasks: ScheduledTaskView[] = [];
  const errors: Array<{ source: ScheduledTaskKind; error: string }> = [];
  if (cadence) {
    try {
      for (const row of await cadence.list()) tasks.push(await scheduledTaskView("cadence", row, supervisor));
    } catch (error) {
      errors.push({ source: "cadence", error: error instanceof Error ? error.message : String(error) });
    }
  }
  if (resumeAfter) {
    try {
      for (const row of await resumeAfter.list()) tasks.push(await scheduledTaskView("resume-after", row, supervisor));
    } catch (error) {
      errors.push({ source: "resume-after", error: error instanceof Error ? error.message : String(error) });
    }
  }
  tasks.sort((left, right) => {
    const leftAt = Date.parse(left.dueAt ?? left.createdAt ?? "") || Number.MAX_SAFE_INTEGER;
    const rightAt = Date.parse(right.dueAt ?? right.createdAt ?? "") || Number.MAX_SAFE_INTEGER;
    return leftAt - rightAt || left.id.localeCompare(right.id);
  });
  return { tasks, errors };
}

/**
 * The selected health plan of a launch, remembered between the launch call
 * and the arming call of the same session.
 *
 * The center states the plan in the launch message and the arming call carries
 * only the incident id, so the plan of a launch has to outlive the process
 * that stated it: it is written into the durable session state.
 */
type LaunchHealthPlans = {
  /** Remember the plan of one launch. */
  remember: (harness: string, sessionId: string, planId: HealthPlanId) => Promise<void>;
  /** The plan of one launch, when it is known. */
  recall: (harness: string, sessionId: string) => Promise<HealthPlanId | undefined>;
};

/** Build the immutable Agent Resume request from the saved timeout choice. */
export function buildChoiceResumeRequest(choice: Pick<PendingChoice, "harness" | "sessionId" | "cwd" | "nextGoal" | "requestId" | "idempotencyKey" | "resultRef">): ResumeTransportRequest {
  if (!choice.nextGoal || !choice.idempotencyKey) throw new Error("choice has no saved resume goal or idempotency key");
  const harness = choice.harness ?? "codex";
  if (harness === "hermes") throw new Error("Hermes choices are delivered by the Hermes plugin");
  const selector = createCodexSelectorFromStopSession({ sessionId: choice.sessionId, cwd: choice.cwd });
  return {
    target: { agent: harness, session_id: selector.sessionId, cwd: selector.cwd },
    goal: choice.nextGoal,
    prompt: choice.nextGoal,
    result_ref: choice.resultRef || `agent-herder://autopilot/choice/${choice.requestId}`,
    idempotency_key: choice.idempotencyKey,
  };
}

/** Backwards-compatible name retained for timeout callers and tests. */
export const buildTimeoutResumeRequest = buildChoiceResumeRequest;

/** Acknowledge Hermes locally; its plugin observes the durable resumed record and injects the goal. */
function localHookTimeoutReceipt(choice: PendingChoice): ResumeReceipt {
  if (!choice.idempotencyKey) throw new Error("local hook timeout has no saved idempotency key");
  const agent = choice.harness === "zcode" ? "zcode" : "hermes";
  if (agent === "zcode") {
    return {
      status: "accepted",
      target: { agent: "zcode", session_id: choice.sessionId, cwd: choice.cwd },
      result_ref: choice.resultRef,
      idempotency_key: choice.idempotencyKey,
      receipt_ref: `agent-herder://zcode/choice/${choice.requestId}`,
    };
  }
  return {
    status: "accepted",
    target: { agent: "hermes", locator: { schema: "hermes.locator.v2", session_key: choice.sessionId, platform: "local", chat_id: choice.sessionId, chat_type: "dm" } },
    result_ref: choice.resultRef,
    idempotency_key: choice.idempotencyKey,
    receipt_ref: `agent-herder://hermes/choice/${choice.requestId}`,
  };
}

/** Deterministic native input identity for one bound resume attempt. */
function resumeInputId(request: ResumeTransportRequest): string {
  const key = request.idempotency_key ?? request.result_ref;
  return `herder-resume-${createHash("sha256").update(key).digest("hex").slice(0, 32)}`;
}

/**
 * Read-only admission lookup for an already delivered bound answer.
 *
 * Delivery happens through the process-owned native writer, so the duplicate
 * path must reconcile against that same native state, never against an
 * external ledger that never saw the delivery.
 */
export async function nativeResumeReceiptQuery(
  request: ResumeTransportRequest,
  adapters: Map<string, HarnessAdapter>,
): Promise<ResumeReceipt> {
  const target = request.target;
  if (target.agent === "hermes" || !target.session_id) return ambiguousNativeReceipt(request, "no_native_admission_query");
  const adapter = adapters.get(target.agent);
  if (!adapter?.getMessageAdmission) return ambiguousNativeReceipt(request, "no_native_admission_query");
  let native: Awaited<ReturnType<NonNullable<HarnessAdapter["getMessageAdmission"]>>>;
  try {
    native = await adapter.getMessageAdmission(target.session_id, resumeInputId(request), target.cwd);
  } catch (error) {
    return ambiguousNativeReceipt(request, error instanceof Error ? error.message : String(error));
  }
  if (native.state !== "admitted") {
    return ambiguousNativeReceipt(request, native.error ?? `native_admission_${native.state}`);
  }
  return {
    status: "accepted",
    target: request.target,
    result_ref: request.result_ref,
    receipt_ref: `agent-herder://${target.agent}/${target.session_id}/${request.idempotency_key ?? request.result_ref}`,
    ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
  };
}

/**
 * Read back the receipt of an already delivered bound answer.
 *
 * The lookup follows the delivery route: Codex and ZCode are delivered by the
 * process-owned native writer, so their admission is read from native state; the
 * remaining harnesses are delivered by Agent Resume, so only they consult that
 * external ledger.
 */
export async function boundResumeReceiptQuery(
  request: ResumeTransportRequest,
  adapters: Map<string, HarnessAdapter>,
): Promise<ResumeReceipt> {
  if (request.target.agent === "codex" || request.target.agent === "zcode") {
    return nativeResumeReceiptQuery(request, adapters);
  }
  return new AgentResumeClient().queryReceipt(request);
}

function ambiguousNativeReceipt(request: ResumeTransportRequest, reason: string): ResumeReceipt {
  return {
    status: "ambiguous",
    target: request.target,
    result_ref: request.result_ref,
    reason,
    ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
  };
}

/** Route Codex and ZCode through Herder's process-owned native writers so an
 * accepted human-gate delivery also arms durable Autocontinue tracking. */
export async function resumeSelectedTarget(
  request: ResumeTransportRequest,
  supervisor: SessionSupervisor,
  origin: "human" | "automation" = "automation",
  /** A replayed stored answer, not a live human action in this call. */
  answerReplay = false,
  automationPurpose?: "autopilot",
): Promise<ResumeReceipt> {
  if (request.target.agent !== "codex" && request.target.agent !== "zcode"
    && request.target.agent !== "chatgpt" && request.target.agent !== "zai") return new AgentResumeClient().resume(request);
  const harness = request.target.agent;
  const prompt = request.prompt ?? request.goal ?? `Human Request resolved: ${request.result_ref}`;
  // A replayed stored answer carries its own admission instant. Without one
  // there is no evidence that the human acted before the current stop, so a
  // held session keeps its hold instead of being released by a late retry.
  if (answerReplay && origin === "human" && request.human_requested_at === undefined
    && await supervisor.isAutomationHeld(harness, request.target.session_id)) {
    return {
      status: "failed",
      target: request.target,
      result_ref: request.result_ref,
      reason: "human stop is held and this answer has no verifiable admission time",
      ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
    };
  }
  try {
    const current = await supervisor.getSession(harness, request.target.session_id, harness === "zcode" ? request.target.cwd : undefined);
    if (!liveAutopilotTargetMatchesChoice({ harness, sessionId: request.target.session_id, cwd: request.target.cwd }, current)) {
      return {
        status: "failed",
        target: request.target,
        result_ref: request.result_ref,
        reason: `${harness} target no longer matches the saved native session and working directory`,
        ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
      };
    }
    const result = await supervisor.sendMessage(
      harness,
      request.target.session_id,
      {
        message: prompt,
        // Both native writers acknowledge admission before the LLM finishes.
        // Codex must steer a verified active turn rather than start a writer.
        queue: true,
        ...(harness === "codex" && current?.status === "running" ? { steer: true } : {}),
        origin,
        ...(origin === "automation" && automationPurpose ? { automationPurpose } : {}),
        // The stable key reaches the deduplicating ingress, so a crash or lease
        // takeover cannot deliver the same answer to the native session twice.
        ...(request.idempotency_key ? { inputId: resumeInputId(request) } : {}),
        ...(origin === "human" && request.human_requested_at !== undefined
          ? { humanRequestedAt: request.human_requested_at }
          : {}),
      },
      harness === "zcode" ? request.target.cwd : undefined,
    );
    if (!result.ok) {
      return {
        status: "failed",
        target: request.target,
        result_ref: request.result_ref,
        reason: result.error || `${harness} native resume failed`,
        ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
      };
    }
    return {
      status: "accepted",
      target: request.target,
      result_ref: request.result_ref,
      receipt_ref: `agent-herder://${harness}/${request.target.session_id}/${request.idempotency_key ?? request.result_ref}`,
      ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
    };
  } catch (error) {
    return {
      status: "failed",
      target: request.target,
      result_ref: request.result_ref,
      reason: error instanceof Error ? error.message : String(error),
      ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
    };
  }
}

/** Require an exact existing native session before a question is bound to it. */
async function verifiedQuestionTarget(
  body: Record<string, unknown>,
  adapters: Map<string, HarnessAdapter>,
): Promise<{ agent: string; sessionId: string; cwd: string }> {
  const harness = typeof body.harness === "string" ? body.harness : typeof body.agent === "string" ? body.agent : "";
  const sessionId = typeof body.session_id === "string" ? body.session_id : typeof body.sessionId === "string" ? body.sessionId : "";
  if (!harness || !sessionId) throw new Error("harness and session_id are required");
  const adapter = adapters.get(harness);
  if (!adapter) throw new Error(`harness '${harness}' is not available`);
  const cwd = typeof body.cwd === "string" ? body.cwd : undefined;
  const session = await adapter.getSession(sessionId).catch(() => null);
  const live = cwd ? (await adapter.listSessions({ cwd: resolve(cwd) }).catch(() => [])).find((candidate) => candidate.id === sessionId) ?? null : session;
  if (!live || live.harness !== harness || live.id !== sessionId) {
    throw new Error(`session '${harness}:${sessionId}' not found`);
  }
  if (cwd && normalize(live.cwd) !== normalize(cwd)) {
    throw new Error(`session '${harness}:${sessionId}' is not in '${cwd}'`);
  }
  return { agent: harness, sessionId, cwd: live.cwd };
}

async function completeManualChoiceResume(
  response: ServerResponse,
  choiceRegistry: ChoiceRegistry,
  pending: PendingChoice,
  receipt: ResumeReceipt,
  recovered: boolean,
): Promise<void> {
  const expectedKey = pending.idempotencyKey;
  if (
    !pending.choiceId ||
    !expectedKey ||
    receipt.idempotency_key !== expectedKey ||
    receipt.result_ref !== pending.resultRef
  ) {
    return sendJson(response, 502, {
      request_id: pending.requestId,
      status: pending.status,
      choice_id: pending.choiceId,
      session_id: pending.sessionId,
      resumed: false,
      error: "Agent Resume receipt does not match the saved choice",
    });
  }
  const stored = {
    status: receipt.status,
    resultRef: receipt.result_ref,
    idempotencyKey: receipt.idempotency_key,
    ...(("receipt_ref" in receipt && receipt.receipt_ref) ? { receiptRef: receipt.receipt_ref } : {}),
    ...(("reason" in receipt && receipt.reason) ? { reason: receipt.reason } : {}),
  } as PendingChoice["resumeReceipt"];
  await choiceRegistry.persistManualResumeReceipt(pending.requestId, pending.choiceId, stored);
  if (receipt.status !== "accepted") {
    return sendJson(response, 502, {
      request_id: pending.requestId,
      status: pending.status,
      choice_id: pending.choiceId,
      session_id: pending.sessionId,
      resumed: false,
      error: receipt.reason,
    });
  }
  const resumed = await choiceRegistry.markResumed(pending.requestId, pending.choiceId);
  const transport = "receipt_ref" in receipt && receipt.receipt_ref?.startsWith("agent-herder://codex/")
    ? "codex-app-server"
    : "agent-resume";
  return sendJson(response, 202, {
    request_id: resumed.requestId,
    status: resumed.status,
    choice_id: resumed.choiceId,
    session_id: resumed.sessionId,
    resumed: true,
    ...(recovered ? { recovered: true } : {}),
    transport,
  });
}

const autopilotSweepLocks = new Map<string, Promise<void>>();

/** Sweep durable timeout choices and resume only a still-authorized Codex target once. */
export async function sweepAutopilotChoices(input: {
  choiceRegistry: ChoiceRegistry;
  policyStore: AutopilotPolicyStore;
  sessionStore?: AutopilotSessionStore;
  now?: Date;
  targetAvailable?: (choice: PendingChoice) => Promise<boolean>;
  validateSavedTarget?: (choice: PendingChoice) => Promise<boolean>;
  resume: (choice: PendingChoice) => Promise<ResumeReceipt>;
  query?: (choice: PendingChoice) => Promise<ResumeReceipt>;
}): Promise<AutopilotSweepOutcome[]> {
  const key = input.choiceRegistry.coordinationKey;
  const previous = autopilotSweepLocks.get(key) ?? Promise.resolve();
  let release!: () => void;
  const current = new Promise<void>((resolve) => { release = resolve; });
  autopilotSweepLocks.set(key, current);
  await previous;
  try {
    return await sweepAutopilotChoicesUnlocked(input);
  } finally {
    release();
    if (autopilotSweepLocks.get(key) === current) autopilotSweepLocks.delete(key);
  }
}

/** Execute one timeout sweep after the per-registry overlap fence has been acquired. */
async function sweepAutopilotChoicesUnlocked(input: {
  choiceRegistry: ChoiceRegistry;
  policyStore: AutopilotPolicyStore;
  sessionStore?: AutopilotSessionStore;
  now?: Date;
  targetAvailable?: (choice: PendingChoice) => Promise<boolean>;
  validateSavedTarget?: (choice: PendingChoice) => Promise<boolean>;
  resume: (choice: PendingChoice) => Promise<ResumeReceipt>;
  query?: (choice: PendingChoice) => Promise<ResumeReceipt>;
}): Promise<AutopilotSweepOutcome[]> {
  const now = input.now ?? new Date();
  let claimed: PendingChoice[];
  try {
    claimed = await input.choiceRegistry.claimExpired(now);
  } catch (error) {
    if (error instanceof ChoiceRegistryLockUnavailableError) {
      return [{ status: "human-required", reason: error.message }];
    }
    throw error;
  }

  const outcomes: AutopilotSweepOutcome[] = [];
  const freshClaims = new Set(claimed.filter((choice) => choice.status === "claimed" && choice.claimToken).map((choice) => choice.requestId));
  let inFlight: PendingChoice[];
  try {
    inFlight = await input.choiceRegistry.listInFlightTimeoutClaims();
  } catch (error) {
    if (error instanceof ChoiceRegistryLockUnavailableError) {
      return claimed.length > 0
        ? claimed.map((choice) => ({
            requestId: choice.requestId,
            status: "human-required" as const,
            reason: choice.status === "claimed" && choice.claimToken ? error.message : choice.failureReason ?? error.message,
          }))
        : [{ status: "human-required", reason: error.message }];
    }
    throw error;
  }
  const recoveryClaims = inFlight.filter((choice) => !freshClaims.has(choice.requestId));
  for (const choice of [...claimed, ...recoveryClaims]) {
    const isRecovery = !freshClaims.has(choice.requestId);
    if ((!isRecovery && choice.status !== "claimed") || !choice.claimToken) {
      outcomes.push({
        requestId: choice.requestId,
        status: "human-required",
        reason: choice.failureReason ?? "Timeout claim cannot be dispatched safely",
      });
      continue;
    }
    const humanRequired = async (reason: string): Promise<void> => {
      try {
        await input.choiceRegistry.markHumanRequired(choice.requestId, choice.claimToken!, reason);
      } catch (error) {
        if (!(error instanceof ChoiceRegistryLockUnavailableError)) throw error;
      }
      outcomes.push({ requestId: choice.requestId, status: "human-required", reason });
    };

    const completeReceipt = async (receipt: ResumeReceipt): Promise<boolean> => {
      const expectedKey = choice.idempotencyKey;
      const expectedRef = choice.resultRef || `agent-herder://autopilot/choice/${choice.requestId}`;
      if (!expectedKey || receipt.idempotency_key !== expectedKey || receipt.result_ref !== expectedRef) {
        await humanRequired("Agent Resume receipt does not match the saved timeout request");
        return false;
      }
      const stored = {
        status: receipt.status,
        resultRef: receipt.result_ref,
        idempotencyKey: receipt.idempotency_key,
        ...(("receipt_ref" in receipt && receipt.receipt_ref) ? { receiptRef: receipt.receipt_ref } : {}),
        ...(("reason" in receipt && receipt.reason) ? { reason: receipt.reason } : {}),
      } as PendingChoice["resumeReceipt"];
      try {
        await input.choiceRegistry.persistResumeReceipt(choice.requestId, choice.claimToken!, stored);
        if (receipt.status === "accepted") {
          await input.choiceRegistry.markResumed(choice.requestId, choice.claimToken!);
          outcomes.push({ requestId: choice.requestId, status: "resumed" });
          return true;
        }
        if (receipt.status === "failed" || receipt.status === "rejected") {
          await input.choiceRegistry.markFailed(choice.requestId, choice.claimToken!, receipt.reason);
          outcomes.push({ requestId: choice.requestId, status: "failed", reason: receipt.reason });
          return false;
        }
        await humanRequired(`Agent Resume returned ${receipt.status}: ${receipt.reason}`);
        return false;
      } catch (error) {
        if (error instanceof ChoiceRegistryLockUnavailableError) {
          await humanRequired(error.message);
          return false;
        }
        throw error;
      }
    };

    if (isRecovery) {
      if (!input.query) {
        await humanRequired("Timeout recovery requires a durable Agent Resume receipt query");
        continue;
      }
      try {
        const receipt = await input.query(choice);
        if (choice.status === "claimed") {
          const dispatching = await input.choiceRegistry.markDispatching(choice.requestId, choice.claimToken!, now);
          if (!dispatching) {
            await humanRequired("Timeout recovery claim is no longer dispatchable");
            continue;
          }
        }
        await completeReceipt(receipt);
      } catch (error) {
        await humanRequired(`Timeout receipt query failed: ${(error as Error).message}`);
      }
      continue;
    }

    try {
      if (input.targetAvailable && !(await input.targetAvailable(choice))) {
        await humanRequired("Codex session is no longer available for timeout continuation");
        continue;
      }
    } catch (error) {
      await humanRequired(`Timeout target revalidation failed: ${(error as Error).message}`);
      continue;
    }

    let preparation: { kind: "dispatching"; choice: PendingChoice } | { kind: "human-required"; reason: string };
    try {
      preparation = await input.policyStore.withMutationFence(async () => {
        const effective = await input.policyStore.readEffective();
        const sessionOverride = await input.sessionStore?.get(choice.harness ?? "codex", choice.sessionId);
        const targetEnabled = effective.policy.enabled && (sessionOverride?.enabled ?? effectivePolicyAllowsTarget(effective, {
          harness: choice.harness ?? "codex",
          sessionId: choice.sessionId,
          cwd: choice.cwd,
        }));
        if (effective.source !== "persisted" || effective.revision !== choice.policyRevision ||
          effective.policy.timeout.mode !== "auto_continue" || !targetEnabled) {
          return { kind: "human-required", reason: "Autopilot policy or selector changed before timeout dispatch" };
        }
        if (!hasSavedTimeoutTarget(choice) || input.validateSavedTarget && !(await input.validateSavedTarget(choice))) {
          return { kind: "human-required", reason: "Saved timeout target is no longer valid" };
        }
        const dispatching = await input.choiceRegistry.markDispatching(
          choice.requestId,
          choice.claimToken!,
          now,
          effective.policy.maxContinuationsPerSession,
        );
        if (dispatching && !hasSavedTimeoutTarget(dispatching)) {
          return { kind: "human-required", reason: "Saved timeout target is no longer valid" };
        }
        return dispatching
          ? { kind: "dispatching", choice: dispatching }
          : { kind: "human-required", reason: "Timeout claim could not be dispatched safely" };
      });
    } catch (error) {
      if (error instanceof ChoiceRegistryLockUnavailableError) {
        await humanRequired(error.message);
        continue;
      }
      await humanRequired(`Timeout dispatch revalidation failed: ${(error as Error).message}`);
      continue;
    }
    if (preparation.kind === "human-required") {
      await humanRequired(preparation.reason);
      continue;
    }
    const dispatching = preparation.choice;

    let result: ResumeReceipt;
    try {
      result = await input.resume(dispatching);
    } catch (error) {
      await humanRequired(`Agent Resume invocation failed: ${(error as Error).message}`);
      continue;
    }
    await completeReceipt(result);
  }
  return outcomes;
}

/** Verify that dispatch still uses exactly the immutable timeout candidate saved with the choice. */
function hasSavedTimeoutTarget(choice: PendingChoice): boolean {
  if (!choice.timeoutChoiceId || choice.choiceId !== choice.timeoutChoiceId || !choice.nextGoal) return false;
  const saved = choice.choices.find((candidate) => candidate.choiceId === choice.timeoutChoiceId);
  return Boolean(saved && saved.nextGoal === choice.nextGoal);
}

/** Require the live Codex identity to remain in the same canonical project scope as its timeout choice. */
export function liveCodexTargetMatchesChoice(
  choice: Pick<PendingChoice, "sessionId" | "cwd">,
  session: AgentSession | null,
): boolean {
  if (!session || session.harness !== "codex" || session.id !== choice.sessionId) return false;
  try {
    return codexSelectorKey(createCodexSelectorFromStopSession({
      sessionId: choice.sessionId,
      cwd: choice.cwd,
    })) === codexSelectorKey(createCodexSelectorFromStopSession({
      sessionId: session.id,
      cwd: session.cwd,
    }));
  } catch {
    return false;
  }
}

/** Require the live session to match the timeout's actual harness, id and canonical CWD. */
export function liveAutopilotTargetMatchesChoice(
  choice: Pick<PendingChoice, "harness" | "sessionId" | "cwd">,
  session: AgentSession | null,
): boolean {
  const harness = choice.harness ?? "codex";
  if (!session || session.harness !== harness || session.id !== choice.sessionId) return false;
  if (harness === "codex") return liveCodexTargetMatchesChoice(choice, session);
  try {
    return normalize(session.cwd) === normalize(choice.cwd);
  } catch {
    return false;
  }
}

const htmlPath = join(dirname(fileURLToPath(import.meta.url)), "index.html");
const webRoot = dirname(htmlPath);

/**
 * The model catalog of a harness, refreshed when the cache is stale.
 *
 * A stale cache is not a refusal: the background refresh is awaited and the
 * catalog is read again, so only a model that is missing from the fresh
 * catalog is refused.
 */
async function freshModelCatalog(supervisor: SessionSupervisor, harness: string, timeoutMs = 5_000): Promise<{ models: string[]; stale: boolean }> {
  let catalog = await supervisor.getModels(harness);
  if (!catalog.stale) return catalog;
  const deadline = Date.now() + timeoutMs;
  while (catalog.stale && Date.now() < deadline) {
    await new Promise((resolve) => { setTimeout(resolve, 100).unref?.(); });
    catalog = await supervisor.getModels(harness);
  }
  return catalog;
}

let healthQuotaPreflight: ReturnType<typeof createMiniMaxQuotaPreflight> | undefined;

/** The MiniMax route quota check of one health launch. */
function noticeplaceHealthQuotaPreflight(): ReturnType<typeof createMiniMaxQuotaPreflight> {
  healthQuotaPreflight ??= createMiniMaxQuotaPreflight({ token: process.env.MINIMAX_API_KEY });
  return healthQuotaPreflight;
}

/** Compare two secrets without leaking their length or prefix through time. */
/**
 * The owner lever moves only for a caller that proves it holds the owner
 * secret. The token is configured per node, and a node without it fails
 * closed rather than moving the lever on the word of an unauthenticated
 * caller.
 */
function configuredDisarmToken(): string | undefined {
  return process.env.AGENT_HERDER_DISARM_TOKEN?.trim() || undefined;
}

/**
 * The revision of the live launch policy at this moment.
 *
 * The revision travels with every owner decision, so the audit trail of the
 * lever says which launch policy was in force when the owner decided. The
 * policy is the sibling of the lever state, so it is read from there when the
 * runtime does not hold a configured store.
 */
async function currentLaunchPolicyRevision(
  store: AutomationLaunchPolicyStore | undefined,
  disarmStore: AutomationDisarmStore,
): Promise<string | undefined> {
  try {
    const policyStore = store ?? new AutomationLaunchPolicyStore(
      join(dirname(disarmStore.path), "automation-launch-policy.json"),
    );
    const document = await policyStore.readDocument();
    return document.etag;
  } catch {
    return undefined;
  }
}

/**
 * The window of the list of the sessions.
 *
 * The window is asked for by the panel: the whole list of the mesh is
 * megabytes of JSON, and a browser cannot parse it on the first paint. The
 * window is bounded, so a request cannot ask for the whole list by accident,
 * and a request without a window keeps the whole list as before.
 */
const MAX_SESSION_LIST_WINDOW = 500;

/**
 * The window of the list that a caller receives when it names none.
 *
 * The server bounds the answer of the list, not only the panel: an old
 * panel, a tool of the mesh or a proxy that asks for the whole list used to
 * receive megabytes of the history and to fill the route of the panel with
 * them. The screens of the panel then waited for the history of another
 * screen. The answer stays a window, and the counter of the whole list
 * travels with it, so a caller that counts the sessions of the mesh still
 * counts them all.
 */
const DEFAULT_SESSION_LIST_WINDOW = 100;

/**
 * The budget of the answer of the list, in bytes.
 *
 * The size of a session is not uniform: a session with a long history is
 * much heavier than a fresh one. The window is bounded by the bytes as well
 * as by the count, so the answer of the panel stays inside the budget
 * whatever the data of the node looks like.
 */
const SESSION_LIST_BYTE_BUDGET = 300 * 1024;

function sessionListLimit(raw: string | null): number | undefined {
  if (raw === null || raw.trim() === "") return undefined;
  const value = Number(raw);
  if (!Number.isFinite(value) || value <= 0) return undefined;
  return Math.min(Math.floor(value), MAX_SESSION_LIST_WINDOW);
}

/**
 * The window of the list that the panel receives.
 *
 * The window is at most the asked count of sessions and at most the byte
 * budget: a session that does not fit ends the window, and the rest of the
 * list is loaded by the next request.
 */
function sessionListWindow<T>(sessions: T[], limit: number): T[] {
  const visible: T[] = [];
  let bytes = 0;
  for (const session of sessions) {
    if (visible.length >= limit) break;
    const size = Buffer.byteLength(JSON.stringify(session) ?? "");
    if (visible.length > 0 && bytes + size > SESSION_LIST_BYTE_BUDGET) break;
    visible.push(session);
    bytes += size;
  }
  return visible;
}

/** How a native session is reached: ordinary, project-scoped or refused. */
type SessionRoute =
  | { kind: "ordinary"; adapters: Map<string, HarnessAdapter> }
  | { kind: "deny"; reason: string }
  | { kind: "scoped"; adapter: HarnessAdapter; adapters: Map<string, HarnessAdapter>; supervisor?: SessionSupervisor };

/**
 * The one project-scope guard of a native session read.
 *
 * Every reader of a native session passes this guard, including the detached
 * health observer: a revoked or rotated project binding must stop the read
 * exactly as it stops an HTTP route.
 */
async function resolveSessionRouteFor(
  integratorRuntime: Pick<IntegratorFleetRuntime, "adapterForSession"> | undefined,
  adapters: Map<string, HarnessAdapter>,
  scopedSupervisorFactory: ((adapters: Map<string, HarnessAdapter>) => SessionSupervisor) | undefined,
  harness: string,
  sessionId: string,
): Promise<SessionRoute> {
  if (!integratorRuntime) return { kind: "ordinary", adapters };
  let resolution: Awaited<ReturnType<IntegratorFleetRuntime["adapterForSession"]>>;
  try { resolution = await integratorRuntime.adapterForSession({ hostId: hostname(), harness: harness as "codex" | "zcode" | "opencode", nativeSessionId: sessionId }); }
  catch { return { kind: "deny", reason: "binding_lookup_failed" }; }
  if (resolution.kind === "ordinary") return { kind: "ordinary", adapters };
  if (resolution.kind === "deny") return { kind: "deny", reason: resolution.reason };
  const scopedAdapters = new Map(adapters);
  scopedAdapters.set(harness, resolution.adapter);
  return { kind: "scoped", adapter: resolution.adapter, adapters: scopedAdapters, supervisor: scopedSupervisorFactory?.(scopedAdapters) };
}

export function createWebServer(dependencies: WebDependencies): Server {
  const supervisor = dependencies.supervisor ?? new SessionSupervisor(dependencies.adapters, dependencies.converter, dependencies.lineageStore, { events: dependencies.herderEvents });
  const stopSessionObservation = dependencies.herderEvents && !dependencies.sessionObservationManagedExternally
    ? supervisor.startObservation(dependencies.sessionObservationIntervalMs ?? 5_000)
    : undefined;
  const sessionVisualizer = dependencies.sessionVisualizer || ((details: SessionDetails) => Promise.resolve(renderSessionGraph(details)));
  const mcpHttp = dependencies.mcpServerFactory
    ? createMcpHandler(dependencies.mcpServerFactory, { legacy: "stateless" })
    : undefined;
  const mcpNodeHandler = mcpHttp ? toNodeHandler(mcpHttp) : undefined;
  const unsubscribeMcpEvents = mcpHttp && dependencies.herderEvents
    ? dependencies.herderEvents.subscribe((event) => { mcpHttp.notify.resourceUpdated(event.uri); })
    : undefined;
  const mcpAuthToken = dependencies.mcpAuthToken?.trim() || undefined;
  const selectedResume = dependencies.choiceResume ?? ((request: ResumeTransportRequest) => resumeSelectedTarget(request, supervisor, "automation"));
  const manualChoiceResume = dependencies.choiceResume ?? ((request: ResumeTransportRequest) => resumeSelectedTarget(request, supervisor, "human"));
  const ownsUserMessageDelivery=!dependencies.userMessageDelivery;
  const userMessageDelivery = dependencies.userMessageDelivery ?? (dependencies.jobs ? new UserMessageDelivery(dependencies.adapters, supervisor, dependencies.jobs) : undefined);
  const sessionImages = dependencies.sessionImageStore ?? new SessionImageStore();
  const rag = agentHerderRag();
  const stopActiveFleetInventory = process.env.VITEST ? undefined : startActiveFleetInventoryOwner();
  const stopActiveInventory = process.env.VITEST ? undefined : startActiveInventoryOwner(()=>supervisor.nativeInventorySnapshot(),dependencies.adapters);
  const searchIndexer=process.env.VITEST?Promise.resolve(undefined):startSessionSearchBackground().catch(()=>undefined);
  // The health plan of a launch, remembered between the launch call and the
  // arming call of the same session: the center states the selected plan in
  // the launch message, while the arming call carries only the incident id.
  // The plan is remembered durably, so a restart of herder between the two
  // calls does not lose the plan of a live incident.
  const launchHealthPlanMemory = new Map<string, HealthPlanId>();
  const rememberLaunchHealthPlan = async (harness: string, sessionId: string, planId: HealthPlanId): Promise<void> => {
    launchHealthPlanMemory.set(`${harness}:${sessionId}`, planId);
    if (!dependencies.autopilotSessionStore || !isAutopilotHarness(harness)) return;
    try {
      await dependencies.autopilotSessionStore.setLaunchPlan(harness, sessionId, planId);
    } catch (error) {
      // The launch itself already happened: a plan that could not be written
      // down must not fail it. The observer refuses to publish without a
      // known plan, so nothing is published under a wrong one.
      console.error(`Notice health plan of ${harness}:${sessionId} could not be remembered: ${(error as Error).message}`);
    }
  };
  const recallLaunchHealthPlan = async (harness: string, sessionId: string): Promise<HealthPlanId | undefined> => {
    if (dependencies.autopilotSessionStore && isAutopilotHarness(harness)) {
      const stored = await dependencies.autopilotSessionStore.getLaunchPlan(harness, sessionId);
      if (stored) return stored;
    }
    return launchHealthPlanMemory.get(`${harness}:${sessionId}`);
  };
  const launchHealthPlans: LaunchHealthPlans = { remember: rememberLaunchHealthPlan, recall: recallLaunchHealthPlan };
  // The machine-readable trail of the refusals of the health contour. A reader
  // counts the refusals by their code in this file and never parses a wording.
  const healthRefusalAudit = healthRefusalAuditPath(resolveAutopilotStateDir());
  /**
   * The refusal of the health contour travels into the journal of the events.
   *
   * A reader of the events reads the class of the refusal and not its
   * wording, so the class travels in the `reason_code` of the event and
   * the incident in its uri. The bus of the runtime is used only when it
   * is there: a herder without a bus has no journal of the runtime to
   * publish into, and the refusal stays in the durable trail.
   */
  const publishHealthRefusalEvent = (refusal: HealthReasonRefusal): void => {
    const bus = dependencies.herderEvents;
    // The bus of the runtime is passed explicitly. The module bus of the
    // events is a different journal, and a silent publication into it
    // would hide the refusal from the reader of the runtime.
    if (!bus) return;
    try {
      publishHealthRefusal({
        incidentId: refusal.incidentId,
        reasonCode: refusal.code,
        source: refusal.detail ?? refusal.workKey,
      }, bus);
    } catch (error) {
      // A refusal whose class is unknown has no machine-readable meaning,
      // so the journal refuses it. The failure is loud: a refusal that was
      // not published must never look like a published one.
      console.error(`Health refusal for incident ${refusal.incidentId} was not published into the event journal: ${(error as Error).message}`);
    }
  };
  // The center's observer is bounded so the incident card is never held back.
  // This one keeps the same native session under observation until it ends.
  const noticeplaceHealthObserver = new NoticeplaceHealthObserver({
    intervalMs: dependencies.noticeplaceHealthObservationIntervalMs,
    readAttemptOutcome: noticeplaceAttemptOutcome(dependencies.autopilotSessionStore),
    readDetails: async (harness, sessionId) => {
      // The observer reads the same native session as the HTTP routes, so it
      // passes the same project-scope guard before it reads anything.
      const route = await resolveSessionRouteFor(dependencies.integratorRuntime, dependencies.adapters, dependencies.scopedSupervisorFactory, harness, sessionId);
      if (route.kind === "deny") throw new Error("Project-scoped session binding could not be verified.");
      const reader = route.kind === "scoped" ? route.supervisor : supervisor;
      if (!reader) throw new Error("Scoped session read port is unavailable.");
      return await reader.getSessionDetails(harness, sessionId, { limit: 5, history: "auto" });
    },
    readActiveTurn: async (harness, sessionId) => {
      const adapter = dependencies.adapters.get(harness);
      if (!adapter?.getCoordinationActiveTurnId) return null;
      return await adapter.getCoordinationActiveTurnId(sessionId);
    },
    validateTarget: async (target) => {
      try {
        // The independent source may already have resolved this incident before
        // observation starts. Its explicit finish still pauses the executor.
        await noticeplaceAttemptOutcome(dependencies.autopilotSessionStore)(target.harness, target.sessionId);
        await readIncidentBinding(target.binding);
        return undefined;
      } catch (error) {
        // An unreachable center proves nothing about the binding; only a
        // definite refusal stops the observation.
        if (error instanceof NoticeIncidentBindingError && error.kind === "rejected") return error.message;
        console.error(`Notice health observer could not confirm the incident ${target.binding.incidentId}: ${error instanceof Error ? error.message : String(error)}`);
        return undefined;
      }
    },
    // The refusal of the observer reaches the consumer as a machine-readable
    // record: the class of the refusal is a field of the record, not a part of
    // the wording of the log line.
    onRefused: (refusal) => {
      void appendHealthRefusalAudit(healthRefusalAudit, refusal);
      publishHealthRefusalEvent(refusal);
    },
    onPublished: (update) => console.log(`Notice health observer published ${update.fingerprint} for ${update.binding.incidentId} plan ${update.planId}`),
    onError: (message) => console.error(message),
  });
  // The settings of the herder product, managed by the owner from one
  // form. The store touches the environment file of the product and the
  // configuration of this node, and nothing else: the files of the other
  // products of the contour are never opened here.
  const settingsStore = dependencies.settingsStore ?? new SettingsStore({ actor: userInfo().username, hostId: hostname() });
  // The common settings of the fleet: the document of the owner and the nodes
  // that take it. A node without the owner named in its environment has no
  // common settings and claims nothing about the fleet.
  const commonSettingsConfig = readCommonSettingsConfig(process.env, hostname());
  const commonSettingsState = new CommonSettingsStateStore({ secretStore: settingsStore.secretStore });
  const commonSettingsPeers = defaultFleetConfirmationPeers(hostname());
  const commonSettingsHooks = dependencies.hooksProhibitionsStore
    ? hooksLeverFromStore(dependencies.hooksProhibitionsStore)
    : undefined;
  const settingsApi = createSettingsApi({
    store: settingsStore,
    actor: userInfo().username,
    hostId: hostname(),
    // The launch policy keeps its own endpoint and its own version
    // check: the settings API reads it and never writes it twice.
    ...(dependencies.automationLaunchPolicyStore
      ? {
        launchPolicy: {
          endpoint: "/api/automation/launch-policy",
          read: async () => await dependencies.automationLaunchPolicyStore!.readDocument(),
        },
      }
      : {}),
    ...(commonSettingsConfig.role === "none"
      ? {}
      : {
        commonSettings: {
          role: commonSettingsConfig.role,
          ownerHostId: commonSettingsConfig.ownerHostId,
          // The document of the owner is read from the files of this node: the
          // common settings are never a second copy of the settings. A member
          // answers with the document it holds: it has no document of its own.
          readDocument: async () => {
            if (commonSettingsConfig.role === "member") {
              return (await commonSettingsState.read()).document;
            }
            return await readOwnerDocument({
              owner: hostname(),
              store: {
                readEnvironment: async () => await settingsStore.readEnvironment(),
                readSecretValue: async (key: string) => await settingsStore.readSecretValue(key),
              },
              ...(dependencies.automationLaunchPolicyStore
                ? {
                  launchPolicy: {
                    read: async () => {
                      const document = await dependencies.automationLaunchPolicyStore!.readDocument();
                      return document.kind === "valid"
                        ? { kind: "valid" as const, policy: document.policy }
                        : { kind: document.kind };
                    },
                  },
                }
                : {}),
              ...(commonSettingsHooks ? { hooks: commonSettingsHooks } : {}),
            });
          },
          peers: commonSettingsPeers,
          transport: new DirectCommonSettingsTransport(),
          state: async () => await commonSettingsState.read(),
          setLocalOptIn: async (enabled: boolean) => { await commonSettingsState.setOptIn(enabled); },
          restoreLocal: async () => await restoreCommonSettingsLocalValues({
            target: settingsStore,
            state: await commonSettingsState.read(),
            hostId: hostname(),
          }),
        },
      }),
  });
  const server = createServer(async (request, response) => {
    try {
      if (dependencies.fleetHttpGuard && await dependencies.fleetHttpGuard(request, response)) return;
      if (dependencies.fleetApiHandler && await dependencies.fleetApiHandler(request, response)) return;
      // The settings of the owner keep the order of the checks of the
      // panel: the guard of the fleet runs before them, and the API
      // checks the owner of the request itself.
      if (await settingsApi(request, response)) return;
      if (await rag.handleHttp(request, response, async (harness, id) => (await dependencies.adapters.get(harness)?.getSession(id)) || undefined)) return;
      await route(request, response, supervisor, dependencies.adapters, dependencies.humanRequests, dependencies.projectLaunchDispatch, mcpNodeHandler, dependencies.adapterRegistry, mcpAuthToken, dependencies.allowOwnerLoopbackMcp === true, dependencies.choiceRegistry, selectedResume, dependencies.humanResume, manualChoiceResume, dependencies.choiceQuery, dependencies.autopilotSessionStore, dependencies.autopilotPolicyStore, dependencies.sessionAutostartStore, dependencies.automationLaunchPolicyStore, sessionVisualizer, dependencies.jobs, dependencies.herderEvents, userMessageDelivery, dependencies.autoCompactService, dependencies.autoCompactStore, sessionImages, dependencies.backgroundAutopilotStop, dependencies.integratorRuntime, dependencies.scopedSupervisorFactory, noticeplaceHealthObserver, launchHealthPlans, dependencies.automationDisarmStore, dependencies.automationDisarmTransport, dependencies.noticeAnswerFetch, dependencies.composerTranscriber, dependencies.sessionQueueControl, dependencies.mcpOAuthTokenStore, dependencies.humanRequestJoin, dependencies.projectIntegrationWake, dependencies.chatCommands, dependencies.canonicalRuntimeStatus, dependencies.resumeAfter, dependencies.cadence, dependencies.canonicalClient);
    } catch (err) {
      // A cancelled/streaming response cannot receive a second JSON status.
      // Re-throwing from this async listener would terminate the singleton.
      if (request.aborted || response.destroyed || response.writableEnded || response.headersSent) {
        if (!response.destroyed && !response.writableEnded) response.destroy();
        return;
      }
      if (err instanceof SessionNotFoundError) {
        sendJson(response, 404, { error: "Session not found" });
        return;
      }
      sendJson(response, 502, { error: (err as Error).message });
    }
  });
  // The MCP streamable-http clients keep one loopback connection across
  // calls. Node's default keepAliveTimeout (5s) closes that idle socket and
  // a call landing on the half-closed socket surfaces as ECONNRESET on the
  // client. Keep the socket open well beyond client idle gaps; headersTimeout
  // must exceed keepAliveTimeout per Node's own requirement.
  server.keepAliveTimeout = 65_000;
  server.headersTimeout = 70_000;
  server.requestTimeout = 300_000;
  server.once("close", () => {
    stopActiveInventory?.();
    stopActiveFleetInventory?.();
    void searchIndexer.then(owner=>owner?.close());
    if(ownsUserMessageDelivery)userMessageDelivery?.close();
    stopSessionObservation?.();
    // The detached observers publish into the incident cards: they must stop
    // with the server instead of running on into the next process.
    noticeplaceHealthObserver.stop();
    unsubscribeMcpEvents?.();
    if (mcpHttp) void mcpHttp.close();
  });
  /**
   * A restart of herder must not leave the incident cards of the live
   * executors silent: the armed sessions of the durable store are observed
   * again, in small batches, as soon as the server starts listening.
   */
  const recoverHealthObservation = async (): Promise<void> => {
    try {
      const candidates = await readArmedHealthCandidates(join(resolveAutopilotStateDir(), "sessions.json"));
      if (!candidates.length) return;
      const result = await recoverNoticeplaceHealthObservation({
        candidates,
        isAlive: async (candidate) => {
          if (await noticeplaceAttemptOutcome(dependencies.autopilotSessionStore)(candidate.harness, candidate.sessionId).catch(() => null)) return false;
          const session = await supervisor.getSession(candidate.harness, candidate.sessionId).catch(() => null);
          if (!session) return false;
          return session.status !== "stopped" && session.status !== "error";
        },
        resolvePlan: async (candidate) => {
          // The plan of a launch is remembered durably: a record written
          // without a plan is repaired here, so the next restart observes the
          // session without asking the center again.
          const planId = await recallLaunchHealthPlan(candidate.harness, candidate.sessionId);
          if (!planId) return undefined;
          if (dependencies.autopilotSessionStore && isAutopilotHarness(candidate.harness)) {
            try {
              await dependencies.autopilotSessionStore.set({
                harness: candidate.harness,
                sessionId: candidate.sessionId,
                cwd: candidate.cwd,
                noticeIncident: { ...candidate.binding, planId },
              }, true);
            } catch (error) {
              // The observation is armed with the known plan anyway: a record
              // that could not be repaired is repaired by the next arming.
              console.error(`Notice health plan of ${candidate.harness}:${candidate.sessionId} could not be repaired: ${(error as Error).message}`);
            }
          }
          return planId;
        },
        arm: async (candidate) => {
          const record = isAutopilotHarness(candidate.harness)
            ? await dependencies.autopilotSessionStore?.get(candidate.harness, candidate.sessionId) : undefined;
          return await noticeplaceHealthObserver.start({
            harness: candidate.harness, sessionId: candidate.sessionId, cwd: candidate.cwd,
            binding: { ...candidate.binding, incidentId: record?.noticeAttempt?.incidentId ?? candidate.binding.incidentId },
          });
        },
      });
      console.log(`Notice health observer recovered ${result.armed} armed sessions after the restart (${result.skipped} skipped)`);
      // The refusals of the repair reach the consumer in the same trail the
      // live observer writes into.
      for (const refusal of result.refusals) {
        await appendHealthRefusalAudit(healthRefusalAudit, refusal);
        publishHealthRefusalEvent(refusal);
      }
      // The reason of every skipped session is the operator's evidence: the
      // counters alone do not say why a session was not observed. The reasons
      // name a session and a cause, never a secret of the incident.
      for (const reason of result.reasons.slice(0, MAX_LOGGED_SKIP_REASONS)) {
        console.log(`Notice health observer skipped a session: ${reason}`);
      }
      if (result.reasons.length > MAX_LOGGED_SKIP_REASONS) {
        console.log(`Notice health observer skipped a session: ... and ${result.reasons.length - MAX_LOGGED_SKIP_REASONS} more`);
      }
    } catch (error) {
      console.error(`Notice health observer recovery failed: ${(error as Error).message}`);
    }
  };
  server.once("listening", () => { void recoverHealthObservation(); });
  if (dependencies.choiceRegistry && dependencies.autopilotPolicyStore) {
    const sweep = () => sweepAutopilotChoices({
      choiceRegistry: dependencies.choiceRegistry!,
      policyStore: dependencies.autopilotPolicyStore!,
      sessionStore: dependencies.autopilotSessionStore,
      targetAvailable: async (choice) => choice.harness === "hermes" || liveAutopilotTargetMatchesChoice(
        choice,
        await supervisor.getSession(choice.harness ?? "codex", choice.sessionId, choice.harness === "zcode" ? choice.cwd : undefined),
      ),
      resume: async (choice) => {
        if (choice.harness === "hermes") return localHookTimeoutReceipt(choice);
        return selectedResume(buildTimeoutResumeRequest(choice));
      },
      query: async (choice) => {
        if (choice.harness === "hermes") return localHookTimeoutReceipt(choice);
        // The timeout dispatch also follows the delivery route, so its recovery
        // query reads native admission for Codex and ZCode.
        return boundResumeReceiptQuery(buildTimeoutResumeRequest(choice), dependencies.adapters);
      },
    }).catch((error) => console.error(`[agent-herder] autopilot sweep failed: ${(error as Error).message}`));
    const intervalMs = Math.max(100, dependencies.autopilotSweepIntervalMs ?? 30_000);
    const timer = setInterval(sweep, intervalMs);
    timer.unref?.();
    server.once("close", () => clearInterval(timer));
  }
  return server;
}

/**
 * The facts the session inspector shows: the model's real state, the agent's
 * last action, the files it changed, and who its children are.
 *
 * Every fact comes from a canonical source: the session transcript, the
 * lineage store, or the working directory. What is not measured stays absent.
 */
async function sessionInspectorFacts(details: SessionDetails): Promise<SessionInspectFacts> {
  const facts = sessionInspectFacts(details);
  return { ...facts, worktreeFiles: await dirtyWorktreeFiles(details.session.cwd) };
}

/**
 * The task a child session was given, when the lineage store recorded one.
 * A child the provider never named stays unnamed — it is not given a fake title.
 */
async function childTaskNames(
  harness: string,
  children: AgentSession[],
): Promise<Map<string, { task?: string; role?: string }>> {
  const named = new Map<string, { task?: string; role?: string }>();
  if (!children.length) return named;
  try {
    const store = new LineageStore(lineageStorePath());
    await store.load();
    for (const child of children) {
      const provider = typeof child.meta?.provider === "string" ? child.meta.provider : harness;
      const record = await store.get(`${provider}:${child.id}`) ?? await store.get(`${harness}:${child.id}`);
      if (record?.task || record?.role) named.set(child.id, { task: record.task, role: record.role });
    }
  } catch { /* the lineage store is optional; an absent task stays unnamed */ }
  return named;
}

/** The lineage file the supervisor itself reads. */
function lineageStorePath(): string {
  const dataHome = process.env.XDG_DATA_HOME || `${process.env.HOME || process.cwd()}/.local/share`;
  return `${dataHome}/agent-herder/lineage.json`;
}

/** Files changed in the session's working directory, by git itself. */
async function dirtyWorktreeFiles(cwd: string): Promise<string[]> {
  if (!cwd || !isAbsolute(cwd)) return [];
  try {
    const { stdout: prefix } = await execFileAsync("git", ["-C", cwd, "rev-parse", "--show-prefix"], { timeout: 4000, maxBuffer: 16 * 1024 });
    const cwdPrefix = prefix.trim().replace(/\/+$/u, "");
    const { stdout } = await execFileAsync("git", ["-C", cwd, "status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all", "--", "."], { timeout: 4000, maxBuffer: 1024 * 1024 });
    return stdout.split("\0").filter(Boolean).map((entry) => {
      const path = entry.slice(3);
      if (!cwdPrefix) return path;
      if (!path.startsWith(`${cwdPrefix}/`)) return "";
      return path.slice(cwdPrefix.length + 1);
    }).filter(Boolean);
  } catch { return []; }
}

/**
 * A child session carries the task it was given, when Herder recorded one.
 * The provider's own title stays the fallback; a missing name stays missing.
 */
async function withChildTasks(details: SessionDetails, harness: string): Promise<SessionDetails> {
  const named = await childTaskNames(harness, details.children || []);
  if (!named.size) return details;
  return {
    ...details,
    children: (details.children || []).map((child) => {
      const found = named.get(child.id);
      if (!found) return child;
      return { ...child, meta: { ...child.meta, ...(found.task ? { task: found.task } : {}), ...(found.role ? { agentRole: found.role } : {}) } };
    }),
  };
}

/** Why a converted session is or is not visible in the running OpenCode. */
export type ConvertVisibilityCause =
  | "served"
  | "no-session-id"
  | "server-unreachable"
  | "database-mismatch"
  | "table-mismatch"
  | "not-served"
  | "row-missing";

/** The verdict about one converted session, with the reason in the owner's words. */
export type ConvertVisibility = { visible: boolean; cause: ConvertVisibilityCause; note: string };

/** The global OpenCode database — the file the running OpenCode server opens. */
function opencodeGlobalDbPath(): string {
  const dataHome = process.env.XDG_DATA_HOME || join(homedir(), ".local", "share");
  return process.env.OPENCODE_DB_PATH || join(dataHome, "opencode", "opencode.db");
}

/** The project-local database the converter writes into when a project path is given. */
function opencodeProjectDbPath(projectPath: string): string {
  return join(projectPath, ".opencode", "opencode.db");
}

/**
 * What one OpenCode database holds: its tables, and the table that carries
 * the converted session. A database that cannot be opened is absent, not empty.
 */
type OpencodeDbProbe = { tables: string[]; rowTable: string | null };

/** The session tables a converted row can land in, served table first. */
const SESSION_TABLES = ["session_v2", "session", "sessions"] as const;

async function probeOpencodeDb(dbPath: string, sessionId: string): Promise<OpencodeDbProbe | null> {
  let db: import("node:sqlite").DatabaseSync;
  try {
    const { DatabaseSync } = await import("node:sqlite");
    db = new DatabaseSync(dbPath, { readOnly: true });
  } catch {
    return null;
  }
  try {
    const tables = (db.prepare("SELECT name FROM sqlite_master WHERE type='table'").all() as { name: string }[]).map((row) => row.name);
    let rowTable: string | null = null;
    for (const table of SESSION_TABLES) {
      if (!tables.includes(table)) continue;
      try {
        if (db.prepare(`SELECT id FROM ${table} WHERE id = ?`).get(sessionId)) { rowTable = table; break; }
      } catch { /* a table of another shape is not this row */ }
    }
    return { tables, rowTable };
  } catch {
    return null;
  } finally {
    db.close();
  }
}

/**
 * Whether the running OpenCode server serves a converted session.
 *
 * The server's own answer decides: the OpenCode adapter asks that server for
 * the session, and a session the server does not return is one the owner will
 * not see. The databases are read only to explain the refusal — which file and
 * which table the row landed in, next to the file and the table the server
 * reads.
 */
async function opencodeSessionVisibility(
  supervisor: SessionSupervisor,
  targetSessionId: string | undefined,
  projectPath: string | undefined,
): Promise<ConvertVisibility> {
  if (!targetSessionId) {
    return { visible: false, cause: "no-session-id", note: "OpenCode не вернул идентификатор новой сессии." };
  }
  // The live server is asked twice: a row that was just written can be a
  // moment behind the read, and a single miss would be a wrong verdict.
  let lastError: string | undefined;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    if (attempt > 0) await new Promise((resolve) => setTimeout(resolve, 250));
    try {
      const served = await supervisor.getSession("opencode", targetSessionId, undefined, { includeModelOptions: false });
      if (served) return { visible: true, cause: "served", note: "Новая сессия видна в работающем OpenCode." };
      lastError = undefined;
    } catch (error) {
      lastError = error instanceof Error ? error.message : String(error);
    }
  }
  if (lastError !== undefined) {
    return {
      visible: false,
      cause: "server-unreachable",
      note: `работающий OpenCode не ответил (${lastError}), поэтому видимость новой сессии не подтверждена`,
    };
  }

  // The server answered and did not serve the session: name the cause.
  const globalDb = opencodeGlobalDbPath();
  const projectDb = projectPath ? opencodeProjectDbPath(projectPath) : undefined;
  const global = await probeOpencodeDb(globalDb, targetSessionId);
  const project = projectDb && projectDb !== globalDb ? await probeOpencodeDb(projectDb, targetSessionId) : undefined;
  const servedTable = global?.tables.includes("session_v2") ? "session_v2" : global?.tables.includes("session") ? "session" : undefined;

  if (project?.rowTable) {
    return {
      visible: false,
      cause: "database-mismatch",
      note: `перенос записан в project-local базу \`${projectDb}\` (таблица \`${project.rowTable}\`), а работающий OpenCode читает глобальную базу \`${globalDb}\`${servedTable ? ` (таблица \`${servedTable}\`)` : ""}`,
    };
  }
  if (global?.rowTable && servedTable && global.rowTable !== servedTable) {
    return {
      visible: false,
      cause: "table-mismatch",
      note: `перенос записан в таблицу \`${global.rowTable}\`, а работающий OpenCode читает таблицу \`${servedTable}\``,
    };
  }
  if (global?.rowTable) {
    return {
      visible: false,
      cause: "not-served",
      note: `перенос записан в таблицу \`${global.rowTable}\` глобальной базы, но работающий OpenCode её не отдаёт`,
    };
  }
  const checked = [globalDb, ...(projectDb ? [projectDb] : [])].map((path) => `\`${path}\``).join(", ");
  return {
    visible: false,
    cause: "row-missing",
    note: `строка переноса не найдена ни в одной базе OpenCode (проверены: ${checked})`,
  };
}

/** Edited files are attributed to the git repo that actually owns them, so
 * each repo's coordination board sees the sessions touching it — a session
 * working across several repos appears on several boards. Non-repo paths
 * (dotfiles, home config) fall back to the session's launch directory. */
const repoToplevelCache = new Map<string, { top: string | null; at: number }>();
const execFileAsync = promisify(execFile);

async function boardForPath(path: string, fallback: string): Promise<string> {
  let dir: string;
  try { dir = dirname(path); } catch { return fallback; }
  if (!path.trim() || !isAbsolute(dir)) return fallback;
  const cached = repoToplevelCache.get(dir);
  if (cached && Date.now() - cached.at < 300_000) return cached.top ?? fallback;
  let top: string | null = null;
  try {
    const result = await execFileAsync("git", ["-C", dir, "rev-parse", "--show-toplevel"], { timeout: 2000 });
    const out = result.stdout.trim();
    top = out && isAbsolute(out) ? resolve(out) : null;
  } catch { top = null; }
  repoToplevelCache.set(dir, { top, at: Date.now() });
  return top ?? fallback;
}

/**
 * The rule of the owner for one leaf of a route.
 *
 * This is the rule of the launcher (`src/autopilot/unfinished-session-launcher.ts`,
 * `isAllowedRestrictedProviderLeaf`), kept here so the server answers the panel
 * with the same answer the launcher gives. The rule of the guard itself is
 * never touched: `tests/leaf-verdict-panel.test.ts` runs the rule of the
 * launcher against this one, so the two cannot drift apart unnoticed.
 */
export function isAllowedRestrictedProviderLeaf(leaf: { providerId: string; modelId: string }): boolean {
  return isLeafAllowedByOwnerRule(leaf);
}

/**
 * The verdict of the server about one route of a model.
 *
 * `allowed` means the route is proven and the rule of the owner lets it,
 * `denied` means the route is proven and the rule refuses it, and `unknown`
 * means the route could not be proven — then the guard of the medium revokes
 * the launch, so an unknown route is never a promise.
 */
export type ModelLaunchVerdict = "allowed" | "denied" | "unknown";

/** The answer of the server about one model id, with the reason of it. */
export type ModelLaunchVerdictEntry = { verdict: ModelLaunchVerdict; reason: string };

/** How long one route may take to be proven before the answer is unknown. */
const MODEL_LAUNCH_VERDICT_TIMEOUT_MS = 8_000;

/** The promise, but only while it is quick enough for the panel. */
async function withDeadline<T>(promise: Promise<T>, ms: number): Promise<T | null> {
  let timer: NodeJS.Timeout | undefined;
  const deadline = new Promise<null>((resolve) => {
    timer = setTimeout(() => resolve(null), ms);
    timer.unref?.();
  });
  try {
    return await Promise.race([promise, deadline]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/**
 * The verdict of the server about every route the panel asks about.
 *
 * The raw leaves never leave the node: the proof of a route stays loopback-only,
 * and the panel receives the word of the verdict and nothing else. A failure of
 * the resolver is an `unknown`, never an `allowed`.
 */
export async function computeModelLaunchVerdicts(input: {
  harness: string;
  cwd: string;
  modelIds: string[];
  adapters: Map<string, HarnessAdapter>;
}): Promise<Record<string, ModelLaunchVerdictEntry>> {
  const restricted = input.harness === "opencode" && isRestrictedProjectPath(input.cwd);
  if (!restricted) {
    // The rule of the owner closes the route of a closed project only, so
    // everywhere else there is nothing for the server to refuse.
    return Object.fromEntries(input.modelIds.map((modelId) => [modelId, { verdict: "allowed", reason: "rule-not-applicable" }]));
  }
  const adapter = input.adapters.get("opencode") as (HarnessAdapter & {
    resolveModelProviderLeaves?: (modelId: string) => Promise<{
      nativeHarness: string;
      nativeModelId: string;
      resolvedProviderLeaves: Array<{ providerId: string; modelId: string }>;
    } | null>;
  }) | undefined;
  if (!adapter?.resolveModelProviderLeaves) {
    return Object.fromEntries(input.modelIds.map((modelId) => [modelId, { verdict: "unknown", reason: "resolver-unavailable" }]));
  }
  const entries = await Promise.all(input.modelIds.map(async (modelId): Promise<[string, ModelLaunchVerdictEntry]> => {
    try {
      const resolved = await withDeadline(adapter.resolveModelProviderLeaves!(modelId), MODEL_LAUNCH_VERDICT_TIMEOUT_MS);
      const leaves = resolved?.resolvedProviderLeaves;
      if (!resolved || resolved.nativeHarness !== "opencode" || resolved.nativeModelId !== modelId
        || !Array.isArray(leaves) || leaves.length === 0
        || leaves.some((leaf) => !leaf || typeof leaf.providerId !== "string" || typeof leaf.modelId !== "string")) {
        return [modelId, { verdict: "unknown", reason: "unverified" }];
      }
      if (leaves.every((leaf) => isAllowedRestrictedProviderLeaf(leaf))) {
        return [modelId, { verdict: "allowed", reason: "verified" }];
      }
      // The reason, not the rule: the rule of the launcher cuts codex and
      // claude, and this wider token only names the reason the panel reads.
      // Both ends of the answer are the same — a leaf with such a provider is
      // denied either way.
      const closed = leaves.some((leaf) => /codex|claude|anthropic/iu.test(`${leaf.providerId}/${leaf.modelId}`));
      return [modelId, { verdict: "denied", reason: closed ? "closed-provider" : "not-allowed" }];
    } catch {
      return [modelId, { verdict: "unknown", reason: "unverified" }];
    }
  }));
  return Object.fromEntries(entries);
}

async function route(request: IncomingMessage, response: ServerResponse, supervisor: SessionSupervisor, adapters: Map<string, HarnessAdapter>, humanRequests?: HumanRequestRegistry, projectLaunchDispatch?: ProjectLaunchDispatcher, mcpNodeHandler?: NodeMcpRequestHandler, adapterRegistry?: AdapterRegistry, mcpAuthToken?: string, allowOwnerLoopbackMcp=false, choiceRegistry?: ChoiceRegistry, choiceResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>, humanResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>, choiceManualResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>, choiceQuery?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>, autopilotSessionStore?: AutopilotSessionStore, autopilotPolicyStore?: AutopilotPolicyStore, sessionAutostartStore?: SessionAutostartStore, automationLaunchPolicyStore?: AutomationLaunchPolicyStore, sessionVisualizer?: (details: SessionDetails) => Promise<string>, jobs?: HerderJobRegistry, events?: HerderEventBus, userMessageDelivery?: UserMessageDelivery, autoCompactService?: AutoCompactService, autoCompactStore?: AutoCompactStore, sessionImages?: SessionImageStore, backgroundAutopilotStop?: BackgroundAutopilotStop, integratorRuntime?: Pick<IntegratorFleetRuntime, "adapterForSession">, scopedSupervisorFactory?: (adapters: Map<string, HarnessAdapter>) => SessionSupervisor, noticeplaceHealthObserver?: NoticeplaceHealthObserver, launchHealthPlans?: LaunchHealthPlans, automationDisarmStore?: AutomationDisarmStore, automationDisarmTransport?: FleetDisarmTransport, noticeAnswerFetch?: typeof fetch, composerTranscriber?: ComposerTranscriber, sessionQueueControl?: SessionQueueControlGateway, mcpOAuthTokenStore?: McpOAuthTokenStore, humanRequestJoin?: (requestId: string, reason: string) => Promise<number>, projectIntegrationWake?: IntegrationWake, chatCommands?: ChatCommandPipeline, canonicalRuntimeStatus?: CanonicalRuntimeStatusSource, resumeAfter?: ResumeAfterBackend, cadence?: CadenceScheduler, canonicalClient?: CanonicalAutomationClient): Promise<void> {
  const url = new URL(request.url || "/", "http://localhost");
  if (await handleMcpOAuthRequest(request, response, { store: mcpOAuthTokenStore })) return;
  if (await handleMcpConnectionRequest(request, response, { configured: !!mcpAuthToken, enabled: !!mcpNodeHandler })) return;
  const resolveSessionRoute = async (harness: string, sessionId: string) => await resolveSessionRouteFor(integratorRuntime, adapters, scopedSupervisorFactory, harness, sessionId);
  if (url.pathname === COMPOSER_TRANSCRIPTION_PATH && request.method === "POST") {
    response.setHeader("cache-control", "no-store");
    response.setHeader("x-content-type-options", "nosniff");
    const controller = new AbortController();
    const onClose = () => { if (!response.writableEnded) controller.abort(); };
    response.once("close", onClose);
    try {
      const upload = await readComposerAudioUpload(request);
      const result = await (composerTranscriber ?? transcribeComposerAudio)(upload, controller.signal);
      if (!response.destroyed && !response.writableEnded) sendJson(response, 200, { text: result.text });
    } catch (error) {
      if (response.destroyed || response.writableEnded) return;
      if (error instanceof ComposerTranscriptionError) return sendJson(response, error.status, { error: error.message });
      return sendJson(response, 503, { error: "Распознавание сейчас недоступно. Попробуйте позже." });
    } finally {
      response.removeListener("close", onClose);
    }
    return;
  }
  const minimaxExecPolicyMatch = url.pathname.match(/^\/api\/sessions\/minimax-code\/([^/]+)\/herder-exec-policy$/);
  if (minimaxExecPolicyMatch && (request.method === "GET" || request.method === "PUT")) {
    response.setHeader("cache-control", "no-store");
    if (!userMessageDelivery) return sendJson(response, 503, { available: false, error: "Herder delivery policy storage is unavailable." });
    const sessionId = decodeURIComponent(minimaxExecPolicyMatch[1]);
    const route = await resolveSessionRoute("minimax-code", sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { available: false, error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { available: false, error: "Scoped MiniMax session is unavailable." });
    const adapter = route.kind === "scoped" ? route.adapter : adapters.get("minimax-code");
    let session: AgentSession | null;
    try { session = adapter?.getSession ? await adapter.getSession(sessionId) : null; }
    catch { session = null; }
    if (!session || session.id !== sessionId || session.harness !== "minimax-code" || !session.hostId) {
      return sendJson(response, 503, { available: false, error: "Exact MiniMax host and session could not be confirmed." });
    }
    const target = { hostId: session.hostId, harness: "minimax-code" as const, sessionId };
    if (request.method === "GET") {
      try {
        const policy = await userMessageDelivery.getMinimaxExecPolicy(target);
        return sendJson(response, 200, { available: true, policy, nativeMode: { state: "unknown", reason: "MCode exec does not report a persistent native session mode." } });
      } catch { return sendJson(response, 503, { available: false, error: "Could not read the Herder execution policy." }); }
    }
    const body = await readJson(request);
    if (body.hostId !== target.hostId || !Number.isSafeInteger(body.expectedRevision) || !isMinimaxExecPolicyMode(body.mode)) {
      return sendJson(response, 400, { state: "not_attempted", error: "Exact host, expectedRevision and a supported policy are required." });
    }
    try {
      const policy = await userMessageDelivery.setMinimaxExecPolicy(target, body.expectedRevision as number, body.mode);
      return sendJson(response, 200, { state: "configured", policy, nativeMode: { state: "unknown", reason: "This stores a Herder CLI invocation policy; it does not change native mode." } });
    } catch (error) {
      if (error instanceof MinimaxExecPolicyConflict) return sendJson(response, 409, { state: "not_attempted", error: error.message });
      return sendJson(response, 503, { state: "not_attempted", error: "Could not save the Herder execution policy." });
    }
  }
  const queueProcessingMatch=url.pathname.match(/^\/api\/sessions\/zcode\/([^/]+)\/queue-processing$/);
  if(queueProcessingMatch&&(request.method==="GET"||request.method==="POST")){
    response.setHeader("cache-control","no-store");
    if(!sessionQueueControl)return sendJson(response,503,{available:false,error:"Native queue control is unavailable."});
    const sessionId=decodeURIComponent(queueProcessingMatch[1]!);
    if(request.method==="GET"){
      const hostId=url.searchParams.get("hostId")?.trim();
      if(!hostId||hostId.length>512)return sendJson(response,400,{available:false,error:"Exact hostId is required."});
      const result=await sessionQueueControl.read({hostId,harness:"zcode",sessionId});
      return sendJson(response,"available" in result?503:200,result);
    }
    const body=await readJson(request);
    if(typeof body.hostId!=="string"||!body.hostId.trim()||body.hostId.length>512||typeof body.inputId!=="string"||!body.inputId.trim()||body.inputId.length>512||typeof body.expectedRevision!=="number"||!Number.isSafeInteger(body.expectedRevision)||body.expectedRevision<0){
      return sendJson(response,400,{state:"not_attempted",nonRetryable:true,error:"Exact hostId, inputId and expectedRevision are required."});
    }
    const result=await sessionQueueControl.submit({hostId:body.hostId,harness:"zcode",sessionId,inputId:body.inputId,expectedRevision:body.expectedRevision});
    return sendJson(response,result.state==="queued"?202:200,result);
  }
  const tierMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/service-tier$/);
  if (tierMatch && (request.method === "GET" || request.method === "POST")) {
    response.setHeader("cache-control", "no-store");
    const harness = decodeURIComponent(tierMatch[1]);
    const id = decodeURIComponent(tierMatch[2]);
    const body = request.method === "POST" ? await readJson(request) : undefined;
    const hostId = body?.hostId ?? url.searchParams.get("hostId");
    if (typeof hostId !== "string" || !hostId.trim() || hostId.length > 255) return sendJson(response, 400, { ok: false, error: "Exact hostId is required." });
    // This HTTP controller owns only local sessions. Never resolve a remote ID
    // against an identically named local session.
    if (hostId !== hostname()) return sendJson(response, 409, { ok: false, error: "Service tier must be controlled on the session's owning host." });
    if (harness !== "codex") return sendJson(response, 400, { ok: false, error: "Service tier control is only supported for Codex." });
    if (body && body.serviceTier !== "normal" && body.serviceTier !== "fast") return sendJson(response, 400, { ok: false, error: "serviceTier must be normal or fast" });
    const route = await resolveSessionRoute(harness, id);
    if (route.kind === "deny") return sendJson(response, 409, { ok: false, error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { ok: false, error: "Scoped session control is unavailable." });
    const owner = route.kind === "scoped" ? route.supervisor! : supervisor;
    if (body) return sendOperationResult(response, await owner.setServiceTier(harness, id, body.serviceTier as "normal" | "fast"));
    return sendJson(response, 200, await owner.getServiceTier(harness, id));
  }
  const permissionStateMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/permissions$/);
  if (permissionStateMatch && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    const harness = decodeURIComponent(permissionStateMatch[1]);
    const sessionId = decodeURIComponent(permissionStateMatch[2]);
    const expectedHostId = url.searchParams.get("hostId")?.trim();
    if (!expectedHostId || expectedHostId.length > 255) return sendJson(response, 400, { error: "hostId is required for an exact permission-state read" });
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { available: false, reason: "Scoped permission-state read is unavailable." });
    const adapter = route.kind === "scoped" ? route.adapter : adapters.get(harness);
    if (!adapter?.getPermissionState) return sendJson(response, 200, { available: false, reason: `${harness} does not expose native permission state or mode control.` });
    let state: Awaited<ReturnType<SessionSupervisor["getPermissionState"]>>;
    try {
      state = route.kind === "scoped"
        ? await route.supervisor!.getPermissionState(harness, sessionId)
        : await supervisor.getPermissionState(harness, sessionId);
    } catch { return sendJson(response, 503, { available: false, reason: "Could not read the current native permission state." }); }
    if (!state) return sendJson(response, 503, { available: false, reason: "The native permission state could not be confirmed for this session." });
    if (state.target.hostId !== expectedHostId) return sendJson(response, 409, { available: false, error: "Native permission state belongs to a different host." });
    return sendJson(response, 200, { available: true, permissionState: state });
  }
  if (permissionStateMatch && request.method === "POST") {
    const body = await readJson(request);
    const harness = decodeURIComponent(permissionStateMatch[1]);
    const sessionId = decodeURIComponent(permissionStateMatch[2]);
    if (typeof body.hostId !== "string" || !body.hostId.trim() || body.hostId.length > 255
      || typeof body.inputId !== "string" || !body.inputId.trim() || body.inputId.length > 512
      || typeof body.expectedCurrentMode !== "string" || !body.expectedCurrentMode.trim() || body.expectedCurrentMode.length > 128
      || typeof body.mode !== "string" || !body.mode.trim() || body.mode.length > 128) {
      return sendJson(response, 400, { ok: false, state: "not_attempted", error: "hostId, inputId, expectedCurrentMode and mode are required." });
    }
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { ok: false, state: "not_attempted", error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { ok: false, state: "not_attempted", error: "Scoped permission mode control is unavailable." });
    const sessionSupervisor = route.kind === "scoped" ? route.supervisor! : supervisor;
    const result = await sessionSupervisor.setPermissionMode(harness, sessionId, {
      hostId: body.hostId.trim(),
      inputId: body.inputId.trim(),
      expectedCurrentMode: body.expectedCurrentMode,
      mode: body.mode,
    });
    return sendJson(response, result.ok ? 200 : result.state === "unknown" ? 502 : 409, result);
  }
  if (url.pathname === "/api/resources/s21-lease" && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    return sendJson(response, 200, await getS21Ownership());
  }
  if (url.pathname === "/api/codex-quota-guard") {
    response.setHeader("cache-control", "no-store");
    const adapter = adapters.get("codex") as (HarnessAdapter & {readQuota?:()=>Promise<unknown>}) | undefined;
    const readQuota = () => adapter?.readQuota ? adapter.readQuota() : Promise.resolve({error:"codex_adapter_unavailable"});
    if (request.method === "GET") return sendJson(response,200,await checkCodexQuota(readQuota));
    if (request.method === "PUT") {
      const origin = request.headers.origin;
      if (request.headers["sec-fetch-site"] === "cross-site") return sendJson(response,403,{error:"cross-site settings write refused"});
      if (origin) {try {if(new URL(origin).host!==request.headers.host)return sendJson(response,403,{error:"origin mismatch"});} catch {return sendJson(response,403,{error:"invalid origin"});}}
      try {
        const body=await readJson(request);
        if(Object.keys(body).some(k=>k!=="policy"&&k!=="revision"))return sendJson(response,400,{error:"Unknown quota settings field"});
        await saveCodexQuotaPolicy(body.policy,typeof body.revision==="string"?body.revision:"");
        return sendJson(response,200,await checkCodexQuota(readQuota));
      } catch(error) {const message=(error as Error).message;return sendJson(response,message.startsWith("quota_policy_conflict")?409:400,{error:message});}
    }
    return sendJson(response,405,{error:"GET or PUT required"});
  }
  if (url.pathname.startsWith("/api/quota-lens") && request.method === "GET") {
    const body = await handleQuotaLensRequest(url.pathname, url.searchParams);
    if (body !== null) return sendJson(response, 200, body);
  }
  if (url.pathname === "/api/coordination/context" && request.method === "GET") {
    const harness = url.searchParams.get("harness")?.trim();
    const sessionId = url.searchParams.get("sessionId")?.trim();
    const cwd = url.searchParams.get("cwd")?.trim();
    if (!harness || !sessionId || !cwd) return sendJson(response, 400, { error: "harness, sessionId, and cwd are required" });
    // The optional hooks runtime of the herder is off: the hook carries
    // nothing into the session. The answer is empty, so a handler that is
    // already loaded in a running harness becomes quiet at once — no restart
    // of the harness and no loss of its sessions. The lifecycle of the
    // session is still marked: the listing keeps reporting a running turn.
    const hooksEnabled = await hooksRuntimeEnabled();
    const coordinationHeld=async()=>await getHumanStopStore().isHeld(harness,sessionId)||await supervisor.isAutomationHeld(harness,sessionId);
    let humanStopHeld = await coordinationHeld();
    if (url.searchParams.get("touch") === "1" && !coordinationNotes.activeWorkspaceForSession(sessionId)) await coordinationNotes.heartbeatSession({ sessionId, cwd });
    const coordinationContext = hooksEnabled ? await coordinationNotes.renderForSession({ harness, id: sessionId, cwd }) : null;
    if (response.destroyed) return;
    humanStopHeld = humanStopHeld || await coordinationHeld();
    if(humanStopHeld)await deferredMessages.discardActive(harness,sessionId);
    const inboxMessages = humanStopHeld || !hooksEnabled ? [] : await deferredMessages.list(sessionId);
    const activeTurnId=url.searchParams.get('activeTurnId')?.trim();
    const currentAdapter=adapters.get(harness);
    const contextConnected=()=>!response.destroyed&&!request.aborted&&!request.socket.destroyed;
    const activeMessages=!humanStopHeld&&hooksEnabled&&activeTurnId&&url.searchParams.get('consumeActive')==='1'
      ?await deferredMessages.offerActive(harness,sessionId,activeTurnId,async()=>{
        if(!currentAdapter?.getCoordinationActiveTurnId)return false;
        try{return await currentAdapter.getCoordinationActiveTurnId(sessionId)===activeTurnId;}
        catch{return false;}
      },async()=>{
        if(!contextConnected())return false;
        if(await coordinationHeld()){humanStopHeld=true;return false;}
        return contextConnected();
      }):[];
    // The hook may have waited for store/native reads. A late Stop suppresses output.
    if(humanStopHeld||activeMessages.length&&await coordinationHeld()){activeMessages.length=0;humanStopHeld=true;await deferredMessages.discardActive(harness,sessionId);}
    if(!contextConnected())return;
    const inboxContext = humanStopHeld || !hooksEnabled ? null : renderDeferredMessages(inboxMessages);
    const context = hooksEnabled ? ([inboxContext, coordinationContext].filter(Boolean).join("\n\n") || null) : null;
    return sendJson(response, 200, { context, inboxContext, inboxCount: inboxMessages.length, inboxIds:inboxMessages.map(message=>message.id), activeInboxContext:renderDeferredMessages(activeMessages), activeInboxIds:activeMessages.map(message=>message.id), active: Boolean(context), humanStopHeld, hooksEnabled });
  }
  if (url.pathname === "/api/coordination/inbox-ack" && request.method === "POST") {
    const body = await readJson(request);
    const sessionId = typeof body.sessionId === "string" ? body.sessionId.trim() : "";
    if (!sessionId || !Array.isArray(body.ids)) return sendJson(response,400,{error:"sessionId and ids required"});
    const requested = new Set(body.ids.filter((id):id is string=>typeof id === "string"));
    await deferredMessages.acknowledgeActive(sessionId,[...requested]);
    const pending = await deferredMessages.list(sessionId);
    const acknowledged = pending.filter(message=>requested.has(message.id)).map(message=>message.id);
    await deferredMessages.remove(acknowledged);
    return sendJson(response,200,{acknowledged:acknowledged.length});
  }
  if (url.pathname === "/api/coordination/activity" && request.method === "POST") {
    const body = await readJson(request);
    const harness = typeof body.harness === "string" ? body.harness.trim() : "";
    const sessionId = typeof body.sessionId === "string" ? body.sessionId.trim() : "";
    const cwd = typeof body.cwd === "string" ? body.cwd.trim() : "";
    const paths = Array.isArray(body.paths) ? body.paths.filter((value): value is string => typeof value === "string") : [];
    if (!harness || !sessionId || !cwd) return sendJson(response, 400, { error: "harness, sessionId, and cwd are required" });
    // Tool activity means a turn is executing: refresh the observed running
    // state so listings keep reporting "running" through long turns even when
    // neither the tasks-index row nor the native session DB has been written.
    markLifecycleEvent(harness, sessionId, "turn-start", cwd, events);
    const ttlSeconds = typeof body.ttlSeconds === "number" ? body.ttlSeconds : undefined;
    // Attribute each edited path to the git repo that owns it: a session
    // working across several repos reserves on several boards at once.
    const groups = new Map<string, string[]>();
    for (const path of paths) {
      const board = await boardForPath(path, cwd);
      const bucket = groups.get(board) ?? [];
      bucket.push(path);
      groups.set(board, bucket);
    }
    if (groups.size === 0) groups.set(cwd, []);

    // The tool-call hooks fired: the panel shows when they ran last.
    const activityHook = typeof body.hook === "string" ? body.hook : "";
    const hooksEnabled = await hooksRuntimeEnabled();
    if (hooksEnabled && (activityHook === "PreToolUse" || activityHook === "PostToolUse")) {
      await hooksServiceOf().recordActivity({ hook: activityHook, outcome: "fired", sessionId, harness });
    }
    const blocks: string[] = [];
    const reservations: CoordinationNote[] = [];
    const conflicts: CoordinationConflict[] = [];
    // The optional hooks runtime is off: no context is carried into the
    // session. The lifecycle of the session is still marked, so the listing
    // keeps reporting a running turn.
    if (!hooksEnabled) {
      return sendJson(response, 200, { reservations, conflicts, context: null, hooksEnabled: false });
    }
    for (const [board, boardPaths] of groups) {
      try {
        await coordinationNotes.heartbeatSession({ sessionId, cwd: board, ttlSeconds });
        if (boardPaths.length === 0) continue;
        const result = await coordinationNotes.reservePaths({ harness, sessionId, cwd: board, paths: boardPaths, ttlSeconds });
        reservations.push(...result.reservations);
        conflicts.push(...result.conflicts);
        if (result.conflicts.length) {
          blocks.push([
            "<agent-herder-path-conflict>",
            "Another agent recently worked on an overlapping path. Treat this as a soft lock: coordinate before editing if the work may overlap.",
            ...result.conflicts.map(({ path, note }) => `- path=${path} owner=${note.authorHarness || "agent"}:${note.authorSessionId} until=${note.expiresAt} note=${note.id} :: ${note.message}`),
            "</agent-herder-path-conflict>",
          ].join("\n"));
        }
      } catch (error) {
        console.error(`[agent-herder] coordination activity failed for board ${board}: ${(error as Error).message}`);
      }
    }
    // Peer rosters per touched board share per-board dedup slots: a session
    // sees a board's roster only when that board's roster changed.
    for (const board of groups.keys()) {
      const peersBlock = await coordinationNotes.renderWorkspacePeers({ harness, id: sessionId, cwd: board }).catch(() => null);
      if (peersBlock) blocks.push(peersBlock);
    }
    const context = blocks.length > 0 ? boundedCoordinationContext(blocks.join("\n\n")) : null;
    return sendJson(response, 200, { reservations, conflicts, context });
  }
  if (url.pathname === "/api/autopilot/stop" && request.method === "POST") {
    if (!backgroundAutopilotStop) return sendJson(response, 503, { error: "Background Autopilot is not active" });
    const body = await readJson(request);
    try {
      const job = backgroundAutopilotStop.submit(body as unknown as AutopilotRunnerInput);
      return sendJson(response, 202, { jobId: job.id, state: job.state });
    } catch (error) { return sendJson(response, 400, { error: (error as Error).message }); }
  }
  if (url.pathname === "/api/coordination/session-end" && request.method === "POST") {
    const body = await readJson(request);
    const sessionId = typeof body.sessionId === "string" ? body.sessionId.trim() : "";
    if (!sessionId) return sendJson(response, 400, { error: "sessionId is required" });
    const harness = typeof body.harness === "string" && body.harness.trim() ? body.harness.trim() : "zcode";
    markLifecycleEvent(harness, sessionId, "end", typeof body.cwd === "string" ? body.cwd : undefined, events);
    await recordProjectLifecycle({ harness, sessionId, cwd: typeof body.cwd === "string" ? body.cwd : undefined, event: "end", at: body.at }, projectIntegrationWake).catch(() => undefined);
    const terminalAt = terminalReleaseAt(body.at);
    if (terminalAt !== null) await projectReleaseLeases.endSession({ hostId: releaseAuthorityHost(), harness, nativeSessionId: sessionId }, terminalAt);
    return sendJson(response, 200, await coordinationNotes.endSession(sessionId));
  }
  if (url.pathname === "/api/coordination/lifecycle" && request.method === "POST") {
    const body = await readJson(request);
    const harness = typeof body.harness === "string" ? body.harness.trim() : "";
    const sessionId = typeof body.sessionId === "string" ? body.sessionId.trim() : "";
    const reportedEvent = typeof body.event === "string" ? body.event.trim() : "";
    const event = ["abort", "error", "killed"].includes(reportedEvent) ? "end" : reportedEvent;
    if(harness==='zcode'&&sessionId&&['user-prompt','tool-progress','turn-end'].includes(event)){
      const result=await supervisor.recordZcodeLifecycle(sessionId,typeof body.cwd==='string'?body.cwd:'',typeof body.turnId==='string'?body.turnId:'',event,typeof body.outcome==='string'?body.outcome:undefined);
      if ((event === 'user-prompt' && result.origin !== 'unknown') || result.recorded)
        await recordProjectLifecycle({ harness, sessionId, cwd: typeof body.cwd === "string" ? body.cwd : undefined, event: "turn-start", at: body.at }, projectIntegrationWake).catch(() => undefined);
      if((event==='user-prompt'&&result.origin!=='unknown')||(event==='turn-end'&&result.recorded))markLifecycleEvent(harness,sessionId,event==='user-prompt'?'turn-start':'turn-end',typeof body.cwd==='string'?body.cwd:undefined,events);
      return sendJson(response,200,{ok:true,...result});
    }
    if (harness && sessionId && event === "user-prompt") {
      const inputId = typeof body.inputId === "string" ? body.inputId : "";
      if (inputId.startsWith("agent-herder:auto:")) {
        await recordProjectLifecycle({ harness, sessionId, cwd: typeof body.cwd === "string" ? body.cwd : undefined, event: "turn-start", at: body.at }, projectIntegrationWake).catch(() => undefined);
        return sendJson(response, 200, { ok: true, released: false });
      }
      const id = typeof body.promptId === "string" ? body.promptId : inputId || (typeof body.turnId === "string" ? body.turnId : "");
      const at = typeof body.at === "string" ? body.at : "";
      if (!id || !Number.isFinite(Date.parse(at))) return sendJson(response, 400, { error: "user-prompt requires promptId/inputId/turnId and valid at" });
      // A submitted user prompt starts a turn: mark it before anything else so
      // session listings report "running" for the whole turn, not only until
      // the tasks-index recency window expires.
      markLifecycleEvent(harness, sessionId, "turn-start", typeof body.cwd === "string" ? body.cwd : undefined, events);
      await recordProjectLifecycle({ harness, sessionId, cwd: typeof body.cwd === "string" ? body.cwd : undefined, event: "turn-start", at: body.at }, projectIntegrationWake).catch(() => undefined);
      const released = await supervisor.releaseHumanStop(harness, sessionId, {
        id, at, ...(typeof body.turnId === "string" ? { turnId: body.turnId } : {}),
        ...(typeof body.text === "string" ? { text: body.text } : {}),
      });
      return sendJson(response, 200, { ok: true, released });
    }
    const allowed: SessionLifecycleEvent[] = ["start", "turn-start", "turn-end", "end"];
    if (!harness || !sessionId || !allowed.includes(event as SessionLifecycleEvent)) {
      return sendJson(response, 400, { error: "harness, sessionId, and event (start|turn-start|turn-end|end) are required" });
    }
    markLifecycleEvent(harness, sessionId, event as SessionLifecycleEvent, typeof body.cwd === "string" ? body.cwd : undefined, events);
    await recordProjectLifecycle({ harness, sessionId, cwd: typeof body.cwd === "string" ? body.cwd : undefined, event, at: body.at }, projectIntegrationWake).catch(() => undefined);
    if (event === "end") {
      await coordinationNotes.endSession(sessionId);
      const terminalAt = terminalReleaseAt(body.at);
      if (terminalAt !== null) await projectReleaseLeases.endSession({ hostId: releaseAuthorityHost(), harness, nativeSessionId: sessionId }, terminalAt);
    }
    return sendJson(response, 200, { ok: true });
  }
  // The five states of the product, each one read on its own.
  //
  // The stop of one session, the prohibitions, the runtime of the hooks, the
  // quota policy and the emergency network pause of Notice Place are five
  // different levers with different owners. This route answers with them
  // apart, so the panel never has to read one of them as another. It writes
  // nothing, changes no lever and starts no agent.
  if (url.pathname === "/api/state-separation" && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    const harness = url.searchParams.get("harness")?.trim();
    const sessionId = url.searchParams.get("sessionId")?.trim();
    // The prohibitions and the runtime of the hooks are two fields of one
    // document. The document is read once, so the panel sees one moment in
    // time, and the two states stay apart inside it.
    let hooksDocument: Promise<Awaited<ReturnType<HooksService["prohibitions"]["readState"]>>> | undefined;
    const hooksDocumentOf = () => (hooksDocument ??= hooksServiceOf().prohibitions.readState());
    const view = await readSeparatedStateView({
      readSessionStop: async () => {
        if (!harness || !sessionId) {
          return sessionStopUnknown({
            harness,
            sessionId,
            reason: "Для остановки конкретной сессии нужны harness и sessionId",
          });
        }
        try {
          return sessionStopReading({
            harness,
            sessionId,
            held: await getHumanStopStore().isHeld(harness, sessionId),
          });
        } catch (error) {
          return sessionStopUnknown({
            harness,
            sessionId,
            reason: `Остановка сессии не прочитана: ${(error as Error).message}`,
          });
        }
      },
      readProhibitions: async () => {
        const read = await hooksDocumentOf();
        return prohibitionsReading({
          enabled: read.state.prohibitionsEnabled,
          known: read.known,
          changedAt: read.state.changedAt,
          changedBy: read.state.changedBy,
          ...(read.reason ? { reason: read.reason } : {}),
        });
      },
      readHooks: async () => {
        const read = await hooksDocumentOf();
        return hooksReading({
          state: read.state,
          known: read.known,
          ...(read.reason ? { reason: read.reason } : {}),
        });
      },
      readQuotaPolicy: async () => {
        const loaded = await loadCodexQuotaPolicy();
        return quotaPolicyReading({
          policy: loaded.policy,
          known: true,
          revision: loaded.revision,
        });
      },
      readNetworkPause: async () => await readNetworkPauseReading(),
    });
    return sendJson(response, 200, view);
  }
  // The hooks of the product: the lever of the owner and what the hooks did.
  // The lever belongs to the hooks alone: it never touches the automation
  // lever, the emergency pause or the policy of the projects.
  if (url.pathname === "/api/hooks" && request.method === "GET") {
    const view = await hooksServiceOf().readView();
    response.setHeader("etag", view.etag);
    response.setHeader("cache-control", "no-store");
    return sendJson(response, 200, view);
  }
  if (url.pathname === "/api/hooks/prohibitions" && request.method === "GET") {
    // The light answer the hook scripts ask for before they forbid anything.
    // The kind names the hook that asks: a hook that the owner switched off on
    // its own is quiet even when the runtime of the others is on.
    const kind = url.searchParams.get("kind")?.trim();
    const read = await hooksServiceOf().readProhibitions(isHookKind(kind) ? kind : undefined);
    response.setHeader("etag", read.etag);
    response.setHeader("cache-control", "no-store");
    return sendJson(response, 200, read);
  }
  if (url.pathname === "/api/hooks/prohibitions" && request.method === "POST") {
    // Only an explicit action of the owner moves the lever.
    if (!isHooksOwnerRequest(request)) {
      return sendJson(response, 403, {
        ok: false,
        error: "Запреты хуков меняет только владелец панели.",
      });
    }
    let body: Record<string, unknown>;
    try {
      body = await readJson(request);
    } catch (error) {
      return sendJson(response, 400, { ok: false, error: `Некорректное тело запроса: ${(error as Error).message}` });
    }
    if (body.source !== "owner") {
      return sendJson(response, 403, { ok: false, error: AUTOMATION_CANNOT_CHANGE_PROHIBITIONS_REASON });
    }
    const disabled = body.disabledHooks;
    if (disabled !== undefined && (!Array.isArray(disabled) || disabled.some((kind) => !isHookKind(kind)))) {
      return sendJson(response, 400, {
        ok: false,
        error: `Такого хука нет. Доступны: ${HOOK_KINDS.join(", ")}.`,
      });
    }
    const inactive = body.inactiveHooks;
    if (inactive !== undefined && (!Array.isArray(inactive) || inactive.some((kind) => !isHookKind(kind)))) {
      return sendJson(response, 400, {
        ok: false,
        error: `Такого хука нет. Доступны: ${HOOK_KINDS.join(", ")}.`,
      });
    }
    // The revision of the state the owner read: a state that moved on is a
    // conflict, and nothing is written over it.
    const ifMatchHeader = request.headers["if-match"];
    const ifMatch = (Array.isArray(ifMatchHeader) ? ifMatchHeader[0] : ifMatchHeader)?.trim();
    if (ifMatch) {
      const current = await hooksServiceOf().prohibitions.readState();
      const expected = ifMatch.replace(/^W\//, "").replace(/^"|"$/g, "");
      const actual = current.etag.replace(/^"|"$/g, "");
      if (expected !== actual) {
        return sendJson(response, 412, {
          ok: false,
          error: "Состояние запретов хуков изменилось в другой вкладке. Обновите раздел и повторите.",
          current: { etag: current.etag },
        });
      }
    }
    const result = await hooksServiceOf().applyProhibitions({
      source: "owner",
      actor: typeof body.actor === "string" && body.actor.trim() ? body.actor.trim() : "owner",
      // The switch of the whole optional hooks runtime. It moves only here,
      // by an explicit action of the owner: an automatic path never writes it.
      ...(typeof body.hooksEnabled === "boolean" ? { hooksEnabled: body.hooksEnabled } : {}),
      ...(typeof body.prohibitionsEnabled === "boolean" ? { prohibitionsEnabled: body.prohibitionsEnabled } : {}),
      ...(Array.isArray(disabled) ? { disabledHooks: disabled as HookKind[] } : {}),
      ...(Array.isArray(inactive) ? { inactiveHooks: inactive as HookKind[] } : {}),
      ...(typeof body.reason === "string" && body.reason.trim() ? { reason: body.reason.trim() } : {}),
    });
    if (!result.ok) {
      return sendJson(response, 400, { ok: false, code: result.code, error: result.reason });
    }
    response.setHeader("etag", result.view.etag);
    response.setHeader("cache-control", "no-store");
    return sendJson(response, 200, { ...result.view, ok: true, changed: result.changed });
  }
  if (url.pathname === "/api/hooks/activity" && request.method === "POST") {
    // What a hook did: the panel shows the last firing and the last refusal.
    let body: Record<string, unknown>;
    try {
      body = await readJson(request);
    } catch {
      return sendJson(response, 400, { ok: false, error: "Некорректное тело запроса" });
    }
    const recorded = await hooksServiceOf().recordActivity({
      hook: typeof body.hook === "string" ? body.hook : "",
      outcome: body.outcome === "refused" ? "refused" : "fired",
      ...(typeof body.reason === "string" ? { reason: body.reason } : {}),
      ...(typeof body.sessionId === "string" ? { sessionId: body.sessionId } : {}),
      ...(typeof body.harness === "string" ? { harness: body.harness } : {}),
      ...(typeof body.at === "string" ? { at: body.at } : {}),
    });
    return sendJson(response, recorded ? 200 : 400, { ok: recorded });
  }
  // The runtime switches of the harnesses: what may poll its site and what
  // may keep its hooks. A change acts on the next tick of every poller and
  // on the next run of every hook script: no restart, no redeploy.
  if (url.pathname === "/api/harness-runtime" && (request.method === "GET" || request.method === "PUT")) {
    response.setHeader("cache-control", "no-store");
    const store = harnessRuntimeSettingsStoreOf();
    const adapterList = () => [...adapters.entries()].map(([id, adapter]) => ({ id, name: adapter.name }));
    if (request.method === "GET") {
      return sendJson(response, 200, await withBrowserInventory(harnessRuntimeView(await store.read(), adapterList())));
    }
    if (!isHooksOwnerRequest(request)) {
      return sendJson(response, 403, { ok: false, error: "Настройки харнессов меняет только владелец панели." });
    }
    let body: Record<string, unknown>;
    try {
      body = await readJson(request);
    } catch (error) {
      return sendJson(response, 400, { ok: false, error: `Некорректное тело запроса: ${(error as Error).message}` });
    }
    try {
      const updated = await store.update({
        ...(typeof body.pollingEnabled === "boolean" ? { pollingEnabled: body.pollingEnabled } : {}),
        ...(typeof body.releaseOccupancyEnabled === "boolean" ? { releaseOccupancyEnabled: body.releaseOccupancyEnabled } : {}),
        ...(body.harnesses && typeof body.harnesses === "object" && !Array.isArray(body.harnesses)
          ? { harnesses: body.harnesses as Record<string, never> }
          : {}),
      }, {
        by: typeof body.actor === "string" && body.actor.trim() ? body.actor.trim() : "owner",
        reason: typeof body.reason === "string" ? body.reason.trim() : "",
      });
      return sendJson(response, 200, await withBrowserInventory(harnessRuntimeView(updated, adapterList())));
    } catch (error) {
      if (error instanceof HarnessRuntimeSettingsError) {
        return sendJson(response, 400, { ok: false, code: error.code, error: error.message });
      }
      return sendJson(response, 500, { ok: false, error: (error as Error).message });
    }
  }
  if (url.pathname === "/api/logs" && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    const rawLines = Number(url.searchParams.get("lines"));
    const lineCount = Number.isFinite(rawLines) && rawLines > 0 ? Math.min(Math.trunc(rawLines), 2000) : 400;
    const sinceRaw = url.searchParams.get("since");
    const since = typeof sinceRaw === "string" && sinceRaw.trim() && /^[0-9a-zA-Z :.\-]+$/.test(sinceRaw.trim()) ? sinceRaw.trim() : "";
    const args = ["--user-unit=agent-herder.service", "--no-pager", "-n", String(lineCount), "--output=short-iso"];
    if (since) args.push("--since", since);
    try {
      const result = await new Promise<{ stdout: string; stderr: string; err: string | null }>((resolve) => {
        execFile("/usr/bin/journalctl", args, { timeout: 8_000, maxBuffer: 4 * 1024 * 1024 }, (err, stdout, stderr) => {
          resolve({ stdout: stdout ?? "", stderr: stderr ?? "", err: err ? err.message : null });
        });
      });
      const out = result.stdout.trim();
      const logLines = out ? out.split("\n") : [];
      return sendJson(response, 200, {
        at: new Date().toISOString(),
        unit: "agent-herder.service",
        lines: logLines,
        truncated: logLines.length >= lineCount,
        since: since || undefined,
        error: result.err && !logLines.length ? result.err : undefined,
      });
    } catch (cause) {
      return sendJson(response, 500, { ok: false, error: `Логи недоступны: ${(cause as Error).message}` });
    }
  }

  if (url.pathname === "/api/autopilot/policy" && (request.method === "GET" || request.method === "PUT")) {
    if (!autopilotPolicyStore) return sendJson(response, 503, { error: "Autopilot policy store is disabled" });
    if (request.method === "GET") return sendJson(response, 200, await autopilotPolicyStore.readEffective());
    const body = await readJson(request);
    if (!body.policy || !(body.expectedRevision === null || typeof body.expectedRevision === "string")) {
      return sendJson(response, 400, { error: "policy and expectedRevision are required" });
    }
    try {
      return sendJson(response, 200, await autopilotPolicyStore.replacePolicy(body.policy as never, body.expectedRevision));
    } catch (error) {
      if (error instanceof AutopilotPolicyRevisionConflictError) {
        return sendJson(response, 409, { error: error.message, current: await autopilotPolicyStore.readEffective() });
      }
      return sendJson(response, 400, { error: (error as Error).message });
    }
  }
  const goalMatch = url.pathname.match(/^\/api\/autopilot\/goals\/([^/]+)\/([^/]+)$/);
  if (goalMatch && (request.method === "GET" || request.method === "PUT")) {
    if (!await isPanelOwnerRequest(request)) return sendJson(response, 401, { available: false, error: "Управление целью доступно владельцу выбранной сессии." });
    const body = request.method === "PUT" ? await readJson(request) : undefined;
    const harness = decodeURIComponent(goalMatch[1]);
    const sessionId = decodeURIComponent(goalMatch[2]);
    const cwd = typeof body?.cwd === "string" ? body.cwd : url.searchParams.get("cwd") || "";
    const settings = await sessionAutostartStore?.getSettings();
    const result = await autopilotGoalApi({ harness, sessionId, cwd, method: request.method, body,
      adapters, sessionStore: autopilotSessionStore, judgeModel: settings?.autopilotJudgeModel,
      kick: backgroundAutopilotStop ? (identity, goal) => backgroundAutopilotStop.submit({
        harness: identity.harness as AutopilotHarness, sessionId: identity.sessionId, cwd: identity.cwd,
        turnId: `goal:${goal.goalRevision}:control:${goal.controlEpoch}`,
      }) : undefined,
    });
    response.setHeader("cache-control", "no-store");
    return sendJson(response, result.status, result.body);
  }
  const autopilotSessionMatch = url.pathname.match(/^\/api\/autopilot\/sessions\/([^/]+)\/([^/]+)$/);
  if (autopilotSessionMatch && (request.method === "GET" || request.method === "PUT" || request.method === "DELETE")) {
    if (!autopilotSessionStore) return sendJson(response, 503, { error: "Autopilot session store is disabled" });
    const harness = decodeURIComponent(autopilotSessionMatch[1]);
    const sessionId = decodeURIComponent(autopilotSessionMatch[2]);
    if (!isAutopilotHarness(harness) || sessionId.trim().length === 0) return sendJson(response, 400, { error: "unsupported harness or empty session id" });
    const body: Record<string, unknown> = request.method === "PUT" ? await readJson(request)
      : { enabled: false, cwd: url.searchParams.get("cwd") || "/" };
    if (typeof body.enabled !== "boolean" || typeof body.cwd !== "string" || !body.cwd.trim())
      return sendJson(response, 400, { error: "enabled and cwd are required" });
    let resetNative = false;
    if (harness === "codex" && body.noticeIncident === undefined && body.noticeAttempt === undefined) {
      if (canonicalClient) {
        const authorized = request.headers.authorization
          ? !!mcpAuthToken && sameSecret(request.headers.authorization, "Bearer " + mcpAuthToken)
          : await isPanelOwnerRequest(request);
        if (!authorized) return sendJson(response, 401, { error: "Autopilot session control requires the panel owner" });
      }
      const command = request.method === "GET" ? "status" : request.method === "DELETE" ? "reset" : body.enabled ? "on" : "off";
      try {
        if (command === "on" && await getHumanStopStore().isHeld(harness, sessionId))
          return sendJson(response, 200, { harness, sessionId, enabled: false, source: "session", human_stop_held: true });
        const result = await nativeAutopilotCommand(canonicalClient, command, { harness, sessionId, cwd: body.cwd }, autopilotSessionStore, autopilotPolicyStore);
        if (result && command !== "reset") return sendJson(response, 200, result);
        resetNative = !!result;
      } catch (error) {
        return sendJson(response, 503, { error: (error as Error).message });
      }
    }
    if (request.method === "GET") {
      const record = await autopilotSessionStore.get(harness, sessionId);
      const effective = autopilotPolicyStore ? await autopilotPolicyStore.readEffective() : undefined;
      const cwd = url.searchParams.get("cwd") || record?.cwd || "/";
      const inheritedEnabled = effective
        ? effectivePolicyAllowsTarget(effective, { harness, sessionId, cwd })
        : harness === "codex";
      const goal = harness === "codex" ? await readGoalSnapshot(new GoalStore(autopilotSessionStore.stateDir), { harness, sessionId, cwd }) : undefined;
      const goalOptIn = record?.enabled !== false && goal?.armed === true;
      return sendJson(response, 200, {
        harness,
        sessionId,
        enabled: goalOptIn || (record?.enabled ?? inheritedEnabled),
        source: record?.enabled !== undefined ? "session" : effective ? "policy" : harness === "codex" ? "plugin-default" : "default",
        ...(harness === "codex" && { command_source: goalOptIn ? "goal-session" : record?.enabled !== undefined ? "session" : effective?.source,
          goal_opt_in: goalOptIn, goal_revision: goal?.goalRevision, goal_completed: goal?.completed,
          human_stop_held: await getHumanStopStore().isHeld(harness, sessionId) }),
        ...(record ? { cwd: record.cwd, updatedAt: record.updatedAt } : {}),
      });
    }
    if (request.method === "DELETE") {
      if (!resetNative) await autopilotSessionStore.delete(harness, sessionId);
      // The incident binding of this session is gone: its card must not keep
      // receiving progress from this session.
      noticeplaceHealthObserver?.stopTarget({ harness, sessionId });
      const retained = await autopilotSessionStore.get(harness, sessionId);
      const effective = autopilotPolicyStore ? await autopilotPolicyStore.readEffective() : undefined;
      const cwd = url.searchParams.get("cwd") || retained?.cwd || "/";
      return sendJson(response, 200, {
        harness,
        sessionId,
        enabled: effective ? effectivePolicyAllowsTarget(effective, { harness, sessionId, cwd }) : harness === "codex",
        source: effective ? "policy" : harness === "codex" ? "plugin-default" : "default",
      });
    }
    try {
      const previous = await autopilotSessionStore.get(harness, sessionId);
      const requested = body.noticeIncident === undefined ? undefined : parseNoticeIncident(body.noticeIncident);
      // The center states the incident binding; the selected plan of that
      // binding comes from the launch request of the same session and is
      // remembered by the store. The observer never publishes a guessed plan:
      // the center only accepts progress for the selected plan.
      const planId = requested?.planId
        ?? previous?.noticeIncident?.planId
        ?? (requested ? await launchHealthPlans?.recall(harness, sessionId) : undefined);
      const noticeIncident = requested === undefined ? undefined : { ...requested, ...(planId ? { planId } : {}) };
      const record = await autopilotSessionStore.set({ harness, sessionId, cwd: body.cwd, ...(noticeIncident === undefined ? {} : { noticeIncident }),
        ...(body.noticeAttempt === undefined ? {} : { noticeAttempt: parseNoticeAttempt(body.noticeAttempt) }) }, body.enabled);
      if (body.enabled && harness === "codex" && !record.noticeIncident && !record.noticeAttempt)
        await autopilotSessionStore.resumeGoalIfPresent(record);
      if (body.enabled && record.noticeIncident) {
        // The center armed this session for one original incident: watch it
        // until it ends and keep that incident's card truthful meanwhile.
        noticeplaceHealthObserver?.stopTarget({ harness, sessionId });
        await noticeplaceHealthObserver?.start({ harness, sessionId, cwd: body.cwd,
          binding: { ...record.noticeIncident, incidentId: record.noticeAttempt?.incidentId ?? record.noticeIncident.incidentId } });
      } else {
        // The session is not armed any more: stop watching it.
        noticeplaceHealthObserver?.stopTarget({ harness, sessionId });
      }
      return sendJson(response, 200, { ...record, source: "session" });
    } catch (error) {
      return sendJson(response, 400, { error: (error as Error).message });
    }
  }
  if (url.pathname === "/api/automation/launch-policy" && (request.method === "GET" || request.method === "PUT")) {
    if (request.method === "PUT" && hasNoticeplaceHealthBearer(request.headers.authorization)) {
      return sendJson(response, 403, { error: "Токен анализа инцидентов не разрешает менять политику запуска." });
    }
    if (!automationLaunchPolicyStore) return sendJson(response, 503, { error: "Launch policy is not configured", state: "unavailable" });
    if (request.method === "GET") {
      const loaded = await automationLaunchPolicyStore.readDocument();
      // The document identity travels with every read, so a later full write
      // can be rejected instead of overwriting a newer policy.
      response.setHeader("etag", loaded.etag);
      response.setHeader("cache-control", "no-store");
      if (loaded.kind === "valid") return sendJson(response, 200, loaded.policy);
      if (loaded.kind === "absent") return sendJson(response, 503, { error: "Launch policy is not configured", state: "absent" });
      return sendJson(response, 503, { error: "Launch policy is invalid", state: "invalid", detail: loaded.error });
    }
    try {
      const body = await readJson(request);
      validateAutomationLaunchPolicy(body);
      const header = request.headers["if-match"];
      const expected = (Array.isArray(header) ? header[0] : header)?.trim();
      if (!expected) {
        return sendJson(response, 428, {
          error: "Полное сохранение требует заголовок If-Match с версией политики, полученной при чтении.",
          state: "precondition_required",
        });
      }
      const previous = await automationLaunchPolicyStore.readDocument();
      const saved = await automationLaunchPolicyStore.replace(body, { ifMatch: expected });
      // The trail of the change is appended next to the policy. It is written
      // after the save and never blocks it.
      await appendLaunchPolicyAudit(automationLaunchPolicyStore.filePath,
        launchPolicyAuditRecord(previous.kind === "valid" ? previous.policy : undefined, saved.policy));
      response.setHeader("etag", saved.etag);
      response.setHeader("cache-control", "no-store");
      return sendJson(response, 200, saved.policy);
    } catch (error) {
      if (error instanceof LaunchPolicyConflictError) {
        return sendJson(response, 412, {
          error: "Политика запуска изменилась в другой вкладке. Ваши правки сохранены в форме и не отправлены.",
          state: "conflict",
        });
      }
      return sendJson(response, 400, { error: (error as Error).message });
    }
  }
  if (url.pathname === "/api/automation/disarm" && (request.method === "GET" || request.method === "POST")) {
    // The owner-level automation lever. The state is durable, survives a
    // restart and is confirmed across the fleet nodes, so the answer always
    // names every node and what it reported.
    const disarmStore = automationDisarmStore ?? AutomationDisarmStore.forRuntime();
    const disarmTransport = automationDisarmTransport ?? new DirectFleetDisarmTransport();
    // The state names the areas of the projects, so it is not public: the
    // read needs the same owner secret as the write. A node without a
    // configured secret fails closed for both.
    const expectedToken = configuredDisarmToken();
    if (!expectedToken) {
      return sendJson(response, 503, {
        ok: false, applied: false, records: [],
        nodes: [],
        summary: "the disarm token is not configured on this node — the lever was not moved",
        error: "AGENT_HERDER_DISARM_TOKEN is not configured on this node",
        reason: "AGENT_HERDER_DISARM_TOKEN is not configured on this node",
      });
    }
    const presented = bearerToken(request.headers.authorization);
    if (!presented || !sameSecret(presented, expectedToken)) {
      return sendJson(response, 401, {
        ok: false, applied: false, records: [],
        nodes: [],
        summary: "the disarm token is missing or wrong — the lever was not moved",
        error: "unauthorized",
        reason: "unauthorized",
      });
    }
    const stateView = (state: AutomationDisarmDocument) => ({
      ...state,
      blockedWorkKeysHuman: humanWorkKeys(state.blockedWorkKeys),
    });
    const nodeView = (nodes: FleetDisarmNodeResult[]) => nodes.map((node) => ({
      hostId: node.hostId, status: node.status, reason: node.reason ?? null,
    }));
    if (request.method === "GET") {
      // The read names the state, its revision and every node of the fleet.
      const state = await disarmStore.read();
      const etag = automationDisarmEtag(state);
      const nodes = await readFleetDisarmState({ transport: disarmTransport, state });
      response.setHeader("etag", etag);
      response.setHeader("cache-control", "no-store");
      return sendJson(response, 200, {
        ok: true,
        records: state.records,
        state: stateView(state),
        nodes: nodeView(nodes),
        summary: buildAutomationDisarmStateSummary({ records: state.records, nodes }),
        etag,
      });
    }
    let body: Record<string, unknown>;
    try {
      body = await readJson(request) as Record<string, unknown>;
    } catch (error) {
      return sendJson(response, 400, { ok: false, applied: false, error: `Некорректное тело запроса: ${(error as Error).message}`, nodes: [] });
    }
    // The secret proves who asks. The intent marker says what is asked: the
    // lever moves only for an explicit owner action.
    if (body.source !== "owner") {
      return sendJson(response, 403, {
        ok: false, applied: false, records: [],
        nodes: [],
        summary: "the request is not an explicit owner action — the lever was not moved",
        error: AUTOMATION_CANNOT_CHANGE_DISARM_REASON,
        reason: AUTOMATION_CANNOT_CHANGE_DISARM_REASON,
      });
    }
    // The revision of the state the caller read. Without it the write is
    // allowed, and the answer always carries the new revision.
    const ifMatchHeader = request.headers["if-match"];
    const ifMatch = (Array.isArray(ifMatchHeader) ? ifMatchHeader[0] : ifMatchHeader)?.trim();
    const policyRevision = await currentLaunchPolicyRevision(automationLaunchPolicyStore, disarmStore);
    let workKeys: string[] | undefined;
    if (body.workKeys !== undefined) {
      if (!Array.isArray(body.workKeys) || body.workKeys.some((key: unknown) => typeof key !== "string")) {
        return sendJson(response, 400, { ok: false, applied: false, error: "workKeys must be a list of strings", nodes: [] });
      }
      workKeys = body.workKeys as string[];
    }
    const answer = (result: {
      ok: boolean; applied: boolean; scope: string; forbidden: boolean;
      state: AutomationDisarmDocument; nodes: FleetDisarmNodeResult[]; summary: string;
    }) => {
      const etag = automationDisarmEtag(result.state);
      response.setHeader("etag", etag);
      response.setHeader("cache-control", "no-store");
      return sendJson(response, 200, {
        ok: result.ok, applied: result.applied,
        scope: result.scope, forbidden: result.forbidden,
        disarmed: result.state.disarmed,
        state: stateView(result.state),
        records: result.state.records,
        nodes: nodeView(result.nodes),
        summary: result.summary,
        etag,
      });
    };
    // The scope shape: one record per scope, and the same interface lifts a
    // prohibition as it sets one.
    if (body.scope !== undefined) {
      if (typeof body.scope !== "string" || !body.scope.trim()) {
        return sendJson(response, 400, { ok: false, applied: false, error: "scope must be * or an absolute project path", nodes: [] });
      }
      const scope = body.scope.trim();
      if (scope !== ALL_SCOPES && !isAbsolute(scope)) {
        return sendJson(response, 400, { ok: false, applied: false, error: "scope must be * or an absolute project path", nodes: [] });
      }
      if (typeof body.forbidden !== "boolean") {
        return sendJson(response, 400, { ok: false, applied: false, error: "forbidden must be a boolean", nodes: [] });
      }
      const result = await setAutomationDisarmRecord({
        scope,
        forbidden: body.forbidden,
        ...(typeof body.owner === "string" && body.owner.trim() ? { owner: body.owner.trim().slice(0, 200) } : {}),
        ...(typeof body.reason === "string" && body.reason.trim() ? { reason: body.reason.trim().slice(0, 500) } : {}),
        ...(workKeys === undefined ? {} : { workKeys }),
        ...(ifMatch ? { ifMatch } : {}),
        ...(policyRevision ? { policyRevision } : {}),
        reach: "fleet",
        source: "owner",
        store: disarmStore,
        transport: disarmTransport,
      });
      if (!result.applied && result.code === "state_conflict") {
        // The state moved under the caller: nothing was written.
        const etag = automationDisarmEtag(result.state);
        response.setHeader("etag", etag);
        response.setHeader("cache-control", "no-store");
        return sendJson(response, 412, {
          ok: false, applied: false, scope, forbidden: body.forbidden,
          records: result.state.records,
          state: stateView(result.state),
          nodes: [],
          summary: "the state changed since it was read — nothing was written",
          error: "state_conflict",
          reason: result.reason,
          etag,
        });
      }
      return answer({
        ok: result.ok, applied: result.applied, scope: result.scope, forbidden: result.forbidden,
        state: result.state, nodes: result.nodes,
        summary: buildAutomationDisarmSummary({
          applied: result.applied, disarmed: result.forbidden, nodes: result.nodes, scope: result.scope,
        }),
      });
    }
    // The earlier flat shape: the catch-all scope and the flat list of works.
    if (typeof body.disarmed !== "boolean") return sendJson(response, 400, { ok: false, applied: false, error: "disarmed must be a boolean", nodes: [] });
    const result = await setAutomationDisarm({
      disarmed: body.disarmed,
      ...(workKeys === undefined ? {} : { workKeys }),
      ...(typeof body.reason === "string" && body.reason.trim() ? { reason: body.reason.trim().slice(0, 500) } : {}),
      ...(policyRevision ? { policyRevision } : {}),
      scope: "fleet",
      source: "owner",
      store: disarmStore,
      transport: disarmTransport,
    });
    return answer({
      ok: result.ok, applied: result.applied,
      scope: ALL_SCOPES, forbidden: result.disarmed,
      state: result.state, nodes: result.nodes,
      summary: buildAutomationDisarmSummary(result),
    });
  }
  if (url.pathname === "/api/session-images" && request.method === "POST") {
    if (!sessionImages) return sendJson(response, 503, { error: "Прикрепление изображений недоступно." });
    try {
      const body = await readJson(request, 8 * 1024 * 1024);
      for (const key of ["harness", "sessionId", "fileName", "mimeType", "dataBase64"]) if (typeof body[key] !== "string") throw new Error("Некорректное изображение.");
      const harness = body.harness as string, sessionId = body.sessionId as string;
      if (!adapters.get(harness)?.controlCapabilities?.imageInput) throw new Error("Эта среда пока не принимает изображения.");
      if (!await supervisor.getSession(harness, sessionId)) return sendJson(response, 404, { error: "Чат не найден." });
      return sendJson(response, 200, await sessionImages.upload({ ...body, kind: "image" } as unknown as Parameters<SessionImageStore["upload"]>[0]));
    } catch (error) { return sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) }); }
  }
  if (url.pathname === "/api/session-files" && request.method === "POST") {
    if (!sessionImages) return sendJson(response, 503, { error: "Прикрепление файлов недоступно." });
    try {
      const body = await readJson(request, 24 * 1024 * 1024);
      for (const key of ["harness", "sessionId", "fileName", "mimeType", "dataBase64"]) if (typeof body[key] !== "string") throw new Error("Некорректный файл.");
      const harness = body.harness as string, sessionId = body.sessionId as string;
      if (!adapters.get(harness)?.controlCapabilities?.fileInput) throw new Error("Эта среда пока не принимает файлы.");
      if (!await supervisor.getSession(harness, sessionId)) return sendJson(response, 404, { error: "Чат не найден." });
      return sendJson(response, 200, await sessionImages.upload({ ...body, kind: "file" } as unknown as Parameters<SessionImageStore["upload"]>[0]));
    } catch (error) { return sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) }); }
  }
  const imageMatch = url.pathname.match(/^\/api\/(?:session-images|session-files)\/([a-f0-9]{64})$/);
  if (imageMatch && request.method === "GET") {
    try {
      const image = await sessionImages!.content(imageMatch[1]);
      response.writeHead(200, { "content-type": image.mimeType, "content-length": image.bytes.length, "cache-control": "private, max-age=86400", "x-content-type-options": "nosniff" });
      response.end(image.bytes); return;
    } catch { return sendJson(response, 404, { error: "Изображение не найдено." }); }
  }
  if (url.pathname === "/api/session-autocompact" && (request.method === "GET" || request.method === "PUT")) {
    if (!autoCompactStore || !autoCompactService) return sendJson(response, 503, { error: "Автокомпакт недоступен." });
    if (request.method === "PUT") {
      const body = await readJson(request);
      try { await autoCompactStore.updateSettings(body.settings as import("../autocontinue/auto-compact.js").AutoCompactSettings); }
      catch (error) { return sendJson(response, 400, { error: (error as Error).message }); }
    }
    const state = await autoCompactStore.read();
    return sendJson(response, 200, { settings: state.settings, supportedHarnesses: autoCompactService.supportedHarnesses(), operations: state.operations.slice(-10) });
  }
  if (url.pathname === "/api/automation/project-launch" && request.method === "POST") {
    if (!projectLaunchDispatch) return sendJson(response, 503, { error: "Project launch routing is not configured" });
    const body = await readJson(request);
    const healthAnalysis = body.purpose === NOTICEPLACE_HEALTH_PURPOSE;
    const healthBearer = hasNoticeplaceHealthBearer(request.headers.authorization);
    if (healthAnalysis && !healthBearer) return sendJson(response, 401, { error: "Для анализа инцидента нужен отдельный токен Notice Place." });
    if (healthBearer && !healthAnalysis) return sendJson(response, 403, { error: "Токен Notice Place разрешает только анализ инцидента." });
    // The center states the model of the incident execution bare (the modelID
    // alone); a route is stated as provider/model. The analysis path accepts
    // both spellings, exactly like the repair path does.
    const launchModel = healthAnalysis ? qualifyNoticeplaceHealthModel(body.model) : body.model;
    if (healthAnalysis) {
      const error = validateNoticeplaceHealthLaunch({ harness: body.harness, model: launchModel, operationId: body.operation_id });
      if (error) return sendJson(response, 400, { error });
    }
    if (!validSourceSessions(body.sourceSessions) || !validProjectLaunchSourceSessions(body.sourceSessions)) {
      return sendJson(response, 400, { error: "source session references are invalid or lack host identity" });
    }
    try {
      const result = await projectLaunchDispatch({
        ...(healthAnalysis ? { [NOTICEPLACE_HEALTH_AUTHORIZED]: true as const, incidentSessionPolicy: incidentSessionPolicy(body.incident_session_policy) } : {}),
        project: typeof body.project === "string" ? body.project : "",
        cwd: typeof body.cwd === "string" ? body.cwd : "",
        message: typeof body.message === "string" ? body.message : "",
        ...(typeof body.harness === "string" ? { harness: body.harness as HarnessType } : {}),
        ...(typeof launchModel === "string" ? { model: launchModel } : {}),
        ...(body.mode === "queue" ? { mode: "queue" as const } : {}),
        ...(typeof body.operation_id === "string" ? { operationId: body.operation_id } : {}),
        ...(typeof body.name === "string" ? { name: body.name } : {}),
        ...(Array.isArray(body.sourceSessions) ? { sourceSessions: body.sourceSessions as Array<{ harness: HarnessType; sessionId: string; hostId: string }> } : {}),
      });
      // The center states the selected health plan in the launch message; the
      // arming call of the same session carries only the incident id, so the
      // plan of that launch is remembered here.
      if (result.outcome !== "no_harness") {
        const plan = resolveLaunchHealthPlan(typeof body.message === "string" ? body.message : "")?.planId;
        if (plan && result.sessionId) await launchHealthPlans?.remember(result.harness ?? (typeof body.harness === "string" ? body.harness : ""), result.sessionId, plan);
      }
      return sendJson(response, result.outcome === "no_harness" ? 409 : 200, result);
    } catch (error) {
      return sendJson(response, 400, { error: (error as Error).message });
    }
  }
  if (url.pathname === "/api/quota-recovery/waits" && request.method === "GET") {
    const harness = url.searchParams.get("harness")?.trim();
    const sessionId = url.searchParams.get("sessionId")?.trim();
    const cwd = url.searchParams.get("cwd")?.trim();
    if (!harness || !sessionId || !cwd) return sendJson(response, 400, { error: "harness, sessionId, and cwd are required" });
    try {
      const wait = await supervisor.getQuotaRecoveryWaitStatus(harness, sessionId, cwd);
      return sendJson(response, 200, { wait });
    } catch (error) {
      return sendJson(response, 500, { error: error instanceof Error ? error.message : String(error) });
    }
  }
  if (url.pathname === "/api/native-model-route-proof" && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    const remoteAddress = request.socket.remoteAddress;
    if (remoteAddress !== "127.0.0.1" && remoteAddress !== "::1" && remoteAddress !== "::ffff:127.0.0.1") {
      return sendJson(response, 403, { error: "Route proof is available only to local harness plugins" });
    }
    const nativeModelId = url.searchParams.get("modelId")?.trim() ?? "";
    if (!nativeModelId.startsWith("omniroute/") || nativeModelId.length > 512 || /[\u0000-\u001f\u007f]/u.test(nativeModelId)) {
      return sendJson(response, 400, { error: "A fully qualified OmniRoute modelId is required" });
    }
    const adapter = adapters.get("opencode") as (HarnessAdapter & {
      resolveModelProviderLeaves?: (modelId: string) => Promise<{
        nativeHarness: string;
        nativeModelId: string;
        resolvedProviderLeaves: Array<{ providerId: string; modelId: string }>;
      } | null>;
    }) | undefined;
    if (!adapter?.resolveModelProviderLeaves) return sendJson(response, 503, { error: "OpenCode route resolver is unavailable" });
    try {
      const proof = await adapter.resolveModelProviderLeaves(nativeModelId);
      const leaves = proof?.resolvedProviderLeaves;
      if (!proof || proof.nativeHarness !== "opencode" || proof.nativeModelId !== nativeModelId
        || !Array.isArray(leaves) || leaves.length === 0 || leaves.length > 64
        || leaves.some((leaf) => !leaf || typeof leaf.providerId !== "string" || !leaf.providerId.trim()
          || typeof leaf.modelId !== "string" || !leaf.modelId.trim())) {
        return sendJson(response, 409, { error: "The complete native provider route could not be verified" });
      }
      return sendJson(response, 200, {
        nativeHarness: "opencode",
        nativeModelId,
        resolvedProviderLeaves: leaves.map(({ providerId, modelId }) => ({ providerId, modelId })),
      });
    } catch {
      return sendJson(response, 503, { error: "The complete native provider route could not be verified" });
    }
  }
  if (url.pathname === "/api/model-launch-verdict" && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    // The same origin check the neighbouring endpoints use: the panel reads the
    // verdict from the browser, and a page of another origin must not ask.
    if (request.headers["sec-fetch-site"] === "cross-site") return sendJson(response, 403, { error: "cross-site verdict read refused" });
    const origin = request.headers.origin;
    if (origin) {
      try {
        if (new URL(origin).host !== request.headers.host) return sendJson(response, 403, { error: "origin mismatch" });
      } catch {
        return sendJson(response, 403, { error: "invalid origin" });
      }
    }
    const harness = url.searchParams.get("harness")?.trim() ?? "";
    const cwd = url.searchParams.get("cwd")?.trim() ?? "";
    const modelIds = (url.searchParams.get("modelIds") ?? "")
      .split(",")
      .map((value) => value.trim())
      .filter(Boolean);
    if (!harness) return sendJson(response, 400, { error: "harness is required" });
    if (!cwd) return sendJson(response, 400, { error: "cwd is required" });
    if (modelIds.length === 0 || modelIds.length > 64) return sendJson(response, 400, { error: "modelIds must hold 1 to 64 model ids" });
    if (modelIds.some((modelId) => modelId.length > 256 || /[\u0000-\u001f\u007f]/u.test(modelId))) {
      return sendJson(response, 400, { error: "modelIds must hold clean model ids" });
    }
    // The answer holds the word of the verdict and nothing else: the provider
    // behind the route never leaves the node that holds the proof of it.
    const verdicts = await computeModelLaunchVerdicts({ harness, cwd, modelIds, adapters });
    return sendJson(response, 200, { verdicts });
  }
  if (url.pathname === "/api/human-stop/status" && request.method === "GET") {
    response.setHeader("cache-control", "no-store");
    const harness = url.searchParams.get("harness")?.trim();
    const sessionId = url.searchParams.get("sessionId")?.trim();
    if (!harness || !sessionId) return sendJson(response, 400, { error: "harness and sessionId are required" });
    if (!["opencode", "zcode", "codex", "claude", "qoder", "hermes", "fast-agent", "chatgpt", "zai", "minimax-code", "browser-chat"].includes(harness)) return sendJson(response, 400, { error: "unknown harness" });
    return sendJson(response, 200, { harness, sessionId, held: await getHumanStopStore().isHeld(harness, sessionId) });
  }
  if (url.pathname === "/api/human-stop/generated-prompt" && request.method === "POST") {
    // The digest of an automatic input of a harness.
    //
    // The hook of the runtime writes the text of its decision here, and the
    // store remembers it as an automatic input. The route only registers the
    // text: it does not release the fence and it does not hold it — that is
    // the work of `releaseHumanStop`. The state of the lever of the owner is
    // not read and not written here.
    const body = await readJson(request);
    const harness = typeof body.harness === "string" ? body.harness.trim() : "";
    const sessionId = typeof body.sessionId === "string" ? body.sessionId.trim() : "";
    const text = typeof body.text === "string" ? body.text : "";
    if (!harness || !sessionId || !text.trim()) return sendJson(response, 400, { error: "harness, sessionId and text are required" });
    await getHumanStopStore().rememberGeneratedPrompt(harness, sessionId, text);
    return sendJson(response, 200, { ok: true });
  }
  if (url.pathname === "/api/quota-recovery/operator-cohort/enroll" && request.method === "POST") {
    if (!automationLaunchPolicyStore) return sendJson(response, 503, { error: "Project launch policy is unavailable" });
    const loadedLaunchPolicy = await automationLaunchPolicyStore.load();
    if (loadedLaunchPolicy.kind !== "valid") return sendJson(response, 503, { error: "Project launch policy is not valid" });
    const body = await readJson(request);
    const authorizationId = typeof body.authorizationId === "string" ? body.authorizationId.trim() : "";
    const operatorContinuation = body.intent === "new_operator_continuation";
    if (body.intent !== undefined && !operatorContinuation) return sendJson(response, 400, { error: "unknown operator enrollment intent" });
    if (!/^[A-Za-z0-9][A-Za-z0-9._:-]{7,255}$/u.test(authorizationId)) {
      return sendJson(response, 400, { error: "authorizationId must be a stable operator enrollment ID" });
    }
    if (!Array.isArray(body.entries) || body.entries.length === 0 || body.entries.length > 64) {
      return sendJson(response, 400, { error: "entries must contain 1 to 64 exact OpenCode session selections" });
    }
    const entries: Array<OperatorCohortEnrollmentTarget | OperatorContinuationEnrollmentTarget> = [];
    const keys = new Set<string>();
    for (const value of body.entries) {
      if (!value || typeof value !== "object" || Array.isArray(value)) return sendJson(response, 400, { error: "invalid cohort entry" });
      const item = value as Record<string, unknown>;
      const sessionId = typeof item.sessionId === "string" ? item.sessionId.trim() : "";
      const cwd = typeof item.cwd === "string" ? item.cwd.trim() : "";
      if (!sessionId || sessionId.length > 512 || !cwd || cwd.length > 4096) return sendJson(response, 400, { error: "invalid exact OpenCode session selection" });
      const key = `${sessionId}\u0000${cwd}`;
      if (keys.has(key)) return sendJson(response, 400, { error: "duplicate session selection" });
      keys.add(key);
      if (operatorContinuation) {
        const prior = item.priorAccepted;
        if (!prior || typeof prior !== "object" || Array.isArray(prior)) return sendJson(response, 400, { error: "new operator continuation requires the exact prior accepted receipt" });
        const receipt = prior as Record<string, unknown>;
        if ([receipt.dispatchInputId, receipt.nativeInputMessageId].some((part) => typeof part !== "string" || !part.trim() || part.length > 512)) {
          return sendJson(response, 400, { error: "invalid prior accepted input receipt" });
        }
        entries.push({ sessionId, cwd, priorAccepted: {
          dispatchInputId: (receipt.dispatchInputId as string).trim(),
          nativeInputMessageId: (receipt.nativeInputMessageId as string).trim(),
        } });
      } else {
        const expected = item.expected;
        if (!expected || typeof expected !== "object" || Array.isArray(expected)) return sendJson(response, 400, { error: "each entry requires exact expected native terminal identity" });
        const identity = expected as Record<string, unknown>;
        if ([identity.nativeTurnId, identity.assistantMessageId, identity.providerId, identity.modelId].some((part) => typeof part !== "string" || !part.trim() || part.length > 512)
          || !(typeof identity.completedAt === "string" || typeof identity.completedAt === "number")) {
          return sendJson(response, 400, { error: "invalid exact terminal identity in cohort entry" });
        }
        const completedAtDate = new Date(identity.completedAt as string | number);
        if (!Number.isFinite(completedAtDate.getTime())) return sendJson(response, 400, { error: "invalid terminal completion time" });
        entries.push({ sessionId, cwd, expected: {
          nativeTurnId: (identity.nativeTurnId as string).trim(),
          assistantMessageId: (identity.assistantMessageId as string).trim(),
          providerId: (identity.providerId as string).trim(),
          modelId: (identity.modelId as string).trim(),
          completedAt: completedAtDate.toISOString(),
        } });
      }
    }
    const results = [];
    for (const entry of entries) {
      const route = findProjectRoute(loadedLaunchPolicy.policy, entry.cwd);
      const configuredFallbacks = loadedLaunchPolicy.policy.fallbackModels?.opencode ?? [];
      if (route && !route.harnesses.includes("opencode")) {
        results.push({ sessionId: entry.sessionId, outcome: "ineligible" as const, reason: "project_policy_disallows_opencode" });
        continue;
      }
      if (!configuredFallbacks.length) {
        results.push({ sessionId: entry.sessionId, outcome: "ineligible" as const, reason: "project_policy_has_no_configured_fallback" });
        continue;
      }
      results.push(operatorContinuation
        ? await supervisor.enrollOperatorContinuationEntry(authorizationId, entry as OperatorContinuationEnrollmentTarget)
        : await supervisor.enrollOperatorCohortEntry(authorizationId, entry as OperatorCohortEnrollmentTarget));
    }
    const enrolled = results.filter((result) => result.outcome === "enrolled" || result.outcome === "already_enrolled").length;
    return sendJson(response, enrolled === results.length ? 200 : 207, {
      authorizationId,
      ...(operatorContinuation ? { intent: "new_operator_continuation" } : {}),
      selected: results.length,
      enrolled,
      results,
    });
  }
  if (url.pathname === "/api/session-autostart" && (request.method === "GET" || request.method === "PUT")) {
    if (!sessionAutostartStore) return sendJson(response, 503, { error: "Session autostart settings are disabled" });
    if (request.method === "GET") return sendJson(response, 200, await sessionAutostartStore.getSettings());
    const body = await readJson(request);
    if (body.pinActiveSessions !== undefined || body.rolloverExpiredCache !== undefined || body.movePinnedOnRollover !== undefined || body.inventoryWindowHours !== undefined || body.evidenceMessageCount !== undefined || body.watchdogEnabled !== undefined || body.watchdogIntervalSeconds !== undefined || body.stalledTurnMinutes !== undefined || body.judgeModel !== undefined || body.autopilotJudgeModel !== undefined || body.recoverOnFailure !== undefined || body.recoverOnDisconnect !== undefined) {
      if (typeof body.enabled !== "boolean" || typeof body.pinActiveSessions !== "boolean" || typeof body.rolloverExpiredCache !== "boolean" || typeof body.movePinnedOnRollover !== "boolean" || typeof body.inventoryWindowHours !== "number" || typeof body.evidenceMessageCount !== "number" || typeof body.watchdogEnabled !== "boolean" || typeof body.watchdogIntervalSeconds !== "number" || typeof body.stalledTurnMinutes !== "number" || typeof body.judgeModel !== "string" || typeof body.autopilotJudgeModel !== "string") {
        return sendJson(response, 400, { error: "all autocontinue runtime settings are required" });
      }
      if ((body.recoverOnFailure !== undefined && typeof body.recoverOnFailure !== "boolean") || (body.recoverOnDisconnect !== undefined && typeof body.recoverOnDisconnect !== "boolean")) {
        return sendJson(response, 400, { error: "autocontinue recovery settings must be boolean" });
      }
      if (body.waitForQuota !== undefined && typeof body.waitForQuota !== "boolean") return sendJson(response, 400, { error: "waitForQuota must be a boolean" });
      if (body.fallbackForQuota !== undefined && typeof body.fallbackForQuota !== "boolean") return sendJson(response, 400, { error: "fallbackForQuota must be a boolean" });
      try {
        const saved = await sessionAutostartStore.setRuntimeSettings({
          enabled: body.enabled,
          waitForQuota: body.waitForQuota,
          fallbackForQuota: body.fallbackForQuota,
          pinActiveSessions: body.pinActiveSessions,
          rolloverExpiredCache: body.rolloverExpiredCache,
          movePinnedOnRollover: body.movePinnedOnRollover,
          inventoryWindowHours: body.inventoryWindowHours,
          evidenceMessageCount: body.evidenceMessageCount,
          watchdogEnabled: body.watchdogEnabled,
          watchdogIntervalSeconds: body.watchdogIntervalSeconds,
          stalledTurnMinutes: body.stalledTurnMinutes,
          judgeModel: body.judgeModel,
          autopilotJudgeModel: body.autopilotJudgeModel,
          recoverOnFailure: body.recoverOnFailure,
          recoverOnDisconnect: body.recoverOnDisconnect,
        });
        await supervisor.reconcileQuotaRecoverySettings();
        return sendJson(response, 200, { ...saved, source: "persisted" });
      } catch (error) {
        return sendJson(response, 400, { error: (error as Error).message });
      }
    }
    if ((body.enabled !== undefined && typeof body.enabled !== "boolean")
      || (body.waitForQuota !== undefined && typeof body.waitForQuota !== "boolean")
      || (body.fallbackForQuota !== undefined && typeof body.fallbackForQuota !== "boolean")) {
      return sendJson(response, 400, { error: "enabled and waitForQuota must be booleans" });
    }
    if (body.enabled === undefined && body.waitForQuota === undefined && body.fallbackForQuota === undefined) return sendJson(response, 400, { error: "enabled or waitForQuota is required" });
    const saved = await sessionAutostartStore.setGlobalOptions({ enabled: body.enabled, waitForQuota: body.waitForQuota, fallbackForQuota: body.fallbackForQuota });
    await supervisor.reconcileQuotaRecoverySettings();
    return sendJson(response, 200, { ...saved, source: "persisted" });
  }
  const autostartHarnessMatch = url.pathname.match(/^\/api\/session-autostart\/harnesses\/([^/]+)$/);
  if (autostartHarnessMatch && (request.method === "GET" || request.method === "PUT" || request.method === "DELETE")) {
    if (!sessionAutostartStore) return sendJson(response, 503, { error: "Session autostart settings are disabled" });
    const harness = decodeURIComponent(autostartHarnessMatch[1]);
    try {
      if (request.method === "GET") return sendJson(response, 200, { harness, ...await sessionAutostartStore.getHarnessEffective(harness) });
      if (request.method === "DELETE") {
        await sessionAutostartStore.deleteHarness(harness);
        await supervisor.reconcileQuotaRecoverySettings();
        return sendJson(response, 200, { harness, ...await sessionAutostartStore.getHarnessEffective(harness) });
      }
      const body = await readJson(request);
      const hasEnabled = body.enabled !== undefined;
      const hasQuota = Object.hasOwn(body, "waitForQuota");
      const hasFallback = Object.hasOwn(body, "fallbackForQuota");
      if (hasFallback && body.fallbackForQuota !== null && typeof body.fallbackForQuota !== "boolean") return sendJson(response, 400, {error: "fallbackForQuota must be a boolean or null"});
      if (hasFallback && !hasQuota) return sendJson(response, 400, {error: "waitForQuota is required with fallbackForQuota"});
      if (!hasEnabled && !hasQuota) return sendJson(response, 400, { error: "enabled or waitForQuota is required" });
      if (hasEnabled && typeof body.enabled !== "boolean") return sendJson(response, 400, { error: "enabled must be a boolean" });
      if (hasQuota && body.waitForQuota !== null && typeof body.waitForQuota !== "boolean") return sendJson(response, 400, { error: "waitForQuota must be a boolean or null" });
      if (hasEnabled) await sessionAutostartStore.setHarness(harness, body.enabled as boolean);
      if (hasQuota) await sessionAutostartStore.setHarnessWaitForQuota(harness, body.waitForQuota as boolean | null, new Date(), body.fallbackForQuota as boolean | null | undefined);
      await supervisor.reconcileQuotaRecoverySettings();
      return sendJson(response, 200, { harness, ...await sessionAutostartStore.getHarnessEffective(harness) });
    } catch (error) {
      return sendJson(response, 400, { error: (error as Error).message });
    }
  }
  const autostartSessionMatch = url.pathname.match(/^\/api\/session-autostart\/sessions\/([^/]+)\/([^/]+)$/);
  if (autostartSessionMatch && (request.method === "GET" || request.method === "PUT" || request.method === "DELETE")) {
    if (!sessionAutostartStore) return sendJson(response, 503, { error: "Session autostart settings are disabled" });
    const harness = decodeURIComponent(autostartSessionMatch[1]);
    const sessionId = decodeURIComponent(autostartSessionMatch[2]);
    const cwd = url.searchParams.get("cwd") || "/";
    try {
      if (request.method === "GET") return sendJson(response, 200, { harness, sessionId, ...await sessionAutostartStore.getEffective(harness, sessionId, cwd) });
      if (request.method === "DELETE") {
        await sessionAutostartStore.deleteSession(harness, sessionId);
        await supervisor.reconcileQuotaRecoverySettings();
        return sendJson(response, 200, { harness, sessionId, ...await sessionAutostartStore.getEffective(harness, sessionId, cwd) });
      }
      const body = await readJson(request);
      const hasEnabled = body.enabled !== undefined;
      const hasQuota = Object.hasOwn(body, "waitForQuota");
      const hasFallback = Object.hasOwn(body, "fallbackForQuota");
      if (hasFallback && body.fallbackForQuota !== null && typeof body.fallbackForQuota !== "boolean") return sendJson(response, 400, {error: "fallbackForQuota must be a boolean or null"});
      if (hasFallback && !hasQuota) return sendJson(response, 400, {error: "waitForQuota is required with fallbackForQuota"});
      if ((!hasEnabled && !hasQuota) || typeof body.cwd !== "string" || !body.cwd.trim()) return sendJson(response, 400, { error: "enabled or waitForQuota and cwd are required" });
      if (hasEnabled && typeof body.enabled !== "boolean") return sendJson(response, 400, { error: "enabled must be a boolean" });
      if (hasQuota && body.waitForQuota !== null && typeof body.waitForQuota !== "boolean") return sendJson(response, 400, { error: "waitForQuota must be a boolean or null" });
      if (hasEnabled) await sessionAutostartStore.setSession({ harness, sessionId, cwd: body.cwd, ...(body.noticeIncident === undefined ? {} : { noticeIncident: body.noticeIncident }) }, body.enabled as boolean);
      if (hasQuota) await sessionAutostartStore.setSessionWaitForQuota({ harness, sessionId, cwd: body.cwd }, body.waitForQuota as boolean | null, new Date(), body.fallbackForQuota as boolean | null | undefined);
      await supervisor.reconcileQuotaRecoverySettings();
      return sendJson(response, 200, { harness, sessionId, ...await sessionAutostartStore.getEffective(harness, sessionId, body.cwd) });
    } catch (error) {
      return sendJson(response, 400, { error: (error as Error).message });
    }
  }
  if (request.method === "GET" && url.pathname === "/api/autopilot/overview") {
    const policy = autopilotPolicyStore ? await autopilotPolicyStore.readEffective() : null;
    const sessions = autopilotSessionStore ? await autopilotSessionStore.list() : [];
    response.setHeader("cache-control", "no-store");
    return sendJson(response, 200, {
      global: Boolean(policy?.policy?.enabled),
      harnesses: Array.isArray(policy?.policy?.harnesses) ? [...policy.policy.harnesses] : [],
      sessions: sessions
        .filter((s) => s.enabled === true)
        .map((s) => ({ harness: s.harness, sessionId: s.sessionId })),
    });
  }
  if (request.method === "GET" && url.pathname === "/api/autopilot/choices") {
    if (!choiceRegistry) return sendJson(response, 503, { error: "Choice registry is disabled" });
    const status = url.searchParams.get("status") || "pending";
    if (status !== "pending") return sendJson(response, 400, { error: "status must be pending" });
    const records = await choiceRegistry.list({ status: "pending" });
    // A forgotten manual choice must not keep a stopped session pinned in the
    // active dashboard forever. Keep the durable registry intact, but only
    // project recent pending choices into the web UI.
    const staleChoiceCutoffMs = Date.now() - 24 * 60 * 60 * 1000;
    const visibleRecords = records.filter((record) => {
      const createdAt = Date.parse(record.createdAt);
      return Number.isFinite(createdAt) && createdAt >= staleChoiceCutoffMs;
    });
    return sendJson(response, 200, {
      choices: visibleRecords.map((record) => ({
        requestId: record.requestId,
        sessionId: record.sessionId,
        harness: record.harness ?? "codex",
        cwd: record.cwd,
        status: record.status,
        createdAt: record.createdAt,
        choices: record.choices.map(({ choiceId, label }) => ({ choiceId, label })),
      })),
    });
  }
  const internalChoiceSelection = url.pathname === "/internal/autopilot/choices/select";
  const webChoiceSelection = url.pathname === "/api/autopilot/choices/select";
  if (request.method === "POST" && (internalChoiceSelection || webChoiceSelection)) {
    if (!choiceRegistry) return sendJson(response, 503, { error: "Choice registry is disabled" });
    if (internalChoiceSelection && mcpAuthToken && !sameSecret(request.headers.authorization, `Bearer ${mcpAuthToken}`)) return sendJson(response, 401, { error: "unauthorized" });
    const body = await readJson(request);
    if (!isUuid(body.request_id) || typeof body.choice_id !== "string" || body.choice_id.trim() === "") return sendJson(response, 400, { error: "request_id and choice_id are required" });
    const claimed = await choiceRegistry.claimForResume(body.request_id, body.choice_id);
    const pending = claimed.record;
    if (pending.harness === "hermes" && pending.choiceId === body.choice_id) {
      if (pending.status === "claimed") {
        const resumed = await choiceRegistry.markResumed(pending.requestId, pending.choiceId);
        return sendJson(response, 202, { request_id: resumed.requestId, status: resumed.status, choice_id: resumed.choiceId, session_id: resumed.sessionId, resumed: true, transport: "hermes-plugin" });
      }
      return sendJson(response, 202, { request_id: pending.requestId, status: pending.status, choice_id: pending.choiceId, session_id: pending.sessionId, resumed: pending.status === "resumed", duplicate: !claimed.claimed, transport: "hermes-plugin" });
    }
    if (!claimed.claimed) {
      if (
        pending.status === "claimed" &&
        pending.choiceId === body.choice_id &&
        pending.nextGoal &&
        pending.idempotencyKey
      ) {
        const resumeRequest = buildChoiceResumeRequest(pending);
        if (pending.resumeReceipt?.status === "accepted") {
          const resumed = await choiceRegistry.markResumed(pending.requestId, pending.choiceId);
          return sendJson(response, 202, { request_id: resumed.requestId, status: resumed.status, choice_id: resumed.choiceId, session_id: resumed.sessionId, resumed: true, recovered: true, transport: "agent-resume" });
        }
        try {
          const client = new AgentResumeClient();
          const receipt = await (choiceQuery ?? ((input) => client.queryReceipt(input)))(resumeRequest);
          return completeManualChoiceResume(response, choiceRegistry, pending, receipt, true);
        } catch (error) {
          return sendJson(response, 502, { request_id: pending.requestId, status: pending.status, choice_id: pending.choiceId, session_id: pending.sessionId, resumed: false, duplicate: true, error: `Agent Resume receipt query failed: ${(error as Error).message}` });
        }
      }
      return sendJson(response, 202, {
        request_id: pending.requestId,
        status: pending.status,
        choice_id: pending.choiceId,
        session_id: pending.sessionId,
        resumed: false,
        duplicate: true,
      });
    }
    if (pending.sessionId.length === 0 || !pending.nextGoal) return sendJson(response, 409, { error: "choice has no resumable goal" });
    const resumeRequest = buildChoiceResumeRequest(pending);
    try {
      const receipt = await (choiceManualResume ?? ((input) => resumeSelectedTarget(input, supervisor, "human")))(resumeRequest);
      return completeManualChoiceResume(response, choiceRegistry, pending, receipt, false);
    } catch (error) {
      return sendJson(response, 502, { request_id: pending.requestId, status: pending.status, choice_id: pending.choiceId, session_id: pending.sessionId, resumed: false, error: `Agent Resume invocation failed: ${(error as Error).message}` });
    }
  }
  if (url.pathname === "/api/models" && request.method === "GET") {
    const harness = url.searchParams.get("harness")?.trim();
    if (!harness) return sendJson(response, 400, { error: "harness is required" });
    try {
      return sendJson(response, 200, await supervisor.getModels(harness));
    } catch (error) {
      return sendJson(response, 404, { error: (error as Error).message });
    }
  }
  if (url.pathname === "/api/adapters" && request.method === "GET") {
    if (!adapterRegistry) return sendJson(response, 503, { error: "Adapter registry is disabled" });
    return sendJson(response, 200, { adapters: adapterRegistry.list(), eventSources: supervisor.getEventSources() });
  }
  if (url.pathname === "/api/adapters/events" && request.method === "GET") {
    return sendJson(response, 200, { eventSources: supervisor.getEventSources() });
  }
  const adapterMatch = url.pathname.match(/^\/api\/adapters\/([^/]+)$/);
  if (adapterMatch && request.method === "POST") {
    if (!adapterRegistry) return sendJson(response, 503, { error: "Adapter registry is disabled" });
    const body = await readJson(request);
    if (typeof body.enabled !== "boolean") return sendJson(response, 400, { error: "enabled must be boolean" });
    try {
      const adapter = await adapterRegistry.setEnabled(decodeURIComponent(adapterMatch[1]), body.enabled);
      return sendJson(response, 200, { adapter });
    } catch (error) {
      return sendJson(response, 404, { error: (error as Error).message });
    }
  }
  if (url.pathname === "/mcp" || url.pathname === CANONICAL_RUNTIME_STATUS_PATH || url.pathname === LOCAL_RECOVERY_WAIT_PATH) {
    const authorization = request.headers.authorization;
    let authenticatedToken: string | undefined;
    let oauthPrincipal: Awaited<ReturnType<ReturnType<typeof getDefaultMcpOAuthTokenStore>["verifyAccessToken"]>>;
    if (mcpAuthToken && sameSecret(authorization, `Bearer ${mcpAuthToken}`)) authenticatedToken = mcpAuthToken;
    const bearer = typeof authorization === "string" ? authorization.match(/^Bearer\s+(\S+)$/i)?.[1] : undefined;
    if (!authenticatedToken && bearer) {
      const issued = await getDefaultMcpClientTokenStore().verifyToken(bearer);
      if (issued) authenticatedToken = `issued-client:${issued.id}`;
      if (!authenticatedToken) oauthPrincipal = await (mcpOAuthTokenStore ?? getDefaultMcpOAuthTokenStore()).verifyAccessToken(bearer, {
        issuer: MCP_OAUTH_ISSUER, audience: MCP_OAUTH_RESOURCE, requiredScope: MCP_OAUTH_OWNER_SCOPE,
      });
    }
    const ownerLoopback = !authorization && !mcpAuthToken && allowOwnerLoopbackMcp && isOwnerLoopbackMcpRequest(request);
    if (!authenticatedToken && !oauthPrincipal && !ownerLoopback) {
      response.setHeader("WWW-Authenticate", `Bearer resource_metadata="${MCP_OAUTH_PRM_URL}", scope="${MCP_OAUTH_OWNER_SCOPE}"`);
      response.setHeader("Cache-Control", "no-store");
      return sendJson(response, 401, { error: "unauthorized" });
    }
    if (url.pathname === CANONICAL_RUNTIME_STATUS_PATH || url.pathname === LOCAL_RECOVERY_WAIT_PATH) {
      response.setHeader("Cache-Control", "no-store");
      response.setHeader("X-Content-Type-Options", "nosniff");
      if (request.method !== "GET") {
        response.setHeader("Allow", "GET");
        return sendJson(response, 405, { error: "method_not_allowed" });
      }
      try {
        const query = parseCanonicalRuntimeStatusRequest(url.searchParams);
        if (url.pathname === LOCAL_RECOVERY_WAIT_PATH) {
          if (!query.probe) return sendJson(response, 400, { error: "invalid_runtime_probe" });
          return sendJson(response, 200, { challenge: query.challenge, pid: process.pid,
            decision: await observeInstalledRecoveryWait(query.probe) });
        }
        if (!canonicalRuntimeStatus) throw new CanonicalRuntimeStatusError("canonical_runtime_unavailable");
        return sendJson(response, 200, await canonicalRuntimeStatus.observe(query));
      } catch (error) {
        if (error instanceof CanonicalRuntimeStatusError) return sendJson(response, error.status, {
          error: error.code, ...(error.diagnostic ? { diagnostic: error.diagnostic } : {}),
        });
        return sendJson(response, 503, { error: "canonical_runtime_unavailable" });
      }
    }
    if (!["GET", "POST", "DELETE"].includes(request.method ?? "")) {
      response.setHeader("Allow", "GET, POST, DELETE");
      return sendJson(response, 405, { error: "method_not_allowed" });
    }
    if (!mcpNodeHandler) return sendJson(response, 503, { error: "MCP HTTP transport is disabled" });
    // Propagate only the validated bearer or the local owner-loopback boundary
    // as transport context. Tool JSON cannot create this principal.
    if (authenticatedToken) {
      (request as IncomingMessage & { auth?: { token: string; clientId: string; scopes: string[] } }).auth = {
        token: authenticatedToken,
        clientId: TRUSTED_MESH_MCP_CLIENT_ID,
        scopes: [TRUSTED_MESH_MCP_SCOPE],
      };
    } else if (oauthPrincipal) {
      // A validated OAuth grant represents the same existing owner authority as
      // an issued owner Bearer token; never pass the bearer secret downstream.
      (request as IncomingMessage & { auth?: { token: string; clientId: string; scopes: string[] } }).auth = {
        token: `oauth-owner:${oauthPrincipal.clientId}:${oauthPrincipal.expiresAt}`,
        clientId: TRUSTED_MESH_MCP_CLIENT_ID,
        scopes: [TRUSTED_MESH_MCP_SCOPE],
      };
    } else if (ownerLoopback) {
      // Managed server-100 owner clients use the documented loopback MCP URL
      // without a second bearer. Derive the same narrowly scoped identity from
      // the accepted local socket/Host boundary, never from tool arguments.
      (request as IncomingMessage & { auth?: { token: string; clientId: string; scopes: string[] } }).auth = {
        token: "owner-loopback-mcp",
        clientId: TRUSTED_MESH_MCP_CLIENT_ID,
        scopes: [TRUSTED_MESH_MCP_SCOPE],
      };
    }
    await mcpNodeHandler(request, response);
    return;
  }
  if (request.method === "POST" && url.pathname === "/internal/human-requests") {
    if (!humanRequests) return sendJson(response, 503, { error: "Human Request registry is disabled" });
    const body = await readJson(request);
    try {
      // One question binding for exactly one Notice Ask card. Herder never sends
      // a second card of its own.
      const binding = await askHuman(humanRequests, {
        kind: body.kind === "secret" ? "secret" : "user",
        target: await verifiedQuestionTarget(body, adapters),
        ...(typeof body.message === "string" ? { message: body.message } : {}),
        ...(Array.isArray(body.choices) ? { choices: body.choices as Array<{ choiceId: string; label: string }> } : {}),
        ...(typeof body.context_ref === "string" ? { contextRef: body.context_ref } : {}),
      });
      const { record, ...question } = binding;
      return sendJson(response, 201, {
        ...question,
        status: record.status,
        continuation: record.continuation,
      });
    } catch (error) {
      const reason = (error as Error).message;
      if (/not found|is not in/.test(reason)) return sendJson(response, 404, { error: reason });
      // The native session exists; a malformed question is a bad request.
      return sendJson(response, 400, { error: reason });
    }
  }
  if (request.method === "POST" && url.pathname === "/internal/human-requests/cancel") {
    if (!humanRequests) return sendJson(response, 503, { error: "Human Request registry is disabled" });
    const body = await readJson(request);
    if (typeof body.request_id !== "string" || body.request_id.length === 0) {
      return sendJson(response, 400, { error: "request_id is required" });
    }
    // An explicit reason is required: a bound question must not be withdrawn
    // casually, and the reason is the audit record of why it went away.
    if (typeof body.reason !== "string" || body.reason.trim().length === 0) {
      return sendJson(response, 400, { error: "reason is required to cancel a bound question" });
    }
    try {
      // An expired or withdrawn question must not hold its session behind the
      // pending-question gate forever. Cancelling resumes nothing.
      const record = await humanRequests.cancel(body.request_id, body.reason);
      return sendJson(response, 200, { request_id: record.requestId, status: record.status, continuation: record.continuation });
    } catch (error) {
      const reason = (error as Error).message;
      return sendJson(response, /not found/.test(reason) ? 404 : 409, { error: reason });
    }
  }
  if (request.method === "POST" && (url.pathname === "/internal/human-requests/sss-completion" || url.pathname === "/internal/human-requests/ask-user-completion")) {
    if (!humanRequests) return sendJson(response, 503, { error: "Human Request registry is disabled" });
    const body = await readJson(request);
    const expectedKind = url.pathname.endsWith("sss-completion") ? "secret" : "user";
    const expectedEvent = expectedKind === "secret" ? "sss.secret_input.completed" : "ask.user.completed";
    if (body.event !== expectedEvent || body.event_version !== 1 || body.status !== "completed" ||
      !isUuid(body.request_id) || !isOpaqueHumanResultRef(body.result_ref)) {
      return sendJson(response, 400, { error: "invalid opaque human-request completion event" });
    }
    const pending = await humanRequests.get(body.request_id);
    if (!pending || pending.kind !== expectedKind) {
      return sendJson(response, 409, { error: "completion does not match the pending human request kind" });
    }
    if (hasAsyncUserInputContextRef(pending.contextRef)) {
      const target = parseAsyncUserInputContextRef(pending.contextRef);
      const adapter = target && adapters.get(target.harness);
      if (!target || expectedKind !== "user") return sendJson(response, 409, { error: "typed async question binding is invalid" });
      if (!adapter) return sendJson(response, 503, { request_id: pending.requestId, status: "pending", retry: true, error: "native harness is unavailable" });
      try {
        const outcome = await completeAsyncUserInputNotice(humanRequests, pending, adapter,
          humanResume ?? ((input) => resumeSelectedTarget(input, supervisor, "human", true)), { fetchImpl: noticeAnswerFetch ?? fetch });
        if (outcome.pending) return sendJson(response, 503, { request_id: pending.requestId, status: outcome.record.status, retry: true, continuation: "async_user_input" });
        return sendJson(response, outcome.record.status === "resumed" ? 202 : 502, {
          request_id: pending.requestId, status: outcome.record.status, continuation: "async_user_input", duplicate: !outcome.admitted, retry: false,
        });
      } catch {
        return sendJson(response, 503, { request_id: pending.requestId, status: "pending", retry: true, error: "canonical async question answers are not available" });
      }
    }
    if (hasNativeUserInputContextRef(pending.contextRef)) {
      const target = parseNativeUserInputContextRef(pending.contextRef);
      const adapter = target && adapters.get(target.harness);
      if (!target || expectedKind !== "user") return sendJson(response, 409, { error: "typed native question binding is invalid" });
      if (!adapter) return sendJson(response, 503, { request_id: pending.requestId, status: "pending", retry: true, error: "native harness is unavailable" });
      try {
        const outcome = await completeNativeUserInputNotice(humanRequests, pending, adapter, { fetchImpl: noticeAnswerFetch ?? fetch });
        if (outcome.pending) return sendJson(response, 503, { request_id: pending.requestId, status: outcome.record.status, retry: true, continuation: "native_user_input" });
        return sendJson(response, outcome.record.status === "resumed" ? 202 : 502, {
          request_id: pending.requestId, status: outcome.record.status, continuation: "native_user_input",
          duplicate: !outcome.admitted, retry: false,
        });
      } catch {
        return sendJson(response, 503, { request_id: pending.requestId, status: "pending", retry: true, error: "canonical native question answers are not available" });
      }
    }
    if (hasPermissionReplyContextRef(pending.contextRef)) {
      const target = parsePermissionReplyContextRef(pending.contextRef);
      if (!target || expectedKind !== "user") return sendJson(response, 409, { error: "typed permission request binding is invalid" });
      let answer: Awaited<ReturnType<typeof readCanonicalNoticePermissionAnswer>>;
      try { answer = await readCanonicalNoticePermissionAnswer(pending, noticeAnswerFetch ?? fetch); }
      catch { return sendJson(response, 503, { request_id: pending.requestId, status: "pending", retry: true, error: "canonical human answer is not available" }); }
      let admission: Awaited<ReturnType<HumanRequestRegistry["admitResume"]>>;
      try {
        admission = await humanRequests.admitResume(pending.requestId, { resultRef: answer.resultRef, resolutionRef: answer.resultRef });
      } catch (error) {
        if (error instanceof HumanRequestLockUnavailableError) {
          return sendJson(response, 409, { request_id: pending.requestId, status: "pending", retry: true, error: error.message });
        }
        throw error;
      }
      if (!admission.admitted) {
        if (admission.record.status === "resumed") {
          return sendJson(response, 202, { request_id: pending.requestId, status: "resumed", continuation: "permission_reply", duplicate: true });
        }
        if (admission.record.status === "resume_failed") {
          return sendJson(response, 502, { request_id: pending.requestId, status: "resume_failed", continuation: "permission_reply", retry: false });
        }
        return sendJson(response, 202, { request_id: pending.requestId, status: admission.record.status, continuation: "permission_reply", in_flight: true });
      }
      const adapter = adapters.get(target.harness);
      const result = adapter
        ? await respondToNativePermission(adapter, target.harness, target.sessionId, target.permissionRequestId, answer.answer, false, target.hostId)
        : { ok: false, error: "native harness is unavailable" };
      const attemptId = admission.record.attemptId;
      if (!attemptId) return sendJson(response, 502, { request_id: pending.requestId, status: "resume_failed", continuation: "permission_reply", retry: false });
      if (result.ok) {
        const completed = await humanRequests.completeResume(pending.requestId, { attemptId, receipt: `agent-herder:permission-reply:${answer.answer}` });
        return sendJson(response, 202, { request_id: pending.requestId, status: completed.status, continuation: "permission_reply" });
      }
      const failed = await humanRequests.failResume(pending.requestId, { attemptId, receipt: "agent-herder:permission-reply:unproven", retryable: false });
      return sendJson(response, 502, { request_id: pending.requestId, status: failed.status, continuation: "permission_reply", retry: false });
    }
    // One durable admission owns the only native resume of this answer. A repeated
    // provider callback, a concurrent duplicate and a service restart all read the
    // same attempt and idempotency key instead of launching the session again.
    let outcome: Awaited<ReturnType<typeof resumeHumanRequestOnce>>;
    try {
      // The Notice completion marks the request before any admission, so the
      // resumed session reads the answer from Notice whichever path admits it.
      if (url.pathname === "/internal/human-requests/ask-user-completion") await humanRequests.markNoticeCompletion(pending.requestId);
      outcome = await resumeHumanRequestOnce({
        registry: humanRequests,
        requestId: body.request_id,
        resultRef: body.result_ref,
        ...(boundedHumanAnswer(body.answer) ? { answer: boundedHumanAnswer(body.answer) } : {}),
        // The same canonical human transport as the native MCP resolve: one
        // answer, one bound session, one explicit-stop fence.
        resume: humanResume ?? ((input) => resumeSelectedTarget(input, supervisor, "human", true)),
        queryReceipt: choiceQuery ?? ((input) => boundResumeReceiptQuery(input, adapters)),
        dependencies: {
          admitResume: (id, input) => humanRequests.admitResume(id, input),
          completeResume: (id, input) => humanRequests.completeResume(id, input),
          failResume: (id, input) => humanRequests.failResume(id, input),
          ...(humanRequestJoin ? { invalidateResumeWaits: humanRequestJoin } : {}),
        },
      });
    } catch (error) {
      // A busy lock is a deferral, not a failed answer: the provider may retry.
      if (error instanceof HumanRequestLockUnavailableError) {
        return sendJson(response, 409, { request_id: body.request_id, status: "pending", retry: true, error: error.message });
      }
      throw error;
    }
    if (outcome.status === "unsupported_target") {
      return sendJson(response, 422, { request_id: outcome.record.requestId, status: outcome.record.status });
    }
    if (outcome.status === "resume_failed") {
      return sendJson(response, 502, { request_id: outcome.record.requestId, status: outcome.record.status, continuation: outcome.record.continuation, reason: outcome.receipt, retry: outcome.retry });
    }
    return sendJson(response, 202, {
      request_id: outcome.record.requestId,
      status: outcome.record.status,
      continuation: outcome.record.continuation,
      ...(outcome.status === "in_flight" ? { in_flight: true, idempotency_key: outcome.idempotencyKey } : {}),
    });
  }
  if (request.method === "GET" && url.pathname === "/") {
    const html = await readFile(htmlPath, "utf8");
    // The shell of the panel names the bundle of the current release. A
    // cached shell keeps an old bundle alive in the browser, and an old
    // bundle asks for the whole history of the mesh. The shell is never
    // cached; the assets keep their own hash and their own cache.
    response.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
    response.end(html);
    return;
  }
  if (request.method === "GET" && url.pathname.startsWith("/assets/")) {
    const assetPath = normalize(join(webRoot, url.pathname));
    if (!assetPath.startsWith(`${webRoot}/`)) {
      sendJson(response, 400, { error: "invalid asset path" });
      return;
    }
    try {
      const asset = await readFile(assetPath);
      response.writeHead(200, { "content-type": contentTypeFor(assetPath), "cache-control": "public, max-age=31536000, immutable" });
      response.end(asset);
    } catch {
      sendJson(response, 404, { error: "asset not found" });
    }
    return;
  }
  if (request.method === "GET" && url.pathname === "/api/fs/dirs") {
    const raw = url.searchParams.get("path") ?? "";
    if (raw.length > 4096 || raw.includes("\0")) return sendJson(response, 400, { error: "invalid path" });
    const expanded = raw === "~" || raw.startsWith("~/") ? `/home/roomhacker${raw.slice(1)}` : raw;
    const candidate = expanded || "/home/roomhacker";
    if (!isAbsolute(candidate)) return sendJson(response, 400, { error: "path must be absolute" });
    const endsWithSlash = candidate.endsWith(sep);
    const parent = resolve(endsWithSlash ? candidate : dirname(candidate));
    const prefix = endsWithSlash ? "" : basename(candidate).toLowerCase();
    try {
      const entries = await readdir(parent, { withFileTypes: true });
      const dirs = entries
        .filter((entry) => entry.isDirectory())
        .filter((entry) => prefix.startsWith(".") || !entry.name.startsWith("."))
        .filter((entry) => entry.name.toLowerCase().startsWith(prefix))
        .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" }))
        .slice(0, 60)
        .map((entry) => ({ name: entry.name, path: join(parent, entry.name) }));
      return sendJson(response, 200, { parent, prefix, dirs });
    } catch (error) {
      const code = typeof error === "object" && error && "code" in error ? String((error as { code?: unknown }).code || "") : "";
      if (code === "ENOENT" || code === "ENOTDIR") return sendJson(response, 200, { parent, prefix, dirs: [] });
      if (code === "EACCES") return sendJson(response, 403, { error: "directory is not readable", parent });
      throw error;
    }
  }

  if (request.method === "GET" && url.pathname === "/api/statistics/activity") {
    const days = Number(url.searchParams.get("days") || "30");
    const refresh = url.searchParams.get("refresh") === "1";
    const normalizedDays = Number.isFinite(days) ? days : 30;
    const statistics = await getAgentActivityStatistics({ days: normalizedDays, refresh });
    const snapshot = supervisor.listSessionsFast();
    return sendJson(response, 200, snapshot.sessions.length > 0
      ? withSessionPortfolioStatistics(statistics, snapshot.sessions, normalizedDays)
      : statistics);
  }
  if (request.method === "GET" && url.pathname === "/api/events/stream") {
    if (!events) return sendJson(response, 503, { error: "Event journal is disabled" });
    const headerCursor = typeof request.headers["last-event-id"] === "string" ? Number.parseInt(request.headers["last-event-id"], 10) : NaN;
    const queryCursor = Number.parseInt(url.searchParams.get("after") || "0", 10);
    const afterSequence = Number.isFinite(headerCursor) ? Math.max(0, headerCursor) : Math.max(0, Number.isFinite(queryCursor) ? queryCursor : 0);
    const oldestSequence = events.oldestSequence();
    response.writeHead(200, {
      "content-type": "text/event-stream; charset=utf-8",
      "cache-control": "no-cache, no-transform",
      "connection": "keep-alive",
      "x-accel-buffering": "no",
    });
    response.write(`retry: 1500\n\n`);
    const writeEvent = (event: ReturnType<HerderEventBus["listAfter"]>[number]) => {
      response.write(`id: ${event.sequence}\ndata: ${JSON.stringify(event)}\n\n`);
    };
    if (oldestSequence !== null && afterSequence < oldestSequence - 1) {
      response.write(`data: ${JSON.stringify({ control: "reset", latestSequence: events.latestSequence(), oldestSequence })}\n\n`);
    } else {
      for (const event of events.listAfter(afterSequence, 2000)) writeEvent(event);
    }
    const unsubscribe = events.subscribe(writeEvent);
    const heartbeat = setInterval(() => { try { response.write(`: heartbeat ${Date.now()}\n\n`); } catch { /* socket closed */ } }, 15_000);
    heartbeat.unref?.();
    const cleanup = () => { clearInterval(heartbeat); unsubscribe(); };
    request.once("close", cleanup);
    response.once("close", cleanup);
    return;
  }

  const completionMatch = url.pathname.match(/^\/api\/sessions\/codex\/([^/]+)\/status$/u);
  if (request.method === "GET" && completionMatch) {
    if (!events) return sendJson(response, 503, { error: "Event journal is disabled" });
    const id = decodeURIComponent(completionMatch[1]);
    if (id.length > 512) return sendJson(response, 400, { error: "Invalid session ID" });
    const route = await resolveSessionRoute("codex", id);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    await refreshCodexTurn(events, route.adapters.get("codex"), id).catch(() => {});
    response.setHeader("cache-control", "no-store");
    const status = completionStatus(events,id);
    if(url.searchParams.get("includeMessages")==="1"){
      return sendJson(response,200,{...status,messageRevision:events.revision(sessionMessagesResourceUri("codex",id))});
    }
    return sendJson(response, 200, status);
  }

  if (request.method === "GET" && url.pathname === "/api/events") {
    if (!events) return sendJson(response, 503, { error: "Event journal is disabled" });
    const afterSequence = Math.max(0, Number.parseInt(url.searchParams.get("after") || "0", 10) || 0);
    const limit = Math.max(1, Math.min(2000, Number.parseInt(url.searchParams.get("limit") || "500", 10) || 500));
    const uriPrefix = url.searchParams.get("uriPrefix") || undefined;
    const oldestSequence = events.oldestSequence();
    return sendJson(response, 200, {
      afterSequence,
      latestSequence: events.latestSequence(),
      oldestSequence,
      truncated: oldestSequence !== null && afterSequence < oldestSequence - 1,
      events: events.listAfter(afterSequence, limit, uriPrefix),
    });
  }

  const queuedMessageMatch=url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/message-queue\/([^/]+)$/u);
  if(queuedMessageMatch&&(request.method==='GET'||request.method==='PATCH')){
    if(!userMessageDelivery)return sendJson(response,503,{ok:false,error:'Очередь сообщений недоступна'});
    const [,h,s,i]=queuedMessageMatch;
    const harness=decodeURIComponent(h),sessionId=decodeURIComponent(s),inputId=decodeURIComponent(i);
    const route=await resolveSessionRoute(harness,sessionId);
    if(route.kind==='deny')return sendJson(response,409,{ok:false,error:'Не подтверждена область выбранной сессии'});
    try{
      if(request.method==='GET')return sendJson(response,200,{ok:true,...userMessageDelivery.queuedMessage(harness,sessionId,inputId)});
      const body=await readJson(request);
      if(typeof body.message!=='string'||typeof body.expectedMessage!=='string')return sendJson(response,400,{ok:false,error:'Требуются исходный и новый текст сообщения'});
      return sendJson(response,200,{ok:true,...userMessageDelivery.editQueuedMessage(harness,sessionId,inputId,body.expectedMessage,body.message)});
    }catch(error){return sendJson(response,409,{ok:false,error:error instanceof Error?error.message:'Не удалось изменить очередь'});}
  }

  if (request.method === "GET" && url.pathname === "/api/jobs") {
    if (!jobs) return sendJson(response, 503, { error: "Job registry is disabled" });
    const limit = Number(url.searchParams.get("limit") || "100");
    return sendJson(response, 200, { jobs: jobs.list(Number.isFinite(limit) ? limit : 100) });
  }
  const jobMatch = url.pathname.match(/^\/api\/jobs\/([^/]+)$/);
  if (jobMatch && request.method === "GET") {
    const jobId=decodeURIComponent(jobMatch[1]!);
    const hostId=url.searchParams.get("hostId")?.trim();
    if(hostId&&sessionQueueControl){
      const harness=url.searchParams.get("harness")?.trim();
      const sessionId=url.searchParams.get("sessionId")?.trim();
      const inputId=url.searchParams.get("inputId")?.trim();
      if(harness!=="zcode"||!sessionId||!inputId)return sendJson(response,400,{error:"Remote queue job reads require exact host, harness, session and inputId."});
      const result=await sessionQueueControl.job({hostId,harness,sessionId},inputId,jobId);
      if("available" in result)return sendJson(response,503,result);
      return result.job?sendJson(response,200,result):sendJson(response,404,{error:"Job not found"});
    }
    if (!jobs) return sendJson(response, 503, { error: "Job registry is disabled" });
    const job = jobs.get(jobId);
    return job ? sendJson(response, 200, { job }) : sendJson(response, 404, { error: "Job not found" });
  }
  const jobCancelMatch = url.pathname.match(/^\/api\/jobs\/([^/]+)\/cancel$/);
  if (jobCancelMatch && request.method === "POST") {
    if (!jobs) return sendJson(response, 503, { error: "Job registry is disabled" });
    const job = jobs.cancel(decodeURIComponent(jobCancelMatch[1]));
    return job ? sendJson(response, 200, { job }) : sendJson(response, 404, { error: "Job not found" });
  }

  if (request.method === "GET" && url.pathname === "/api/scheduled-tasks") {
    if (!cadence && !resumeAfter) return sendJson(response, 503, { error: "Scheduled task authorities are disabled" });
    const projection = await readScheduledTaskViews(cadence, resumeAfter, supervisor);
    response.setHeader("cache-control", "no-store");
    return sendJson(response, 200, {
      tasks: projection.tasks,
      errors: projection.errors,
      sources: { cadence: Boolean(cadence), resumeAfter: Boolean(resumeAfter) },
      generatedAt: new Date().toISOString(),
    });
  }
  const scheduledTaskMatch = url.pathname.match(new RegExp("^/api/scheduled-tasks/(cadence|resume-after)/([^/]+)$"));
  if (scheduledTaskMatch && request.method === "POST") {
    const kind = scheduledTaskMatch[1] as ScheduledTaskKind;
    const id = decodeURIComponent(scheduledTaskMatch[2]!);
    const body = await readJson(request);
    const action = body.action;
    if (kind === "cadence") {
      if (!cadence) return sendJson(response, 503, { error: "Cadence authority is disabled" });
      if (action !== "pause" && action !== "disable") return sendJson(response, 400, { error: "Cadence action must be pause or disable" });
      try {
        const row = (await cadence.list()).find(candidate => candidate.id === id);
        if (!row) return sendJson(response, 404, { error: "Scheduled cadence not found" });
        const updated = await cadence.control(id, row.sessionId, action === "pause" ? "pause" : "complete");
        return sendJson(response, 200, { task: await scheduledTaskView("cadence", updated, supervisor) });
      } catch (error) {
        return sendJson(response, 409, { error: error instanceof Error ? error.message : String(error) });
      }
    }
    if (!resumeAfter) return sendJson(response, 503, { error: "Resume-after authority is disabled" });
    if (action !== "cancel") return sendJson(response, 400, { error: "Resume-after action must be cancel" });
    try {
      const row = await resumeAfter.get(id);
      if (!row) return sendJson(response, 404, { error: "Scheduled wake not found" });
      const updated = await resumeAfter.cancel(id, row.owner);
      return updated
        ? sendJson(response, 200, { task: await scheduledTaskView("resume-after", updated, supervisor) })
        : sendJson(response, 404, { error: "Scheduled wake not found" });
    } catch (error) {
      return sendJson(response, 409, { error: error instanceof Error ? error.message : String(error) });
    }
  }

  if (url.pathname === "/api/session-target" && (request.method === "GET" || request.method === "POST")) {
    const body = request.method === "POST"
      ? await readJson(request).catch(() => undefined)
      : { sessionId: url.searchParams.get("sessionId") ?? "", harness: url.searchParams.get("harness") ?? undefined };
    const outcome = await sessionTargetRequest({
      adapters,
      coordination: coordinationNotes,
      resolveSession: async (harness, sessionId) => {
        const sessionRoute = await resolveSessionRoute(harness, sessionId);
        if (sessionRoute.kind === "deny") return undefined;
        return sessionRoute.kind === "scoped" ? await sessionRoute.adapter.getSession(sessionId) : await supervisor.getSession(harness, sessionId);
      },
    }, { method: request.method === "POST" ? "POST" : "GET", body });
    if (outcome.status === 200 && request.method === "POST") events?.publish({ kind: "sessions", uri: "herder://sessions", action: "changed" });
    return sendJson(response, outcome.status, outcome.body);
  }
  if (request.method === "GET" && url.pathname === "/api/sessions/active") {
    return sendJson(response,200,await listActiveSessions({hostId:url.searchParams.get("hostId")||undefined,runtimeHostId:url.searchParams.get("runtimeHostId")||undefined,harness:url.searchParams.get("harness")||undefined,...(url.searchParams.has("limit")?{limit:Math.max(1,Math.min(10000,Number(url.searchParams.get("limit"))||1))}:{}),...(url.searchParams.has("offset")?{offset:Math.max(0,Number(url.searchParams.get("offset"))||0)}:{})}));
  }
  if (request.method === "GET" && url.pathname === "/api/sessions/activity/goals") {
    // The business goal and the business result of the sessions the runtime of
    // this host writes down. A session without a goal row has no result, and
    // the answer says so instead of leaving the panel to guess.
    const ids = (url.searchParams.get("ids") || "").split(",").map(value => value.trim()).filter(value => value.length > 0);
    if (!ids.length) return sendJson(response, 200, { goals: [], source: "minimax_runtime_thread_goals" });
    try {
      const goals = await readMinimaxThreadGoals(ids);
      return sendJson(response, 200, { goals, source: "minimax_runtime_thread_goals" });
    } catch {
      return sendJson(response, 200, { goals: [], source: "unavailable", reason: "runtime_state_unavailable" });
    }
  }
// The short id travels with every listed session so callers can reference
  // one chat without copying its full native id.
  const withSessionShortIds = (rows: AgentSession[]) => rows.map((row) => ({ ...row, shortId: sessionShortId(row.harness, row.id) }));
  if (request.method === "GET" && url.pathname === "/api/sessions") {
    const filters = {
      harness: url.searchParams.get("harness") || undefined,
      status: url.searchParams.get("status") || undefined,
      cwd: url.searchParams.get("cwd") || undefined,
    };
    // The window of the list. The panel asks for a window and the answer
    // carries the window and the counter of the whole list, so the panel
    // knows that the list is longer than it shows. The server bounds the
    // answer even when the caller names no window: the whole history of the
    // mesh is megabytes of JSON, and a screen of the panel must not become
    // slow because another screen asked for the history. The counter of the
    // whole list travels with the answer either way.
    const asked = sessionListLimit(url.searchParams.get("limit")) ?? DEFAULT_SESSION_LIST_WINDOW;
    if (url.searchParams.get("quick") === "1") {
      const snapshot = supervisor.listSessionsFast(filters);
      const total = snapshot.sessions.length;
      // The answer is a window: the sessions of the window and the counter
      // of the whole list. `truncated`, `total` and `limit` travel with it,
      // so the panel knows that the list is longer than it shows.
      // The window is a prefix, so the list is ordered first: the live
      // sessions and then the newest ones, or the harness that was registered
      // last would never reach the window at all.
      const visible = sessionListWindow(orderSessionListForPanel(snapshot.sessions), asked);
      const truncated = visible.length < total;
      return sendJson(response, 200, url.searchParams.get("inventory") === "1"
        ? { sessions: projectSessionInventory(visible), warming: snapshot.warming, total, limit: asked, truncated }
        : { ...snapshot, sessions: withSessionShortIds(visible), total, limit: asked, truncated });
    }
    const sessions = await supervisor.listSessions(filters);
    const total = sessions.length;
    const visible = sessionListWindow(orderSessionListForPanel(sessions), asked);
    sendJson(response, 200, {
      sessions: url.searchParams.get("inventory") === "1" ? projectSessionInventory(visible) : withSessionShortIds(visible),
      warming: false,
      total,
      limit: asked,
      truncated: visible.length < total,
    });
    return;
  }
  if (request.method === "GET" && url.pathname === "/api/sessions/label") {
    // The metadata of one session: the project, the goal and the stage.
    // The answer is the stored label, nothing more and nothing less.
    const sessionId = (url.searchParams.get("sessionId") || "").trim();
    const harness = (url.searchParams.get("harness") || "").trim();
    if (!sessionId || !harness) return sendJson(response, 400, { error: "sessionId and harness are required" });
    const label = await readSessionLabel(harness, sessionId);
    return sendJson(response, 200, { sessionId, harness, label });
  }
  if (request.method === "POST" && url.pathname === "/api/sessions/label") {
    // The metadata of one session and, when the harness has one, its native name.
    //
    // The project, the goal and the stage belong to Herder and are stored next
    // to the sessions: that store is the source of truth for the metadata, and
    // it is written for every harness, with or without a native rename channel.
    // The native name of the session is a separate and optional operation of
    // the harness: a rename that did not happen never takes the stored metadata
    // away, and the answer tells the two outcomes apart.
    const body = await readJson(request);
    const sessionId = typeof body.sessionId === "string" ? body.sessionId.trim() : "";
    const harness = typeof body.harness === "string" ? body.harness.trim() : "";
    if (!sessionId || !harness) return sendJson(response, 400, { ok: false, error: "sessionId and harness are required" });
    const hostId = typeof body.hostId === "string" ? body.hostId.trim() : "";
    if (hostId && hostId.toLowerCase() !== hostname().toLowerCase()) {
      return sendJson(response, 409, {
        ok: false,
        error: "Сессия другой машины: переименование идёт через mesh-инструмент, а не через панель этого узла.",
      });
    }
    const patch = {
      ...(typeof body.project === "string" ? { project: body.project.trim().slice(0, SESSION_LABEL_LIMITS.project) } : {}),
      ...(typeof body.goal === "string" ? { goal: body.goal.trim().slice(0, SESSION_LABEL_LIMITS.goal) } : {}),
      ...(typeof body.stage === "string" ? { stage: body.stage.trim().slice(0, SESSION_LABEL_LIMITS.stage) } : {}),
    };
    const adapter = adapters.get(harness);
    if (!adapter) {
      return sendJson(response, 404, { ok: false, error: `Среда '${harness}' недоступна на этом узле.` });
    }
    const merged = await mergeSessionLabel(harness, sessionId, patch);
    const title = (typeof body.title === "string" ? body.title.trim() : "") || composeSessionTitle(merged);
    if (!title) {
      return sendJson(response, 400, {
        ok: false,
        error: "Нужно название: дайте название или проект, цель и этап.",
      });
    }
    // The metadata is written first and on its own: it belongs to Herder and
    // does not depend on what the harness can or cannot do with a name.
    const label = Object.keys(patch).length ? await writeSessionLabel(harness, sessionId, patch) : merged;
    // The native name is an optional operation of the harness. The answer tells
    // the two outcomes apart: the name changed, or it did not change and says
    // why. A failed rename never takes the stored metadata away.
    let renamed = false;
    let previousTitle: string | null = null;
    let nativeTitle: string | undefined;
    let renameError: string | undefined;
    if (typeof adapter.renameSession !== "function") {
      renameError = `У среды '${harness}' нет нативного канала переименования: имя сессии осталось прежним.`;
    } else {
      const result = await adapter.renameSession(sessionId, { title });
      previousTitle = result.previousTitle ?? null;
      if (result.ok) {
        renamed = true;
        nativeTitle = result.title ?? title;
      } else {
        renameError = result.error || "Нативное переименование не удалось.";
      }
    }
    events?.publish({ kind: "sessions", uri: "herder://sessions", action: "changed" });
    return sendJson(response, 200, {
      ok: true,
      sessionId,
      harness,
      title,
      renamed,
      previousTitle,
      ...(nativeTitle !== undefined ? { nativeTitle } : {}),
      ...(renameError !== undefined ? { renameError } : {}),
      label,
    });
  }
  if (request.method === "GET" && url.pathname === "/api/health/remediation") {
    return sendJson(response, 405, { error: "method_not_allowed", route: "/api/health/remediation" });
  }
  if (request.method === "POST" && url.pathname === "/api/health/remediation") {
    // The authorization of this endpoint is off by default: the center calls
    // herder without a bearer today. It becomes mandatory with one
    // environment variable, once the center sends the dedicated token.
    if (process.env.NOTICEPLACE_HEALTH_REMEDIATION_REQUIRE_BEARER === "1" && !hasNoticeplaceHealthBearer(request.headers.authorization)) {
      return sendJson(response, 401, { error: "Для починки инцидента нужен отдельный токен Notice Place." });
    }
    const body = await readJson(request);
    let incidentId: string;
    let planId: string;
    try {
      incidentId = boundedHealthIdentifier(body.incident_id, "incident_id");
      planId = boundedHealthIdentifier(body.plan_id, "plan_id");
    } catch (error) {
      return sendJson(response, 400, { error: (error as Error).message });
    }
    // The center accepts progress only for the selected plan, so the plan of
    // the launch is a validated contract value and never a free string.
    if (!isHealthPlanId(planId)) {
      return sendJson(response, 400, { error: `health remediation plan_id must be one of ${HEALTH_PLAN_IDS.join(", ")}` });
    }
    // The incident of the launch is confirmed at the center when the caller
    // names its project; the read is project-scoped and never resolves.
    if (typeof body.project === "string" && body.project.trim()) {
      try {
        await readIncidentBinding({ incidentId, project: body.project.trim() });
      } catch (error) {
        return sendJson(response, 409, { error: `health remediation incident is not confirmed: ${(error as Error).message}` });
      }
    }
    const harness = body.harness === undefined ? "zcode" : body.harness;
    if (harness !== "opencode" && harness !== "codex" && harness !== "hermes" && harness !== "zcode" && harness !== "fast-agent") {
      return sendJson(response, 400, { error: "health remediation harness must be opencode, codex, hermes, zcode, or fast-agent" });
    }
    if (typeof body.name !== "string" || body.name.trim().length === 0 || body.name.length > 128 ||
      typeof body.cwd !== "string" || !body.cwd.startsWith("/") ||
      typeof body.message !== "string" || body.message.trim().length === 0 || body.message.length > 32_000) {
      return sendJson(response, 400, { error: "health remediation requires bounded name, absolute cwd, and message" });
    }
    if (!validSourceSessionFields(body) || !validSourceSessions(body.sourceSessions)) {
      return sendJson(response, 400, { error: "health remediation source session references are invalid" });
    }
    let execution;
    try {
      execution = normalizeHealthExecution(body.execution);
    } catch (error) {
      return sendJson(response, 400, { error: (error as Error).message });
    }
    if (harness === "hermes") {
      const configured = supervisor.getExecutionProfile("hermes");
      if (!configured || configured.provider !== execution.provider || configured.reasoning !== execution.reasoning || configured.toolsets !== "terminal") {
        return sendJson(response, 409, { error: "Hermes health execution profile is not the approved provider/reasoning/toolset" });
      }
    }
    if (harness !== execution.runtime) {
      return sendJson(response, 409, { error: `health remediation harness must match execution runtime (${execution.runtime})` });
    }
    const healthPolicy = await automationLaunchPolicyStore?.load().catch(() => undefined);
    if (!healthPolicy || healthPolicy.kind !== "valid") {
      return sendJson(response, 503, { error: "Project launch policy is unavailable or invalid" });
    }
    const requestedModel = typeof body.model === "string" ? body.model.trim() : "";
    const model = requestedModel || healthModelForHarness(harness, execution);
    if (harness === "opencode") {
      if (!projectLaunchDispatch) return sendJson(response, 503, { error: "Project launch routing is unavailable" });
      const operationId = typeof body.operation_id === "string" && body.operation_id.trim()
        ? body.operation_id.trim() : createHash("sha256").update(JSON.stringify(["legacy-health", incidentId, planId])).digest("hex");
      const message = "Health remediation incident=" + incidentId + " plan=" + planId + "\n\n" + body.message.trim();
      const result = await projectLaunchDispatch({ [NOTICEPLACE_HEALTH_AUTHORIZED]: true,
        project: typeof body.project === "string" && body.project.trim() ? body.project.trim() : body.cwd,
        cwd: body.cwd, message, harness: "opencode", name: body.name, mode: "queue", operationId,
        ...(Array.isArray(body.sourceSessions) ? { sourceSessions: body.sourceSessions as Array<{ harness: HarnessType; sessionId: string; hostId: string }> } : {}),
        ...(requestedModel ? {model: requestedModel} : {}) });
      if (result.outcome === "accepted" && result.sessionId) await launchHealthPlans?.remember(harness, result.sessionId, planId);
      return sendJson(response, result.outcome === "accepted" ? 200 : 409, { ...result, incident_id: incidentId, plan_id: planId });
    }
    try {
      assertModelAllowedForDirectory(healthPolicy.policy, body.cwd, model, harness);
      if (typeof body.project === "string" && body.project.trim()) assertModelAllowedForProjectRoute(healthPolicy.policy, body.project.trim(), model);
    } catch (error) {
      return sendJson(response, 409, { error: (error as Error).message });
    }
    const message = [
      `Health remediation incident=${incidentId} plan=${planId}`,
      `Execution profile: runtime=${execution.runtime} provider=${execution.provider} model=${execution.model} reasoning=${execution.reasoning} topic=${execution.topic}`,
      body.message.trim(),
    ].join("\n\n");
    const result = await supervisor.newOrResumeNamedSession({
      harness,
      healthRecovery: harness === "fast-agent",
      name: body.name,
      cwd: body.cwd,
      message,
      mode: "queue",
      model,
      fallbackModels: [],
      sourceSessionId: typeof body.sourceSessionId === "string" ? body.sourceSessionId : undefined,
      sourceHarness: typeof body.sourceHarness === "string" ? body.sourceHarness : undefined,
      sourceSessions: body.sourceSessions as Array<{ harness: string; sessionId: string }> | undefined,
    });
    // The plan of this launch belongs to the launched executor: the arming
    // call of the same session carries only the incident id.
    if (result.ok && result.sessionId) await launchHealthPlans?.remember(harness, result.sessionId, planId);
    return sendJson(response, result.ok ? 200 : 502, { ...result, incident_id: incidentId, plan_id: planId, execution, model });
  }
  if (request.method === "POST" && url.pathname === "/api/sessions") {
    const body = await readJson(request);
    if (!validSourceSessionFields(body) || !validSourceSessions(body.sourceSessions)) return sendJson(response, 400, { error: "source session references are invalid" });
    if (typeof body.harness !== "string" || typeof body.name !== "string" || typeof body.cwd !== "string") {
      return sendJson(response, 400, { error: "harness, name, and cwd are required" });
    }
    if (body.model !== undefined && (typeof body.model !== "string" || body.model.length > MAX_MODEL_LENGTH || hasControlCharacters(body.model))) return sendJson(response, 400, { error: "model must be a bounded string without control characters" });
    if (body.serviceTier !== undefined && body.serviceTier !== "normal" && body.serviceTier !== "fast") return sendJson(response, 400, { error: "serviceTier must be normal or fast" });
    if (body.serviceTier !== undefined && body.harness !== "codex") return sendJson(response, 400, { error: "serviceTier is only supported for Codex sessions" });
    const result = await supervisor.createNamedSession({ harness: body.harness, name: body.name, cwd: body.cwd, model: typeof body.model === "string" && body.model.trim() ? body.model.trim() : undefined,
      serviceTier: body.serviceTier as "normal" | "fast" | undefined,
      sourceSessionId: typeof body.sourceSessionId === "string" ? body.sourceSessionId : undefined,
      sourceHarness: typeof body.sourceHarness === "string" ? body.sourceHarness : undefined,
      sourceSessions: body.sourceSessions as Array<{ harness: string; sessionId: string }> | undefined,
    });
    return sendNamedSessionResult(response, result);
  }
  if (request.method === "POST" && url.pathname === "/api/sessions/new-or-resume") {
    const body = await readJson(request);
    if (!validSourceSessionFields(body) || !validSourceSessions(body.sourceSessions)) return sendJson(response, 400, { error: "source session references are invalid" });
    if (body.humanRequested !== undefined && typeof body.humanRequested !== "boolean") return sendJson(response, 400, { error: "humanRequested must be boolean" });
    if (typeof body.harness !== "string" || typeof body.name !== "string" || typeof body.cwd !== "string" || typeof body.message !== "string") {
      return sendJson(response, 400, { error: "harness, name, cwd, and message are required" });
    }
    if (body.mode !== undefined && body.mode !== "queue" && body.mode !== "sync") {
      return sendJson(response, 400, { error: "mode must be queue or sync" });
    }
    if (body.model !== undefined && (typeof body.model !== "string" || body.model.trim().length === 0 || body.model.length > MAX_MODEL_LENGTH || hasControlCharacters(body.model))) {
      return sendJson(response, 400, { error: "model must be a bounded non-empty string without control characters" });
    }
    if (body.serviceTier !== undefined && body.serviceTier !== "normal" && body.serviceTier !== "fast") return sendJson(response, 400, { error: "serviceTier must be normal or fast" });
    if (body.serviceTier !== undefined && body.harness !== "codex") return sendJson(response, 400, { error: "serviceTier is only supported for Codex sessions" });
    const result = await supervisor.newOrResumeNamedSession({
      harness: body.harness,
      name: body.name,
      cwd: body.cwd,
      message: body.message,
      mode: body.mode as "queue" | "sync" | undefined,
      model: body.model as string | undefined,
      serviceTier: body.serviceTier as "normal" | "fast" | undefined,
      humanRequested: body.humanRequested === true,
      sourceSessionId: typeof body.sourceSessionId === "string" ? body.sourceSessionId : undefined,
      sourceHarness: typeof body.sourceHarness === "string" ? body.sourceHarness : undefined,
      sourceSessions: body.sourceSessions as Array<{ harness: string; sessionId: string }> | undefined,
    });
    return sendNamedSessionResult(response, result);
  }

  const messageStatusMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/message-status$/);
  if (messageStatusMatch && request.method === "GET") {
    const inputId = url.searchParams.get("inputId");
    if (!inputId || inputId.length > 512) return sendJson(response, 400, { error: "inputId is required" });
    const harness = decodeURIComponent(messageStatusMatch[1]), sessionId = decodeURIComponent(messageStatusMatch[2]);
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    const receipt = await userMessageDelivery?.reconcile(harness, sessionId, inputId, route.kind === "scoped" ? route.adapter : undefined);
    return sendJson(response, receipt ? 200 : 404, receipt || { error: "Доставка сообщения не найдена; автоматический повтор запрещён" });
  }
  // List projects for a browser-chat harness (ZAI: /api/v1/projects).
  const projectsMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/projects$/);
  if (projectsMatch && request.method === "GET") {
    const harness = decodeURIComponent(projectsMatch[1]);
    const adapter = adapters.get(harness) as (HarnessAdapter & { listProjects?: () => Promise<Array<{ id: string; name: string }>> }) | undefined;
    if (!adapter) return sendJson(response, 404, { error: "unknown harness" });
    if (typeof adapter.listProjects !== "function") return sendJson(response, 501, { error: "этот агент не имеет проектов" });
    try { return sendJson(response, 200, { projects: await adapter.listProjects() }); }
    catch (error) { return sendJson(response, 502, { error: error instanceof Error ? error.message : String(error) }); }
  }
  // Move a chat into a project (ZAI: PATCH /api/v1/chats/<id> with project_id).
  const moveMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/move-to-project$/);
  if (moveMatch && request.method === "POST") {
    const harness = decodeURIComponent(moveMatch[1]);
    const sessionId = decodeURIComponent(moveMatch[2]);
    const adapter = adapters.get(harness) as (HarnessAdapter & { moveToProject?: (i: { chatId: string; projectId: string }) => Promise<{ ok: boolean; error?: string }> }) | undefined;
    if (!adapter) return sendJson(response, 404, { error: "unknown harness" });
    if (typeof adapter.moveToProject !== "function") return sendJson(response, 501, { error: "этот агент не поддерживает перемещение в проект" });
    const body = await readJson(request);
    if (typeof body.projectId !== "string") return sendJson(response, 400, { error: "projectId is required" });
    try { return sendJson(response, 200, await adapter.moveToProject({ chatId: sessionId, projectId: body.projectId })); }
    catch (error) { return sendJson(response, 502, { error: error instanceof Error ? error.message : String(error) }); }
  }
  // Full paginated rescan of every ChatGPT conversation (Web UI button / Ctrl+Shift+R).
  const rescanMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/rescan$/);
  if (rescanMatch && request.method === "POST") {
    const harness = decodeURIComponent(rescanMatch[1]);
    const adapter = adapters.get(harness) as (HarnessAdapter & { fullScan?: () => Promise<{ count: number; pages: number }> }) | undefined;
    if (!adapter) return sendJson(response, 404, { error: "unknown harness" });
    if (typeof adapter.fullScan !== "function") return sendJson(response, 501, { error: "этот агент не поддерживает пересканирование чатов" });
    try {
      const result = await adapter.fullScan();
      return sendJson(response, 200, { ok: true, harness, count: result.count, pages: result.pages });
    } catch (error) {
      return sendJson(response, 502, { ok: false, error: error instanceof Error ? error.message : String(error) });
    }
  }
  // The reserved activity path is never a harness/session pair: it has its own reader.
  const sessionMatch = url.pathname === "/api/sessions/activity/goals" ? null : url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)$/);
  if (sessionMatch && request.method === "GET") {
    const harness = decodeURIComponent(sessionMatch[1]), sessionId = decodeURIComponent(sessionMatch[2]);
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    const session = route.kind === "scoped" ? await route.adapter.getSession(sessionId) : await supervisor.getSession(harness, sessionId);
    if (session && (session.id !== sessionId || session.harness !== harness)) return sendJson(response, 409, { error: "Exact native session identity mismatch." });
    if (!session) return sendJson(response, 404, { error: "Session not found" });
    return sendJson(response, 200, { session });
  }
  const transcriptMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/transcript$/u);
  if (transcriptMatch && request.method === "GET") {
    let harness: string, sessionId: string;
    try { harness = decodeURIComponent(transcriptMatch[1]); sessionId = decodeURIComponent(transcriptMatch[2]); }
    catch { return void await handleIntegratorSessionTranscript(request, response, url, adapters); }
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    return void await handleIntegratorSessionTranscript(request, response, url, route.adapters);
  }
  const detailsMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/details$/);
  if (detailsMatch && request.method === "GET") {
    const harness = decodeURIComponent(detailsMatch[1]), sessionId = decodeURIComponent(detailsMatch[2]);
    const limitValue = Number(url.searchParams.get("limit") || "3");
    const history = url.searchParams.get("history") as "auto" | "acp" | "files" | null;
    const quick = url.searchParams.get("quick") === "1" || url.searchParams.get("quick") === "true";
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { error: "Scoped session read port is unavailable." });
    if (route.kind === "scoped") {
      const details = await route.supervisor!.getSessionDetails(
        harness, sessionId,
        { limit: Number.isFinite(limitValue) ? limitValue : 3, history: history || "auto", quick },
      );
      if (details.session.id !== sessionId || details.session.harness !== harness) return sendJson(response, 409, { error: "Exact native session identity mismatch." });
      return sendJson(response, 200, quick ? details : await withChildTasks(details, harness));
    }
    // The last saved quick view answers instantly from disk while one fresh
    // read runs in the background: a click on a session must not wait out a
    // multi-second adapter read (a large opencode session measures 16-19s).
    // Full (non-quick) reads stay live and keep their child-task enrichment.
    if (quick) {
      try {
        return sendJson(response, 200, await sessionQuickDetailsCache.serve(
          harness, sessionId,
          Number.isFinite(limitValue) ? limitValue : 3, history || "auto",
          async () => {
            const details = await supervisor.getSessionDetails(
              harness,
              sessionId,
              { limit: Number.isFinite(limitValue) ? limitValue : 3, history: history || "auto", quick },
            );
            if (details.session.id !== sessionId || details.session.harness !== harness) throw new Error("session_identity_mismatch");
            return details;
          },
        ));
      } catch (error) {
        if (error instanceof Error && error.message === "session_identity_mismatch")
          return sendJson(response, 409, { error: "Exact native session identity mismatch." });
        throw error;
      }
    }
    const details = await supervisor.getSessionDetails(
      harness,
      sessionId,
      { limit: Number.isFinite(limitValue) ? limitValue : 3, history: history || "auto", quick },
    );
    return sendJson(response, 200, await withChildTasks(details, harness));
  }
  const visualizationMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/visualization$/);
  if (visualizationMatch && request.method === "GET") {
    const harness = decodeURIComponent(visualizationMatch[1]);
    const sessionId = decodeURIComponent(visualizationMatch[2]);
    if (!sessionVisualizer) return sendJson(response, 503, { error: "session visualization is disabled" });
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { error: "Scoped session read port is unavailable." });
    const details = route.kind === "scoped" ? await route.supervisor!.getSessionDetails(harness, sessionId, { limit: 50, history: "auto" })
      : await supervisor.getSessionDetails(harness, sessionId, { limit: 50, history: "auto" });
    const html = await sessionVisualizer(await withChildTasks(details, harness));
    response.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
    response.end(html);
    return;
  }
  const inspectMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/inspect$/);
  if (inspectMatch && request.method === "GET") {
    const harness = decodeURIComponent(inspectMatch[1]);
    const sessionId = decodeURIComponent(inspectMatch[2]);
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { error: "Scoped session read port is unavailable." });
    const details = route.kind === "scoped" ? await route.supervisor!.getSessionDetails(harness, sessionId, { limit: 50, history: "auto" })
      : await supervisor.getSessionDetails(harness, sessionId, { limit: 50, history: "auto" });
    if (!details) return sendJson(response, 404, { error: "Session not found" });
    return sendJson(response, 200, await sessionInspectorFacts(await withChildTasks(details, harness)));
  }
  const progressMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/progress$/);
  if (progressMatch && request.method === "GET") {
    const harness = decodeURIComponent(progressMatch[1]);
    const sessionId = decodeURIComponent(progressMatch[2]);
    const limitValue = Number(url.searchParams.get("limit") || "5");
    const history = url.searchParams.get("history") as "auto" | "acp" | "files" | null;
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { error: "Scoped session read port is unavailable." });
    const details = route.kind === "scoped" ? await route.supervisor!.getSessionDetails(harness, sessionId,
      { limit: Number.isFinite(limitValue) ? limitValue : 5, history: history || "auto" })
      : await supervisor.getSessionDetails(harness, sessionId, { limit: Number.isFinite(limitValue) ? limitValue : 5, history: history || "auto" });
    // A stale running session asks the operator exactly one question. The stale
    // fact is the only trigger, and the delivery is the existing Notice
    // producer, so no second channel and no second card appear.
    void reportStaleRunningSession(harness, sessionId, details).catch(() => undefined);
    return sendJson(response, 200, buildSessionProgress(details, Number.isFinite(limitValue) ? limitValue : 5));
  }
  const actionMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/(resume|message|stop|terminate|cancel|recover|fork|archive|compact|model|permissions\/([^/]+))$/);
  if (actionMatch && request.method === "POST") {
    const body = await readJson(request);
    const harness = decodeURIComponent(actionMatch[1]);
    const id = decodeURIComponent(actionMatch[2]);
    const action = actionMatch[3];
    if (body.humanRequested !== undefined && typeof body.humanRequested !== "boolean") return sendJson(response, 400, { error: "humanRequested must be boolean" });
    const route = await resolveSessionRoute(harness, id);
    if (route.kind === "deny") return sendJson(response, 409, { ok: false, state: "not_attempted", nonRetryable: true, error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { ok: false, state: "not_attempted", nonRetryable: true, error: "Scoped session control port is unavailable." });
    if (route.kind === "scoped" && !["message", "resume", "stop"].includes(action)) return sendJson(response, 409, { ok: false, state: "not_attempted", nonRetryable: true, error: "This project-scoped control is not supported." });
    const sessionSupervisor = route.kind === "scoped" ? route.supervisor! : supervisor;
    const capabilities = (route.kind === "scoped" ? route.adapter : adapters.get(harness))?.controlCapabilities;
    if (capabilities?.stableInputIdRequired && ["message", "stop", "cancel"].includes(action)) {
      if (body.hostId !== undefined && body.hostId !== hostname()) return sendJson(response, 409, { error: "browser_session_host_mismatch" });
      if (!validBrowserInputId(body.inputId)) return sendJson(response, 400, { error: "browser_input_id_required" });
    }
    if (["stop", "cancel", "terminate"].includes(action)) {
      const localRecord = route.kind !== "scoped" && isAutopilotHarness(harness) ? await autopilotSessionStore?.get(harness, id) : undefined;
      if (localRecord) await stopGoalForSession({ harness, sessionId: id, cwd: localRecord.cwd });
      userMessageDelivery?.cancelSession(harness, id);
    }
    if (action === "resume") {
      if (body.inputId !== undefined && (typeof body.inputId !== "string" || !body.inputId.trim() || body.inputId.length > 512)) {
        return sendJson(response, 400, { error: "inputId must be a non-empty string of at most 512 characters" });
      }
      if (route.kind === "scoped" && (!body.inputId || body.humanRequested !== true)) return sendJson(response, 400, { error: "Scoped resume requires explicit human intent and a stable inputId." });
      return sendOperationResult(response, await sessionSupervisor.resumeSession(harness, id, optionalString(body.message), body.humanRequested === true, optionalString(body.inputId)));
    }
    if (action === "stop") {
      return sendOperationResult(response, await sessionSupervisor.stopSession(harness, id, optionalString(body.inputId)));
    }
    if (action === "terminate") {
      return sendOperationResult(response, await supervisor.terminateSession(harness, id));
    }
    if (action === "cancel") {
      return sendOperationResult(response, await supervisor.cancelTurn(harness, id, optionalString(body.inputId)));
    }
    if (action === "compact") {
      if (typeof body.inputId !== "string" || !body.inputId.trim() || body.inputId.length > 512) return sendJson(response, 400, { error: "compact requires a stable inputId" });
      if (!autoCompactService) return sendJson(response, 503, { error: "Автокомпакт недоступен." });
      return sendOperationResult(response, await autoCompactService.compact(harness, id, body.inputId));
    }
    if (action === "archive") {
      return sendOperationResult(response, await supervisor.archiveSession(harness, id));
    }
    if (action === "recover") {
      if (!jobs) return sendOperationResult(response, await supervisor.recoverSession(harness, id, optionalString(body.message), undefined, body.humanRequested === true));
      const job = jobs.start({
        kind: "session-recover",
        ownerSessionId: id,
        run: async ({ signal, progress }) => {
          progress(0.1, `Recovering ${harness}:${id}`);
          if (signal.aborted) throw new Error("cancelled");
          const result = await supervisor.recoverSession(harness, id, optionalString(body.message), signal, body.humanRequested === true);
          if (!result.ok) throw new Error(result.error || "session recovery failed");
          return result;
        },
      });
      return sendJson(response, 202, { job });
    }
    if (action === "fork") {
      return sendOperationResult(response, await supervisor.forkSession(harness, id, optionalString(body.message), body.humanRequested === true));
    }
    if (action === "model") {
      if (typeof body.model !== "string" || body.model.trim().length === 0) {
        return sendJson(response, 400, { error: "model must be a non-empty string" });
      }
      return sendOperationResult(response, await supervisor.changeModel(harness, id, body.model));
    }
    if (action.startsWith("permissions/")) {
      if (typeof body.hostId !== "string" || !body.hostId.trim() || body.hostId.length > 255) {
        return sendJson(response, 400, { ok: false, error: "hostId is required for an exact native permission response" });
      }
      if (body.response !== "allow" && body.response !== "deny") {
        return sendJson(response, 400, { error: "response must be allow or deny" });
      }
      return sendOperationResult(response, await supervisor.respondPermission(
        harness,
        id,
        decodeURIComponent(actionMatch[4]),
        body.response,
        body.hostId.trim(),
        body.remember === true,
      ));
    }
    const attachmentIds = body.attachmentIds ?? body.imageIds;
    const attachmentOnly = harness === "chatgpt" && capabilities?.stableInputIdRequired && Array.isArray(attachmentIds) && attachmentIds.length > 0;
    if (typeof body.message !== "string" || (body.message.trim().length === 0 && !attachmentOnly)) {
      return sendJson(response, 400, { error: "message must be a non-empty string" });
    }
    if (body.mode !== undefined && (typeof body.mode !== "string" || !["queue", "steer", "sync"].includes(body.mode))) return sendJson(response, 400, { error: "invalid delivery mode" });
    if (body.inputId !== undefined && (typeof body.inputId !== "string" || !body.inputId.trim() || body.inputId.length > 512)) return sendJson(response, 400, { error: "invalid inputId" });
    // A chat command is the owner talking to the herder, not to the agent: it
    // is executed here and never delivered to the harness chat as a message.
    const chatCommand = attachmentIds === undefined ? parseChatCommand(body.message) : null;
    if (chatCommand) {
      if (!chatCommands) return sendJson(response, 503, { ok: false, error: "Команды чата недоступны" });
      const outcome = await chatCommands.handleDirect(chatCommand, harness, id);
      return sendJson(response, outcome.ok ? 200 : 409, {
        ok: outcome.ok,
        admitted: true,
        delivery: "chat-command",
        command: "pilot",
        harness,
        sessionId: id,
        ...(outcome.enabled !== undefined ? { enabled: outcome.enabled } : {}),
        ...(outcome.source ? { source: outcome.source } : {}),
        ...(outcome.reason ? { reason: outcome.reason } : {}),
        reply: outcome.reply,
      });
    }
    if (route.kind === "scoped" && (body.humanRequested !== true || typeof body.inputId !== "string" || !["queue", "steer"].includes(String(body.mode)))) {
      return sendJson(response, 400, { error: "Project-scoped message requires explicit human intent, stable inputId, and queue or steer mode." });
    }
    let images: import("../types/index.js").MessageImage[];
    try {
      if (body.imageIds !== undefined && !capabilities?.imageInput) throw new Error("Эта среда пока не принимает изображения.");
      if (body.attachmentIds !== undefined && !capabilities?.fileInput) throw new Error("Эта среда пока не принимает файлы.");
      images = await sessionImages!.resolve(harness, id, attachmentIds);
    } catch (error) { return sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) }); }
    if (body.humanRequested === true && route.kind !== "scoped" && isAutopilotHarness(harness)) {
      const target = await adapters.get(harness)?.getSession(id);
      if (!target || target.id !== id || target.harness !== harness) return sendJson(response, 409, { error: "Точная сессия для уточнения цели не подтверждена." });
      try {
        await recordGoalHumanInput({ harness, sessionId: id, cwd: target.cwd, text: body.message,
          inputId: typeof body.inputId === "string" ? body.inputId : undefined, hasImages: images.length > 0 });
      } catch (error) {
        return sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) });
      }
    }
    if (route.kind === "scoped" || (body.humanRequested === true && (body.mode === "queue" || body.mode === "steer") && body.inputId !== undefined)) {
      if (!userMessageDelivery) return sendJson(response, 503, { error: "Надёжная очередь сообщений недоступна" });
      const deliveryRoute: UserMessageRoute | undefined = route.kind === "scoped" ? { adapter: route.adapter, supervisor: sessionSupervisor } : undefined;
      try {
        const input = { harness, sessionId: id, inputId: body.inputId as string, message: body.message, mode: body.mode as "queue" | "steer", images };
        const receipt = harness === "minimax-code"
          ? await userMessageDelivery.submitMinimaxExecPolicy(input, deliveryRoute)
          : userMessageDelivery.submit(input, deliveryRoute);
        return sendJson(response, receipt.pending ? 202 : receipt.ok ? 200 : 502, receipt);
      } catch (error) {
        return sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) });
      }
    }
    return sendOperationResult(response, await sessionSupervisor.sendMessage(harness, id, {
      message: body.message,
      origin: body.humanRequested === true ? "human" : "automation",
      images,
      queue: body.mode === "queue",
      steer: body.mode === "steer",
      inputId: typeof body.inputId === "string" ? body.inputId : undefined,
    }));
  }

  const convertMatch = url.pathname.match(/^\/api\/sessions\/([^/]+)\/([^/]+)\/convert$/);
  if (convertMatch && request.method === "POST") {
    const harness = decodeURIComponent(convertMatch[1]) as HarnessType;
    const sessionId = decodeURIComponent(convertMatch[2]);
    const body = await readJson(request);
    const to = typeof body.to === "string" ? body.to as HarnessType : undefined;
    if (to !== "opencode") return sendJson(response, 400, { error: "Доступен перевод только в OpenCode." });
    if (harness !== "codex") return sendJson(response, 400, { error: "Перевод в OpenCode доступен только для сессий Codex." });
    const route = await resolveSessionRoute(harness, sessionId);
    if (route.kind === "deny") return sendJson(response, 409, { error: "Project-scoped session binding could not be verified." });
    if (route.kind === "scoped" && !route.supervisor) return sendJson(response, 503, { error: "Scoped session read port is unavailable." });
    const details = route.kind === "scoped" ? await route.supervisor!.getSessionDetails(harness, sessionId, { limit: 50, history: "auto" })
      : await supervisor.getSessionDetails(harness, sessionId, { limit: 50, history: "auto" });
    if (!details) return sendJson(response, 404, { error: "Сессия не найдена." });
    const nativeSessionId = typeof details.session.meta?.nativeSessionId === "string" ? details.session.meta.nativeSessionId : sessionId;
    const readingSupervisor = route.kind === "scoped" ? route.supervisor! : supervisor;
    const result = await supervisor.convertSession({
      sessionId: nativeSessionId,
      from: harness,
      to,
      projectPath: details.session.cwd || undefined,
    });
    if (!result.success) {
      return sendJson(response, 502, {
        ok: false,
        from: harness,
        to,
        error: result.error || "Не удалось перевести сессию в OpenCode.",
        warnings: result.warnings,
      });
    }
    // The conversation was written into the OpenCode database. Whether the
    // running OpenCode server serves that row is a separate fact, and it is
    // measured against that server rather than assumed.
    const visible = await opencodeSessionVisibility(readingSupervisor, result.targetSessionId, details.session.cwd || undefined);
    return sendJson(response, 200, {
      ok: true,
      from: harness,
      to,
      // What was carried over to the new session.
      transferred: {
        messageCount: result.messageCount,
        targetSessionId: result.targetSessionId,
        targetPath: result.targetPath,
      },
      // What the running OpenCode server shows about that new session.
      visibleInOpenCode: visible.visible,
      visibilityCause: visible.cause,
      visibilityNote: visible.note,
      // What stays where it was: the original session is never moved or removed.
      stayed: {
        sessionId,
        harness,
        path: details.session.cwd || undefined,
      },
      warnings: result.warnings,
    });
  }
  if (request.method === "POST" && url.pathname === "/api/conversions") {
    const body = await readJson(request);
    if (typeof body.sessionId !== "string" || typeof body.from !== "string" || typeof body.to !== "string") {
      return sendJson(response, 400, { error: "sessionId, from, and to are required" });
    }
    const input: ConvertSessionInput = {
      sessionId: body.sessionId,
      from: body.from as HarnessType,
      to: body.to as HarnessType,
      projectPath: optionalString(body.projectPath),
      searchPaths: Array.isArray(body.searchPaths) ? body.searchPaths.filter((path): path is string => typeof path === "string") : undefined,
    };
    if (jobs) {
      const job = jobs.start({
        kind: "session-convert",
        ownerSessionId: body.ownerSessionId && typeof body.ownerSessionId === "string" ? body.ownerSessionId : undefined,
        run: async ({ signal, progress }) => {
          progress(0.05, "Reading source session");
          if (signal.aborted) throw new Error("cancelled");
          const result = await supervisor.convertSession(input);
          if (!result.success) throw new Error(result.error || "session conversion failed");
          return result;
        },
      });
      return sendJson(response, 202, { job });
    }
    const result = await supervisor.convertSession(input);
    return sendJson(response, result.success ? 200 : 502, result);
  }
  if (request.method === "POST" && url.pathname === "/api/conversions/hermes-export") {
    const body = await readJson(request);
    if ((body.target !== "codex" && body.target !== "opencode" && body.target !== "claude") || body.export === undefined) {
      return sendJson(response, 400, { error: "target (codex, opencode, or claude) and export are required" });
    }
    const result = convertHermesExport({ target: body.target, export: body.export });
    return sendJson(response, result.conversation ? 200 : 422, result);
  }

  sendJson(response, 404, { error: "Not found" });
}

function isOwnerLoopbackMcpRequest(request: IncomingMessage): boolean {
  if (request.headers.authorization || request.headers.cookie) return false;
  const remote = request.socket.remoteAddress;
  if (!remote || !["127.0.0.1", "::1", "::ffff:127.0.0.1"].includes(remote)) return false;
  let host: string;
  try { host = new URL(`http://${request.headers.host ?? ""}`).hostname.toLowerCase(); }
  catch { return false; }
  if (!["127.0.0.1", "localhost", "[::1]", "::1"].includes(host)) return false;
  const origin = request.headers.origin;
  if (origin) {
    try { if (new URL(origin).host.toLowerCase() !== request.headers.host?.toLowerCase()) return false; }
    catch { return false; }
  }
  return true;
}

function validSourceSessions(value: unknown): boolean {
  return value === undefined || (Array.isArray(value) && value.length <= 32 && value.every((ref) => ref && typeof ref === "object" && !Array.isArray(ref)
    && ["codex", "zcode", "opencode", "fast-agent"].includes(ref.harness) && typeof ref.sessionId === "string" && ref.sessionId.trim().length > 0 && ref.sessionId.length <= 512 && !hasControlCharacters(ref.sessionId)
    && (ref.hostId === undefined || (typeof ref.hostId === "string" && /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/u.test(ref.hostId)))));
}

function validProjectLaunchSourceSessions(value: unknown): boolean {
  return value === undefined || (Array.isArray(value) && value.every((ref) =>
    typeof ref.hostId === "string" && /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/u.test(ref.hostId)));
}

function validSourceSessionFields(value: Record<string, unknown>): boolean {
  const sourceSessionId = value.sourceSessionId;
  const sourceHarness = value.sourceHarness;
  return (sourceSessionId === undefined || (typeof sourceSessionId === "string" && sourceSessionId.trim().length > 0 && sourceSessionId.length <= 512 && !hasControlCharacters(sourceSessionId)))
    && (sourceHarness === undefined || (typeof sourceHarness === "string" && ["codex", "zcode", "opencode", "fast-agent"].includes(sourceHarness)));
}

function hasControlCharacters(value: string): boolean {
  return /[\u0000-\u001f\u007f]/u.test(value);
}

/**
 * The service of the hooks of the product.
 *
 * One service per process, so the cache of the state of the lever is shared
 * by every request instead of being rebuilt for each of them.
 */
/** The harness view plus the durable browser inventory of the browser
 * harnesses: how many chats the passive listing already sees on disk. */
async function withBrowserInventory(view: HarnessRuntimeView): Promise<HarnessRuntimeView> {
  const harnesses = view.harnesses.map((harness) => ({ ...harness }));
  await Promise.all(harnesses.map(async (harness) => {
    if (harness.id !== "chatgpt" && harness.id !== "zai") return;
    const summary = await browserChatInventorySummary(harness.id);
    if (summary) harness.inventory = summary;
  }));
  return { ...view, harnesses };
}

let harnessRuntimeSettingsStore: HarnessRuntimeSettingsStore | undefined;
let harnessRuntimeSettingsStoreDirectory = "";

function harnessRuntimeSettingsStoreOf(): HarnessRuntimeSettingsStore {
  // The store follows the runtime state directory like the hooks service: a
  // node that moves its state must not keep the switches of another one.
  const directory = resolveAutopilotStateDir();
  if (!harnessRuntimeSettingsStore || harnessRuntimeSettingsStoreDirectory !== directory) {
    harnessRuntimeSettingsStore = HarnessRuntimeSettingsStore.forRuntime();
    harnessRuntimeSettingsStoreDirectory = directory;
  }
  return harnessRuntimeSettingsStore;
}

let hooksService: HooksService | undefined;
let hooksServiceDirectory = "";

function hooksServiceOf(): HooksService {
  // The service follows the runtime state directory: a node that moves its
  // state must not keep a lever of another directory.
  const directory = resolveAutopilotStateDir();
  if (!hooksService || hooksServiceDirectory !== directory) {
    hooksService = HooksService.forRuntime();
    hooksServiceDirectory = directory;
  }
  return hooksService;
}

/**
 * Does the optional hooks runtime of the herder run at all?
 *
 * The switch is read from the durable document of the node, so it survives a
 * restart and it is the same answer for every caller. A state that cannot be
 * read runs no hook: an optional integration never comes back by itself.
 */
async function hooksRuntimeEnabled(): Promise<boolean> {
  const read = await hooksServiceOf().readProhibitions();
  return read.known && read.hooksEnabled;
}

/**
 * Whether the request may change the lever of the owner.
 *
 * The panel is served by the same origin it is addressed to, and the loopback
 * of the node carries no credential of another site. A change from another
 * origin is refused: the lever of the owner must not be movable from a page
 * of somebody else.
 */
function isHooksOwnerRequest(request: IncomingMessage): boolean {
  const origin = request.headers.origin;
  if (typeof origin !== "string" || !origin) {
    return ["127.0.0.1", "::1", "::ffff:127.0.0.1"].includes(request.socket.remoteAddress ?? "");
  }
  try {
    return new URL(origin).host.toLowerCase() === (request.headers.host ?? "").toLowerCase();
  } catch {
    return false;
  }
}

async function readJson(request: IncomingMessage, maxBytes = 1_000_000): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of request) {
    const buffer = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    size += buffer.length;
    if (size > maxBytes) throw new Error("Request body is too large");
    chunks.push(buffer);
  }
  if (chunks.length === 0) return {};
  const value: unknown = JSON.parse(Buffer.concat(chunks).toString("utf8"));
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("JSON body must be an object");
  return value as Record<string, unknown>;
}

function optionalString(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function boundedHealthIdentifier(value: unknown, field: string): string {
  if (typeof value !== "string" || !/^[A-Za-z0-9._:-]{1,128}$/.test(value)) {
    throw new Error(`health remediation ${field} must be a bounded identifier`);
  }
  return value;
}

function contentTypeFor(path: string): string {
  switch (extname(path)) {
    case ".js": return "text/javascript; charset=utf-8";
    case ".css": return "text/css; charset=utf-8";
    case ".map": return "application/json; charset=utf-8";
    case ".svg": return "image/svg+xml";
    default: return "application/octet-stream";
  }
}

function isUuid(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(value);
}

/** Notice's historical selection hashes have UUID shape but non-RFC variant bits.
 * Result references are opaque: validate their exact shape, never rewrite them.
 * Request identities continue to use the strict UUID check above.
 */
function isOpaqueHumanResultRef(value: unknown): value is string {
  return typeof value === "string" && value.length === 36
    && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
}

function sendJson(response: ServerResponse, status: number, body: unknown): void {
  response.writeHead(status, { "content-type": "application/json; charset=utf-8" });
  response.end(JSON.stringify(body));
}

function sendOperationResult(response: ServerResponse, result: { ok: boolean; error?: string; sessionId?: string }): void {
  sendJson(response, result.ok ? 200 : 502, result);
}

function sendNamedSessionResult(
  response: ServerResponse,
  result: { ok: boolean; error?: string },
): void {
  const conflict = result.error?.startsWith("Ambiguous named session") || result.error?.includes("already exists");
  sendJson(response, result.ok ? 200 : conflict ? 409 : 502, result);
}

/** The age of the running evidence that makes a session stale for the operator. */
const STALE_RUNNING_AFTER_MS = 15 * 60_000;

/** The sessions already asked about: one question per stale session per process. */
const staleRunningAsked = new Set<string>();
let staleRunningProducer: Promise<AskHumanProducer | undefined> | undefined;

/**
 * Ask the operator about one stale-running session.
 *
 * The stale fact is the only trigger, and the same session is never asked
 * twice from one process. The delivery goes through the existing Notice
 * producer, so the question lands in the same scope as every other human
 * question and the answer returns through the existing completion path.
 */
async function reportStaleRunningSession(harness: string, sessionId: string, details: SessionDetails): Promise<void> {
  const key = `${harness}:${sessionId}`;
  if (staleRunningAsked.has(key)) return;
  const lifecycle = lifecycleEntryFor(harness, sessionId);
  const progress = buildIntegratorProgress({
    now: Date.now(),
    staleAfterMs: STALE_RUNNING_AFTER_MS,
    details,
    ...(lifecycle ? { lifecycle } : {}),
  });
  if (progress.state !== "stale_running") return;
  staleRunningAsked.add(key);
  try {
    staleRunningProducer ??= loadAskHumanProducer(process.env);
    const producer = await staleRunningProducer;
    if (!producer) { staleRunningAsked.delete(key); return; }
    await deliverStaleRunningQuestion(progress, {
      harness,
      session_id: sessionId,
      ...(details.session.cwd ? { cwd: details.session.cwd } : {}),
    }, {
      endpoint: producer.endpoint,
      token: producer.token,
      project: producer.project,
      recipient: producer.recipient,
      ...(producer.allowedActors ? { allowedActors: producer.allowedActors } : {}),
    });
  } catch (error) {
    staleRunningAsked.delete(key);
    console.error(`[agent-herder] the stale running question for ${key} was not delivered: ${error instanceof Error ? error.message : String(error)}`);
  }
}
