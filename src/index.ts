#!/usr/bin/env node
import { createCatalogCache } from "./model-catalog/cache.js";
import { isMainEntrypoint } from "./main-entrypoint.js";
import { registerProjectReleaseTools } from "./mcp/project-release-tools.js";
import { nativeAutopilotCommand } from "./autopilot/native-command.js";
import { runAutopilotCommand } from "./autopilot-runner.js";
import { AutoCompactStore } from "./autocontinue/auto-compact.js";
import { randomUUID } from "node:crypto";

import { McpServer } from "@modelcontextprotocol/server";
import { z } from "zod";
import { homedir,hostname } from "node:os";
import { join } from "node:path";
import { readFile } from "node:fs/promises";
import { readFileSync } from "node:fs";
import { QaControlBackend } from "./qa-control.js";

import { HarnessAdapter,type SendMessageResult,type AgentSession } from "./types/index.js";
import { OpenCodeAdapter,ClaudeCodeAdapter,ClaudeSDKAdapter,CodexAdapter,CodexAppServerAdapter,AcpAdapter,HermesAdapter,ZcodeAdapter,FastAgentFileAdapter,MinimaxCodeAdapter,loadBrowserChatProviderAdapter } from "./adapters/index.js";
import { applyExternalAdapterOverrides,applyExternalAdapterOverridesToLiveAdapters } from "./adapters/external-registry.js";
import { HumanRequestRegistry } from "./human-request/index.js";
import { ChoiceRegistry } from "./autopilot/choice-registry.js";
import { AutopilotPolicyStore,resolveAutopilotPolicyStorePath } from "./autopilot/policy-store.js";
import { adoptLegacyAutopilotState,resolveAutopilotStateDir,resolveHumanRequestStorePath } from "./autopilot/state-dir.js";
import { AutopilotSessionStore,type AutopilotHarness } from "./autopilot/session-store.js";
import { AutomationLaunchPolicyStore } from "./automation-launch-policy.js";
import { IntegratorSessionBindingStore } from "./integrator-session-binding.js";
import { IntegratorFleetRuntime } from "./integrator-fleet-runtime.js";
import { SessionAutostartStore,UnfinishedSessionStore,type SessionCompletionJudge,type UnfinishedSessionNotice } from "./autopilot/unfinished-session-launcher.js";
import { createIncidentUpdateSink,deliverIncidentQuestion } from "./autopilot/notice-incident.js";
import { createNoticePlacePayload,createNoticePlaceSink,drainPendingNotices,loadReceiptStore,persistReceiptStore,type PendingHumanQuestion } from "./autopilot/index.js";
import { buildAskHumanRequest } from "./human-request/notice-question.js";
import { describeAskHumanProducer,loadAskHumanProducer,type AskHumanProducer } from "./human-request/ask-human-producer.js";
import { acquireLock } from "./autopilot-hook.js";
import { AgentHerderSessionConverter } from "./session-convert.js";
import { SessionSupervisor } from "./session-supervisor.js";
import { getHumanStopStore } from "./human-stop-store.js";
import { LineageStore } from "./lineage-store.js";
import { AdapterRegistry,type AdapterFactory } from "./adapter-registry.js";
import { boundResumeReceiptQuery } from "./web/server.js";
import { SettingsStore } from "./web/settings-store.js";
import { runSettingsCommand as runSettingsCommandShared } from "./settings-management.js";
import { AgentResumeClient,type ResumeReceipt,type ResumeTransportRequest } from "./resume-transport.js";
import { registerFleetNodeTools } from "./mesh/fleet-node.js";
import {
commonSettingsService,
registerCommonSettingsTools
} from "./common-settings/index.js";
import { hooksLeverFromStore } from "./common-settings/index.js";
import { HooksProhibitionsStore,isHookKind,type HookKind } from "./hooks/index.js";
import { fleetPolicyRevisionLedgerPath } from "./mesh/fleet-policy-revision.js";
import type { ProjectModelPolicyState } from "./project-model-delivery-gate.js";
import { createConfiguredBrowserWakeService } from "./browser-wake.js";
import { coordinationNotes } from "./coordination-notes.js";
import { herderEvents,type HerderEventBus } from "./herder-events.js";
import { herderJobs,type HerderJobRegistry } from "./herder-jobs.js";
import { harnessEventHealth } from "./harness-event-health.js";
import { registerHerderResources } from "./mcp/resources.js";
import { registerDeliveryResponseResource,type DeliveryResponseResourceBinding } from "./mcp/delivery-response-resources.js";
import { createDeliveryResponseOwnerReader } from "./mcp/delivery-response-owner-routing.js";
import { registerControlPlaneTools } from "./mcp/control-plane-tools.js";
import { registerResumeAfterTools } from "./mcp/resume-after-tools.js";
import { registerWaitTool } from "./mcp/wait-tools.js";
import { registerWorkflowTools } from "./mcp/workflow-tools.js";
import { WorkflowService } from "./workflows/service.js";
import { type CanonicalAutomationClient } from "./canonical-herder.js";
import { CanonicalBrowserActions } from "./adapters/canonical-browser-actions.js";
import type { ResumeAfterBackend } from "./resume-after.js";
import type { CadenceScheduler } from "./cadence-scheduler.js";
import { registerCadenceTools } from "./mcp/cadence-tools.js";
import { registerHumanRequestTools } from "./mcp/human-request-tools.js";
import { createPermissionNoticeObserver } from "./permission-control/notice-bridge.js";
import { createNativeUserInputNoticeObserver } from "./human-request/native-user-input-notice.js";
import { createAsyncUserInputNoticeObserver } from "./human-request/async-user-input-notice.js";
import { registerCdpTools } from "./mcp/cdp-tools.js";
import { registerChatGptWakeTools } from "./mcp/chatgpt-wake-tools.js";
import { createUserIoDotBinding,registerUserIoDotTools,type UserIoDotBinding } from "./mcp/userio-dot-tools.js";
import { WakeBindingStore } from "./chatgpt-wake-binding.js";
import { registerSessionTools } from "./mcp/session-tools.js";
import { withCatalogProjection } from "./mcp/catalog-projection.js";
import { withToolConsolidation } from "./mcp/tool-consolidation.js";
import { UserMessageDelivery } from "./user-message-delivery.js";
import { SessionQueueControlGateway } from "./session-queue-control-gateway.js";
import { registerResourceOwnershipTools } from "./mcp/resource-ownership-tools.js";
import { registerHarnessMeshTools } from "./mesh/register-tools.js";
import { trustedMeshIngressFromMcpAuthInfo } from "./mesh/authenticated-ingress.js";
import { localCodexHealth } from "./mesh/fleet-codex-health.js";
import { FleetDirectTransport,fleetPeers } from "./mesh/fleet-direct-transport.js";
import { registerWorkspaceTools } from "./mesh/workspace-tools.js";
import { registerFleetFileTools } from "./mesh/fleet-file-tools.js";
import { registerBackgroundTools } from "./mcp/background-tools.js";
import { registerRagTools } from "./mcp/rag-tools.js";
import { registerActiveSessionTools } from "./mcp/active-session-tools.js";
import { registerSessionWorkspaceTools } from "./session-workspaces-tools.js";
import { registerSessionSearchTools } from "./mcp/session-search-tools.js";
import { registerHealthTool } from "./mcp/health-tool.js";
import { captureDeliveryResponseBaseline,nativeDeliveryResponseComplete,nativeDeliveryResponseCompleteByInput,waitForDeliveryResponse,type DeliveryResponseTarget } from "./session-delivery-response.js";
import type { CdpChatCapabilities,CdpChatDriver } from "./cdp-chat.js";
import { ALL_CDP_CHAT_CAPABILITIES,CdpChatClient } from "./cdp-chat.js";
import { ChatGptAccountArchive } from "./chatgpt-account-archive.js";
import { ChatGptHistoryArchive } from "./chatgpt-history-archive.js";
import { type TrustedOperatorProfile } from "./codex-trusted-transport.js";
import { createCodexAppServerConfig } from "./codex-composition.js";

/**
 * The store of the settings of this node.
 *
 * The web, the MCP tool of the node and the command of the settings use this
 * one store, so a change made through any of them is the same change and lands
 * in the same audit journal.
 */
const settingsStore = new SettingsStore();

// ===== Configuration from environment =====

const ENABLE_OPENCODE = parseEnvBool(process.env.ENABLE_OPENCODE, true);
const ENABLE_CLAUDE = parseEnvBool(process.env.ENABLE_CLAUDE, true);
const ENABLE_CLAUDE_SDK = parseEnvBool(process.env.ENABLE_CLAUDE_SDK, true);
const ENABLE_CODEX = parseEnvBool(process.env.ENABLE_CODEX, true);
const CODEX_TRANSPORT = process.env.CODEX_TRANSPORT || "app-server";
const ENABLE_QODER = parseEnvBool(process.env.ENABLE_QODER, true);
const ENABLE_HERMES = parseEnvBool(process.env.ENABLE_HERMES, true);
const ENABLE_ZCODE = parseEnvBool(process.env.ENABLE_ZCODE, true);
const ENABLE_FAST_AGENT = parseEnvBool(process.env.ENABLE_FAST_AGENT, false);
const ENABLE_MINIMAX_CODE = parseEnvBool(process.env.ENABLE_MINIMAX_CODE, true);
const ACP_AGENT_COMMAND = process.env.ACP_AGENT_COMMAND;
const LAZY_ADAPTERS = new Set(["codex", "hermes"]);
let trustedOperatorProfile: TrustedOperatorProfile | undefined;

function parseEnvBool(val: string | undefined, fallback: boolean): boolean {
  if (!val) return fallback;
  return val === "1" || val === "true" || val === "yes";
}

/** Resolve the currently configured task judge for every batch operation. */
export function createDynamicSessionCompletionJudge(
  getClient: (model?: string) => Promise<SessionCompletionJudge>,
  getModel?: () => Promise<string>,
): SessionCompletionJudge {
  const currentClient = async () => getClient(getModel ? await getModel() : undefined);
  return {
    async decide(input) {
      return (await currentClient()).decide(input);
    },
    async plan(input) {
      const plan = (await currentClient()).plan;
      if (!plan) throw new Error("Configured session judge does not support batch planning");
      return plan(input);
    },
    async reconcile(input) {
      const reconcile = (await currentClient()).reconcile;
      if (!reconcile) throw new Error("Configured session judge does not support batch reconciliation");
      return reconcile(input);
    },
  };
}

/** Read an operator-selected credential file without placing its value in config or argv. */
export async function readCredentialFile(path: string | undefined): Promise<string | undefined> {
  if (!path?.trim()) return undefined;
  const value = (await readFile(path.trim(), "utf8")).trim();
  if (!value) throw new Error(`Credential file is empty: ${path.trim()}`);
  return value;
}

function parseReasoningEffort(value: string | undefined): "low" | "high" | "max" | undefined {
  const normalized = value?.trim().toLowerCase();
  if (!normalized) return undefined;
  if (normalized === "low" || normalized === "high" || normalized === "max") return normalized;
  throw new Error("AGENT_HERDER_UNFINISHED_JUDGE_REASONING_EFFORT must be low, high, or max");
}

// ===== Create adapters =====

const adapters = new Map<string, HarnessAdapter>();
// One Autopilot state seam for the daemon, the Stop hook and the runner. Legacy
// state is adopted once instead of being reset, so live sessions, pending
// questions and pending choices survive this unification.
const autopilotStateDir = resolveAutopilotStateDir();
const autopilotStateReady = adoptLegacyAutopilotState(autopilotStateDir);
const humanRequests = new HumanRequestRegistry(resolveHumanRequestStorePath(autopilotStateDir));
const permissionObserver = createPermissionNoticeObserver(humanRequests);
const nativeInputObserver = createNativeUserInputNoticeObserver(humanRequests);
const asyncInputObserver = createAsyncUserInputNoticeObserver(humanRequests);
const permissionNoticeObserver = {
  async onEvent(adapter: HarnessAdapter, event: import("./types/index.js").HarnessEvent) {
    await Promise.all([permissionObserver.onEvent(adapter, event), nativeInputObserver.onEvent(adapter, event), asyncInputObserver.onEvent(adapter, event)]);
  },
  async reconcileInitialSnapshot(adapter: HarnessAdapter, sessions: AgentSession[]) {
    const results = await Promise.all([
      permissionObserver.reconcileInitialSnapshot(adapter, sessions),
      nativeInputObserver.reconcileInitialSnapshot(adapter, sessions),
      asyncInputObserver.reconcileInitialSnapshot(adapter, sessions),
    ]);
    return results.every(Boolean);
  },
  reconcileSessionSnapshot: asyncInputObserver.reconcileInitialSnapshot,
};
const choiceRegistry = new ChoiceRegistry(process.env.AGENT_HERDER_AUTOPILOT_CHOICE_STORE || join(autopilotStateDir, "choices.json"));
const autopilotPolicyStore = new AutopilotPolicyStore(resolveAutopilotPolicyStorePath(autopilotStateDir));
const autopilotSessionStore = new AutopilotSessionStore(join(autopilotStateDir, "sessions.json"));
const unfinishedSessionStore = new UnfinishedSessionStore(
  process.env.AGENT_HERDER_UNFINISHED_SESSION_STORE || join(autopilotStateDir, "unfinished-sessions.json"),
);
const sessionAutostartStore = new SessionAutostartStore(
  process.env.AGENT_HERDER_SESSION_AUTOSTART_SETTINGS || join(autopilotStateDir, "session-autostart.json"),
);
const autoCompactStore = new AutoCompactStore(join(autopilotStateDir, "auto-compact.json"));
const automationLaunchPolicyStore = new AutomationLaunchPolicyStore(join(autopilotStateDir, "automation-launch-policy.json"));
// The lever of the owner over the prohibitions of the hooks. It is the
// same durable state as the launch policy beside it, and it travels in
// the common document of the fleet — the lever of the automation is a
// different thing and is not touched here.
const hooksProhibitionsStore = HooksProhibitionsStore.at(autopilotStateDir);

/**
 * The lever of the hooks as the common document sees it.
 *
 * The store of the hooks accepts only the known kinds of hooks, while the
 * common document carries the names as strings: the names are checked here, so
 * an unknown name is dropped instead of written into the lever.
 */
const hooksLeverStore = {
  readState: () => hooksProhibitionsStore.readState(),
  apply: (change: {
    source: "owner";
    actor?: string;
    prohibitionsEnabled?: boolean;
    disabledHooks?: string[];
    reason?: string;
  }) =>
    hooksProhibitionsStore.apply({
      ...change,
      disabledHooks: change.disabledHooks?.filter((hook): hook is HookKind => isHookKind(hook)),
    }),
};
const integratorSessionBindingStore = new IntegratorSessionBindingStore({ persistencePath: join(autopilotStateDir, "integrator-session-bindings.json") });
// Explicit owner-persisted adoptions for legacy OpenCode rows: a JSON array of
// exact tuples {operationId, nativeSessionId, launchCwd, rootIdentity,
// policyRevision} taken from the owner's durable original-evidence readback.
// Absent file → no adoptions; every legacy scope_missing row fails closed.
const legacyScopeAdoptions = (() => {
  const path = process.env.AGENT_HERDER_OPENCODE_SCOPE_ADOPTIONS?.trim()
    || join(autopilotStateDir, "opencode-legacy-scope-adoptions.json");
  try {
    const parsed = JSON.parse(readFileSync(path, "utf8"));
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return []; // No adoption file: every legacy scope_missing row fails closed.
  }
})();
const processCatalog = createCatalogCache();
const integratorFleetRuntime = new IntegratorFleetRuntime({
  readRouteModels: async harness => (await processCatalog(adapters.get(harness) ?? {type: harness})).models.map(model => model.id),
  policyStore: automationLaunchPolicyStore, bindingStore: integratorSessionBindingStore, codexBin: process.env.CODEX_BIN, legacyScopeAdoptions });
// The per-project model gate reads the same stored document as the launcher,
// so a denied model is refused at every place a model can be applied.
const readLaunchPolicyForGate = async () => {
  const loaded = await automationLaunchPolicyStore.load();
  return loaded.kind === "valid" ? loaded.policy : undefined;
};
// The node says which version of the policy of the launch it holds right now,
// so the fleet can tell a node that applied the wanted version from a node
// that holds another one. The document is read at the moment of the answer,
// and no copy of it is kept.
const readLaunchPolicyRevision = async () => {
  const loaded = await automationLaunchPolicyStore.readDocument();
  return { kind: loaded.kind, appliedRevision: loaded.etag };
};
// A delivery may not start work in a project that restricts models, so the
// delivery gate needs the state of the document and not only its content: an
// unreadable policy is not a permission.
const readLaunchPolicyStateForGate = async (): Promise<ProjectModelPolicyState> => {
  const loaded = await automationLaunchPolicyStore.load().catch((error: unknown) => ({ kind: "invalid" as const, error: error instanceof Error ? error.message : String(error) }));
  if (loaded.kind === "valid") return { kind: "valid", policy: loaded.policy };
  if (loaded.kind === "absent") return { kind: "absent" };
  return { kind: "invalid", error: loaded.error };
};
const humanStopStore = getHumanStopStore();
const herderGenerationId=`process-${process.pid}-${randomUUID()}`;
const persistNativeOwner:NonNullable<import("./adapters/zcode.js").ZcodeAdapterOptions["persistNativeOwner"]>=async(id,proof,current)=>{
  if(await humanStopStore.isHeld("zcode",id))return false;
  return unfinishedSessionStore.recordNativeOwnerProof(id,proof,current);
};
const lineageStore = new LineageStore(join(process.env.XDG_DATA_HOME || join(homedir(), ".local", "share"), "agent-herder", "lineage.json"));
const browserWakeService = createConfiguredBrowserWakeService(process.env);
const adapterFactories = new Map<string, AdapterFactory>();
const adapterRegistry = new AdapterRegistry(
  adapters,
  process.env.AGENT_HERDER_ADAPTER_REGISTRY || ".agent-herder/adapters.json",
);

const openCodeModelProviderResolver = () => ({
  omniRouteBaseUrl: process.env.AGENT_HERDER_OMNIROUTE_BASE_URL,
  omniRouteApiKey: process.env.OMNIROUTE_API_KEY,
  omniRouteManagementToken: process.env.AGENT_HERDER_OMNIROUTE_MANAGEMENT_TOKEN,
  omniRouteCliToken: process.env.AGENT_HERDER_OMNIROUTE_CLI_TOKEN,
});
function configureAdapterRegistry(browserActions?: CanonicalBrowserActions): void {
  adapterFactories.set("opencode", () => new OpenCodeAdapter({
    baseUrl: process.env.OPENCODE_URL,
    password: process.env.OPENCODE_SERVER_PASSWORD,
    modelProviderResolver: openCodeModelProviderResolver(),
  }));
  adapterFactories.set("claude", () => ENABLE_CLAUDE_SDK ? new ClaudeSDKAdapter() : new ClaudeCodeAdapter({ claudeBin: process.env.CLAUDE_BIN }));
  adapterFactories.set("codex", () => CODEX_TRANSPORT === "cli"
    ? new CodexAdapter({ codexBin: process.env.CODEX_BIN, codexDir: process.env.CODEX_DATA_DIR })
    : new CodexAppServerAdapter({ ...createCodexAppServerConfig(trustedOperatorProfile, process.env), fleetCodexHealth: !process.env.CODEX_APP_SERVER_SOCKET && fleetPeers().some(peer => peer.hostId === hostname()) ? localCodexHealth : undefined }));
  adapterFactories.set("qoder", () => new AcpAdapter({
    profile: "qoder", harness: "qoder", command: process.env.QODER_BIN || "qodercli",
    args: [...parseArgs(process.env.QODER_ARGS, "QODER_ARGS"), "--acp", ...(process.env.QODER_MODEL ? ["--model", process.env.QODER_MODEL] : [])],
    cwd: process.env.QODER_CWD || process.cwd(), catalogArgs: parseArgs(process.env.QODER_ARGS, "QODER_ARGS"), modelIds: parseCsv(process.env.QODER_MODELS, []),
  }));
  adapterFactories.set("hermes", () => new HermesAdapter({
    hermesBin: process.env.HERMES_BIN,
    cwd: process.env.HERMES_CWD,
    jobProvider: process.env.HERMES_HEALTH_PROVIDER || "openai-codex",
    jobReasoning: process.env.HERMES_HEALTH_REASONING || "high",
    jobToolsets: process.env.HERMES_HEALTH_TOOLSETS || "terminal",
  }));
  adapterFactories.set("zcode", () => new ZcodeAdapter({
    controllerGenerationId:herderGenerationId,persistNativeOwner,
    command: process.env.ZCODE_SERVER_NODE,
    args: process.env.ZCODE_SERVER_ENTRY ? [process.env.ZCODE_SERVER_ENTRY] : undefined,
    cwd: process.env.ZCODE_CWD, modelIds: parseCsv(process.env.ZCODE_MODELS, []),
  }));
  adapterFactories.set("fast-agent", () => new FastAgentFileAdapter({
    home: process.env.FAST_AGENT_HOME || join(homedir(), ".fast-agent"),
    cwd: process.env.FAST_AGENT_CWD || process.cwd(),
  }));
  adapterFactories.set("chatgpt", () => loadBrowserChatProviderAdapter("chatgpt", undefined, browserActions));
  adapterFactories.set("zai", () => loadBrowserChatProviderAdapter("zai", undefined, browserActions));
  adapterFactories.set("minimax-code", () => new MinimaxCodeAdapter({
    sessionStore: process.env.MINIMAX_CODE_SESSION_STORE,
    cwd: process.env.MINIMAX_CODE_CWD,
  }));
  // Env-configured external adapter processes (AHAP) may take over any harness;
  // a binary that cannot start leaves the builtin factory in place.
  applyExternalAdapterOverrides(adapterFactories);
  for (const definition of [
    ["opencode", "OpenCode", "OpenCode HTTP control adapter", ENABLE_OPENCODE],
    ["claude", "Claude", "Claude SDK or CLI adapter", ENABLE_CLAUDE],
    ["codex", "Codex", "Codex app-server or CLI adapter", ENABLE_CODEX],
    ["qoder", "Qoder", "Qoder ACP adapter", ENABLE_QODER],
    ["hermes", "Hermes", "Hermes MCP adapter", ENABLE_HERMES],
    ["zcode", "ZCode", "ZCode app-server adapter", ENABLE_ZCODE],
    ["fast-agent", "Fast Agent", "Fast Agent persisted session observer and launcher", ENABLE_FAST_AGENT],
    ["chatgpt", "ChatGPT", "Browser ChatGPT: native route IDs and separate CDP archive", true],
    ["zai", "Z.ai", "Browser Z.ai: sidebar identities and generation-aware queue", true],
    ["minimax-code", "MiniMax Code", "MiniMax Code local-runtime session observer", ENABLE_MINIMAX_CODE],
  ] as const) {
    const [id, name, description, defaultEnabled] = definition;
    adapterRegistry.register({ id, name, description, defaultEnabled, factory: adapterFactories.get(id) });
  }
}

function queueAdapterInit(inits: Promise<void>[], id: string, adapter: HarnessAdapter, onError: (error: unknown) => void): void {
  if (LAZY_ADAPTERS.has(id)) return;
  inits.push(adapter.init().catch(onError));
}

async function initAdapterWithRetry(adapter: HarnessAdapter, attempts = 20, delayMs = 500): Promise<void> {
  let lastError: unknown;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      await adapter.init();
      return;
    } catch (error) {
      lastError = error;
      if (attempt < attempts) await new Promise((resolve) => setTimeout(resolve, delayMs));
    }
  }
  throw lastError;
}

async function initAdapters() {
  const inits: Promise<void>[] = [];

  if (adapterRegistry.shouldEnable("opencode", ENABLE_OPENCODE)) {
    const adapter = new OpenCodeAdapter({
      baseUrl: process.env.OPENCODE_URL,
      password: process.env.OPENCODE_SERVER_PASSWORD,
    modelProviderResolver: openCodeModelProviderResolver(),
    });
    adapters.set("opencode", adapter);
    adapterRegistry.registerActive(adapter);
    inits.push(initAdapterWithRetry(adapter).catch((err) => {
      console.error(`[agent-herder] OpenCode adapter failed to init after retries: ${(err as Error).message}`);
      adapters.delete("opencode");
    }));
  }

  if (adapterRegistry.shouldEnable("claude", ENABLE_CLAUDE)) {
    if (ENABLE_CLAUDE_SDK) {
      const sdkAdapter = new ClaudeSDKAdapter();
      inits.push(
        sdkAdapter.init()
          .then(() => {
            adapters.set("claude", sdkAdapter);
            adapterRegistry.registerActive(sdkAdapter);
            console.error("[agent-herder] Claude Agent SDK adapter initialized");
          })
          .catch((err) => {
            console.error(`[agent-herder] Claude SDK adapter failed, trying CLI fallback: ${(err as Error).message}`);
            const cliAdapter = new ClaudeCodeAdapter({
              claudeBin: process.env.CLAUDE_BIN,
            });
            cliAdapter.init()
              .then(() => { adapters.set("claude", cliAdapter); adapterRegistry.registerActive(cliAdapter); })
              .catch((err2) => {
                console.error(`[agent-herder] Claude CLI adapter also failed: ${(err2 as Error).message}`);
              });
          })
      );
    } else {
      const adapter = new ClaudeCodeAdapter({
        claudeBin: process.env.CLAUDE_BIN,
      });
      adapters.set("claude", adapter);
      adapterRegistry.registerActive(adapter);
      inits.push(
        adapter.init().catch((err) => {
          console.error(`[agent-herder] Claude Code adapter failed to init: ${(err as Error).message}`);
          adapters.delete("claude");
        })
      );
    }
  }

  if (adapterRegistry.shouldEnable("codex", ENABLE_CODEX)) {
    if (CODEX_TRANSPORT === "cli") {
      const adapter = new CodexAdapter({
        codexBin: process.env.CODEX_BIN,
        codexDir: process.env.CODEX_DATA_DIR,
      });
      adapters.set("codex", adapter);
      adapterRegistry.registerActive(adapter);
      queueAdapterInit(inits, "codex", adapter, (err) => {
        console.error(`[agent-herder] Codex CLI adapter failed to init: ${(err as Error).message}`);
        adapters.delete("codex");
      });
    } else {
      const nativeAdapter = new CodexAppServerAdapter(createCodexAppServerConfig(trustedOperatorProfile, process.env));
      adapters.set("codex", nativeAdapter);
      adapterRegistry.registerActive(nativeAdapter);
      if (!LAZY_ADAPTERS.has("codex")) inits.push(nativeAdapter.init().catch(async (err) => {
          console.error(`[agent-herder] Codex app-server failed, trying CLI fallback: ${(err as Error).message}`);
          const fallback = new CodexAdapter({
            codexBin: process.env.CODEX_BIN,
            codexDir: process.env.CODEX_DATA_DIR,
          });
          try {
            await fallback.init();
            adapters.set("codex", fallback);
            adapterRegistry.registerActive(fallback);
          } catch (fallbackError) {
            console.error(`[agent-herder] Codex CLI fallback also failed: ${(fallbackError as Error).message}`);
            adapters.delete("codex");
          }
        }));
    }
  }

  if (adapterRegistry.shouldEnable("qoder", ENABLE_QODER)) {
    const qoderArgs = parseArgs(process.env.QODER_ARGS, "QODER_ARGS");
    const model = process.env.QODER_MODEL;
    const adapter = new AcpAdapter({
      profile: "qoder",
      harness: "qoder",
      command: process.env.QODER_BIN || "qodercli",
      args: [...qoderArgs, "--acp", ...(model ? ["--model", model] : [])],
      cwd: process.env.QODER_CWD || process.cwd(),
      catalogArgs: qoderArgs, modelIds: parseCsv(process.env.QODER_MODELS, []),
    });
    adapters.set("qoder", adapter);
    adapterRegistry.registerActive(adapter);
    inits.push(
      adapter.init().catch((err) => {
        console.error(`[agent-herder] Qoder adapter failed to init: ${(err as Error).message}`);
        adapters.delete("qoder");
      })
    );
  }

  if (adapterRegistry.shouldEnable("hermes", ENABLE_HERMES)) {
    const adapter = new HermesAdapter({
      hermesBin: process.env.HERMES_BIN,
      cwd: process.env.HERMES_CWD,
      jobProvider: process.env.HERMES_HEALTH_PROVIDER || "openai-codex",
      jobReasoning: process.env.HERMES_HEALTH_REASONING || "high",
      jobToolsets: process.env.HERMES_HEALTH_TOOLSETS || "terminal",
    });
    adapters.set("hermes", adapter);
    adapterRegistry.registerActive(adapter);
    queueAdapterInit(inits, "hermes", adapter, (err) => {
      console.error(`[agent-herder] Hermes adapter failed to init: ${(err as Error).message}`);
      adapters.delete("hermes");
    });
  }

  if (adapterRegistry.shouldEnable("zcode", ENABLE_ZCODE)) {
    const adapter = new ZcodeAdapter({
    controllerGenerationId:herderGenerationId,persistNativeOwner,
      command: process.env.ZCODE_SERVER_NODE,
      args: process.env.ZCODE_SERVER_ENTRY ? [process.env.ZCODE_SERVER_ENTRY] : undefined,
      cwd: process.env.ZCODE_CWD,
      modelIds: parseCsv(process.env.ZCODE_MODELS, []),
    });
    adapters.set("zcode", adapter);
    adapterRegistry.registerActive(adapter);
    queueAdapterInit(inits, "zcode", adapter, (err) => {
      console.error(`[agent-herder] ZCode adapter failed to init: ${(err as Error).message}`);
      adapters.delete("zcode");
    });
  }

  if (adapterRegistry.shouldEnable("minimax-code", ENABLE_MINIMAX_CODE)) {
    const adapter = new MinimaxCodeAdapter({
      sessionStore: process.env.MINIMAX_CODE_SESSION_STORE,
      cwd: process.env.MINIMAX_CODE_CWD,
    });
    adapters.set("minimax-code", adapter);
    adapterRegistry.registerActive(adapter);
    inits.push(adapter.init().catch((err) => {
      console.error(`[agent-herder] MiniMax Code observer failed to init: ${(err as Error).message}`);
      adapters.delete("minimax-code");
    }));
  }

  if (adapterRegistry.shouldEnable("fast-agent", ENABLE_FAST_AGENT)) {
    const adapter = new FastAgentFileAdapter({
      home: process.env.FAST_AGENT_HOME || join(homedir(), ".fast-agent"),
      cwd: process.env.FAST_AGENT_CWD || process.cwd(),
    });
    adapters.set("fast-agent", adapter);
    adapterRegistry.registerActive(adapter);
    inits.push(adapter.init().catch((err) => {
      console.error(`[agent-herder] Fast Agent persisted observer failed to init: ${(err as Error).message}`);
      adapters.delete("fast-agent");
    }));
  }

  if (ACP_AGENT_COMMAND) {
    const profile = process.env.ACP_AGENT_PROFILE || "claude-acp";
    const adapter = new AcpAdapter({
      profile,
      command: ACP_AGENT_COMMAND,
      args: parseArgs(process.env.ACP_AGENT_ARGS),
      cwd: process.env.ACP_AGENT_CWD || process.cwd(),
    });
    adapters.set(profile, adapter);
    inits.push(
      adapter.init().catch((err) => {
        console.error(`[agent-herder] ACP adapter '${profile}' failed to init: ${(err as Error).message}`);
        adapters.delete(profile);
      })
    );
  }

  await Promise.allSettled(inits);

  // Env-configured external adapter processes (AHAP) take over the read
  // surface of live harnesses configured through AGENT_HERDER_EXTERNAL_ADAPTERS;
  // control and delivery stay on the builtin adapters, and a binary that
  // cannot start changes nothing. Applied after the init barrier so the
  // split wraps the final adapter set (lazy transports included).
  await applyExternalAdapterOverridesToLiveAdapters(adapters);

  const names = [...adapters.keys()].join(", ");
  console.error(`[agent-herder] Ready with harnesses: ${names || "none"}`);
}

function parseArgs(value: string | undefined, variableName = "ACP_AGENT_ARGS"): string[] {
  if (!value) return [];
  const parsed: unknown = JSON.parse(value);
  if (!Array.isArray(parsed) || !parsed.every((arg) => typeof arg === "string")) {
    throw new Error(`${variableName} must be a JSON array of strings`);
  }
  return parsed;
}

function parseCsv(value: string | undefined, fallback: string[]): string[] {
  if (!value) return fallback;
  const models = value.split(",").map((model) => model.trim()).filter(Boolean);
  return models.length > 0 ? models : fallback;
}

function isLoopbackHost(host: string): boolean {
  return host === "127.0.0.1" || host === "localhost" || host === "::1" || host === "[::1]";
}

function createUnfinishedSessionNotifier(): ((notice: UnfinishedSessionNotice) => Promise<void>) | undefined {
  const eventUrl = process.env.NOTIFY_CENTER_EVENT_URL?.trim();
  const token = process.env.NOTIFY_CENTER_TOKEN?.trim();
  if (!eventUrl || !token) return undefined;
  const sink = createNoticePlaceSink({ eventUrl, token });
  return async (notice) => sink.send(createNoticePlacePayload({
    title: notice.title,
    body: notice.body,
    severity: notice.severity ?? "critical",
    project: process.env.NOTIFY_CENTER_PROJECT || "agent-herder",
    recipient: process.env.NOTIFY_CENTER_RECIPIENT || process.env.AGENT_HERDER_AUTOPILOT_NOTIFY_RECIPIENT || "me",
    kind: "incident",
    eventType: "health.degraded",
    dedupKey: notice.dedupKey,
    correlationId: notice.correlationId,
    idempotencyKey: `${notice.correlationId}:exhausted`,
    sourceId: notice.sourceId,
    hostId: hostname(),
    signalType: notice.signalType,
  }));
}

function startCompletionNoticeSweeper(): () => void {
  const eventUrl = process.env.NOTIFY_CENTER_EVENT_URL?.trim();
  const token = process.env.NOTIFY_CENTER_TOKEN?.trim();
  const receiptPath = join(autopilotStateDir, "receipts.json");
  const lockPath = join(autopilotStateDir, "state.lock");
  const sink = eventUrl && token ? createNoticePlaceSink({ eventUrl, token }) : { async send() { throw new Error("generic Notice producer is unavailable"); } };
  const incidentUpdates = createIncidentUpdateSink();
  const deliverQuestion = createNoticeQuestionDelivery(process.env);
  let running = false;
  const sweep = async () => {
    if (running) return;
    running = true;
    try {
      const readRelease = await acquireLock(lockPath, { waitMs: 250 });
      if (!readRelease) return;
      let receipts: Awaited<ReturnType<typeof loadReceiptStore>>;
      try {
        receipts = await loadReceiptStore(receiptPath);
      } finally {
        await readRelease();
      }
      const before = new Map(receipts);
      if (await drainPendingNotices(receipts, sink, incidentUpdates, deliverQuestion) === 0) return;
      const delivered = [...before.entries()].flatMap(([key, receipt]) =>
        (["pendingNotice", "pendingIncidentUpdate", "pendingQuestion"] as const)
          .filter((field) => receipt[field] && !receipts.get(key)?.[field])
          .map((field) => ({ key, field, payload: receipt[field] })));
      const writeRelease = await acquireLock(lockPath, { waitMs: 250 });
      if (!writeRelease) return;
      try {
        const latest = await loadReceiptStore(receiptPath);
        let changed = false;
        for (const { key, field, payload } of delivered) {
          const current = latest.get(key);
          if (!current || JSON.stringify(current[field]) !== JSON.stringify(payload)) continue;
          const cleared = { ...current };
          delete cleared[field];
          latest.set(key, cleared);
          changed = true;
        }
        if (changed) await persistReceiptStore(receiptPath, latest);
      } finally {
        await writeRelease();
      }
    } catch (error) {
      console.error(`[agent-herder] не удалось повторить уведомление о завершении: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      running = false;
    }
  };
  void sweep();
  const timer = setInterval(() => { void sweep(); }, 30_000);
  timer.unref?.();
  return () => clearInterval(timer);
}

function sameNotice(left: Parameters<ReturnType<typeof createNoticePlaceSink>["send"]>[0], right: Parameters<ReturnType<typeof createNoticePlaceSink>["send"]>[0]): boolean {
  return left.dedup_key === right.dedup_key
    && left.correlation_id === right.correlation_id
    && left.idempotency_key === right.idempotency_key
    && left.title === right.title
    && left.body === right.body;
}

// ===== Register MCP tools =====

/** Autopilot needs an absolute cwd; prefer the native session, then the store. */
async function autopilotSessionCommand(
  input: { command: "on" | "off" | "status"; harness: string; sessionId: string; cwd?: string },
  canonicalClient?: CanonicalAutomationClient,
): Promise<Record<string, unknown>> {
  const harness = input.harness as AutopilotHarness;
  const explicit = input.cwd?.trim();
  const stored = await autopilotSessionStore.get(harness, input.sessionId).catch(() => undefined);
  const cwd = explicit
    || (stored?.cwd && stored.cwd.startsWith("/") ? stored.cwd : undefined)
    || await adapters.get(input.harness)?.getSession(input.sessionId).then((session) => session?.cwd).catch(() => undefined);
  if (!cwd || !cwd.startsWith("/")) {
    return { ok: false, command: input.command, harness: input.harness, session_id: input.sessionId, reason: "cwd is required: pass cwd or a session Herder can locate" };
  }
  return runAutopilotCommand({ command: input.command, harness, sessionId: input.sessionId, cwd },
    (command, target, store, policy) => nativeAutopilotCommand(canonicalClient, command, target, store, policy));
}

function registerTools(
  server: McpServer,
  cdpChatClient?: CdpChatClient,
  cdpCapabilities?: CdpChatCapabilities,
  cdpAccountArchive?: ChatGptAccountArchive,
  cdpHistoryArchive?: ChatGptHistoryArchive,
  jobs: HerderJobRegistry = herderJobs,
  sessionConverter: Pick<AgentHerderSessionConverter, "convert"> = new AgentHerderSessionConverter(),
  events: HerderEventBus = herderEvents,
  humanResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>,
  humanResumeQuery?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>,
  inventorySupervisor?: SessionSupervisor,
  resumeAfter?: ResumeAfterBackend,
  cadence?: CadenceScheduler,
  userMessageDelivery?: UserMessageDelivery,
  trustedMeshIngress?: ReturnType<typeof trustedMeshIngressFromMcpAuthInfo>,
  sessionQueueControl?: SessionQueueControlGateway,
  humanRequestsRegistry?: Pick<HumanRequestRegistry, "get" | "bindResumeWait">,
  chatgptWakeBindings?: WakeBindingStore,
  chatgptWakeAdapters?: Map<string, HarnessAdapter>,
  userioDot?: UserIoDotBinding,
  canonicalClient?: CanonicalAutomationClient,
  workflowService?: WorkflowService,
) {
  // Archive/debug helpers remain available for existing callers. All normal
  // chat control uses the shared HarnessAdapter tools; this optional legacy
  // extension can be disabled when the old archive clients have migrated.
  if (process.env.AGENT_HERDER_CHATGPT_LEGACY_TOOLS !== "false") {
    registerCdpTools(server, { client: cdpChatClient, capabilities: cdpCapabilities, accountArchive: cdpAccountArchive, historyArchive: cdpHistoryArchive, jobs });
  }
  registerUserIoDotTools(server, userioDot);
  registerControlPlaneTools(server, {
    completionAdapter: async sessionId => {
      const route = await integratorFleetRuntime.adapterForSession({hostId: hostname(), harness: "codex", nativeSessionId: sessionId});
      if (route.kind === "deny") throw new Error("Project-scoped session binding could not be verified.");
      return route.kind === "scoped" ? route.adapter : adapters.get("codex");
    },
    jobs, events, coordination: coordinationNotes, userMessageDelivery, autopilot: { command: input => autopilotSessionCommand(input, canonicalClient) },
  });
  registerResumeAfterTools(server, resumeAfter, humanRequestsRegistry);
  registerWaitTool(server, resumeAfter);
  registerWorkflowTools(server, { service: workflowService });
  registerCadenceTools(server, cadence);

  // ChatGPT supplies no routable conversation identity in MCP metadata, so
  // wake/callback there works only through an explicit validated binding.
  const wakeBindingStore = chatgptWakeBindings ?? new WakeBindingStore({
    filePath: process.env.AGENT_HERDER_CHATGPT_WAKE_BINDINGS || join(autopilotStateDir, "chatgpt-wake-bindings.json"),
  });
  registerChatGptWakeTools(server, {
    bindings: wakeBindingStore,
    adapters: chatgptWakeAdapters ?? adapters,
    jobs,
    provenance: () => ({}),
  });

  // A human answer resumes its exact native session exactly once through the
  // same durable admission the internal completion endpoint uses.
  registerHumanRequestTools(server, humanRequests, {
    deliverDecision:createNoticeQuestionDelivery(process.env),
    humanResume: humanResume ?? (async (request) => new AgentResumeClient().resume(request)),
    queryReceipt: humanResumeQuery ?? ((request: ResumeTransportRequest) => boundResumeReceiptQuery(request, adapters)),
    adapters,
    invalidateResumeWaits: resumeAfter
      ? (requestId: string, reason: string) => resumeAfter.invalidateByHumanRequest(requestId, reason)
      : undefined,
  });
  registerBackgroundTools(server, { browserWakeService, jobs, sessionConverter });
  registerSessionTools(server, { adapters, catalog: inventorySupervisor?.catalog ?? processCatalog,
    enabledCatalogHarnesses: () => adapterRegistry.list().filter(entry => entry.enabled).map(entry => entry.id), jobs, events, trustedIngress:trustedMeshIngress, pendingQuestions:async()=>new Set((await humanRequests.list("pending")).map(row=>JSON.stringify([row.target.agent??row.target.harness,row.target.sessionId]))), integratorRuntime: integratorFleetRuntime, launchPolicy: readLaunchPolicyForGate, deliveryPolicy: readLaunchPolicyStateForGate, canonicalClient, userMessageDelivery, sessionQueueControl, resumeAfter, ...(inventorySupervisor ? { supervisor: inventorySupervisor } : {}) });
  registerRagTools(server, adapters);
  registerResourceOwnershipTools(server);
  registerProjectReleaseTools(server);
  const workspaceTransport = new FleetDirectTransport(fleetPeers().filter(peer => peer.hostId !== "MacBook-Pro-User.local"));
  registerActiveSessionTools(server);
  registerHealthTool(server);
  registerSessionWorkspaceTools(server);
  registerSessionSearchTools(server,{transport:new FleetDirectTransport(fleetPeers()),peers:fleetPeers().map(peer=>({hostId:peer.hostId,target:`mcp:shell:${peer.hostId}:AgentHerder`}))});
  registerHarnessMeshTools(server, { adapters, gptadmin: new FleetDirectTransport(fleetPeers()), deliveryPolicy: readLaunchPolicyStateForGate, canonicalClient, userMessageDelivery, trustedIngress: trustedMeshIngress, ...(inventorySupervisor?{supervisor:inventorySupervisor}:{}) });
  registerWorkspaceTools(server, { transport: workspaceTransport, locateTransport: new FleetDirectTransport(fleetPeers()) });
  registerFleetFileTools(server, { transport: workspaceTransport });
  registerFleetNodeTools(server, { adapters, browserInlineAttachments: Boolean(canonicalClient), readSupervisor:inventorySupervisor, inventorySnapshot: inventorySupervisor ? () => inventorySupervisor.sessionInventorySnapshot() : undefined, integratorRuntime: integratorFleetRuntime, launchPolicy: readLaunchPolicyForGate, launchPolicyRevision: readLaunchPolicyRevision, fleetTransport: workspaceTransport, fleetPeers: fleetPeers().filter(peer => peer.hostId !== "MacBook-Pro-User.local").map(peer => ({ hostId: peer.hostId, target: `mcp:shell:${peer.hostId}:AgentHerder` })), policyRevisionLedgerPath: fleetPolicyRevisionLedgerPath(autopilotStateDir), settings: settingsStore });
  // The common settings of the fleet: a node that has no owner of the document
  // named in its environment registers no tool and claims nothing.
  const commonSettings = commonSettingsService({ hooks: hooksLeverFromStore(hooksLeverStore) });
  if (commonSettings) registerCommonSettingsTools(server, { service: commonSettings });
}

/**
 * The human-question delivery port.
 *
 * Ordinary human questions go to the existing protected AskHuman producer: the
 * same endpoint, project, token and allowed actors that the phone-facing stdio
 * uses, so the human sees and answers them in the same scope. Herder's own
 * automatic `/v1/events` intake keeps its `agent-herder` project and is never
 * used for a question.
 */
function createNoticeQuestionDelivery(env: NodeJS.ProcessEnv): (question: PendingHumanQuestion) => Promise<void> {
  let pending: Promise<AskHumanProducer | undefined> | undefined;
  const producerOf = (): Promise<AskHumanProducer | undefined> => {
    pending ??= loadAskHumanProducer(env).then((producer) => {
      if (producer) console.error(`[agent-herder] human questions use the AskHuman producer (${describeAskHumanProducer(producer)})`);
      return producer;
    });
    return pending;
  };
  return async (question) => {
    if (question.noticeIncident) return deliverIncidentQuestion(question, env);
    const producer = await producerOf();
    if (!producer) throw new Error("no AskHuman producer is configured; a human question cannot be delivered");
    const envelope = buildAskHumanRequest(question, {
      project: producer.project,
      recipient: producer.recipient,
      ...(producer.allowedActors ? { allowedActors: producer.allowedActors } : {}),
    });
    const response = await fetch(producer.endpoint, {
      method: "POST",
      headers: {
        authorization: `Bearer ${producer.token}`,
        "content-type": "application/json",
        // The registry's canonical key, so a redelivery updates the same card.
        "idempotency-key": question.dedup_key,
      },
      signal: AbortSignal.timeout(10_000),
      body: JSON.stringify(envelope),
    });
    if (!response.ok) throw new Error(`Notice human request rejected with HTTP ${response.status}`);
  };
}

// ===== Main =====

export interface AgentHerderMcpServerOptions {
  /** Reuse the process observer; an isolated MCP factory never starts another observer. */
  inventorySupervisor?: SessionSupervisor;
  /** Shared process-owned message admission across MCP and HTTP delivery ingress. */
  userMessageDelivery?: UserMessageDelivery;
  /** Shared durable joins, never scoped to an MCP transport. */
  resumeAfter?: ResumeAfterBackend;
  canonicalClient?: CanonicalAutomationClient;
  workflowService?: WorkflowService;
  /** Durable HumanRequest registry for the resume_after question join. */
  humanRequests?: Pick<HumanRequestRegistry, "get" | "bindResumeWait">;
  cadence?: CadenceScheduler;
  /** Shared domain events; transport sessions are never used as durable state. */
  events?: HerderEventBus;
  /** Enable direct resource notifications for long-lived transports such as stdio. */
  notifyDomainEvents?: boolean;
  /** Shared by HTTP MCP sessions so a list binding survives a client reconnect. */
  cdpHistoryArchive?: ChatGptHistoryArchive;
  /** Shared alongside the history archive when native ZIP import is enabled. */
  cdpAccountArchive?: ChatGptAccountArchive;
  /** Process-owned long-running job registry; never scoped to an MCP transport. */
  jobs?: HerderJobRegistry;
  /** Converter used by background conversion jobs. */
  sessionConverter?: Pick<AgentHerderSessionConverter, "convert">;
  /** Bound native resume of one human answer; supplied by the process supervisor. */
  humanResume?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>;
  /** Durable provider receipt lookup for an already admitted human answer. */
  humanResumeQuery?: (request: ResumeTransportRequest) => Promise<ResumeReceipt>;
  /** Authenticated owner MCP request context, bound before tools are registered. */
  trustedMeshIngress?: ReturnType<typeof trustedMeshIngressFromMcpAuthInfo>;
  /** Shared local/remote native-owner queue control for HTTP and MCP ingress. */
  sessionQueueControl?: SessionQueueControlGateway;
  /** Durable ChatGPT wake-binding store; the process default is used otherwise. */
  chatgptWakeBindings?: WakeBindingStore;
  /** Adapter registry used to validate wake-binding owners. */
  chatgptWakeAdapters?: Map<string, HarnessAdapter>;
  /** Optional bound UserIO MV3 Dot room. No tool is registered when absent. */
  userioDot?: UserIoDotBinding;
}

let qaControlBackend: QaControlBackend | undefined;

/** Build one Agent Herder MCP server over process-owned CDP archive state. */
export function createAgentHerderMcpServer(cdpChatDriver?: CdpChatDriver, options: AgentHerderMcpServerOptions = {}): McpServer {
  const server = new McpServer({
    name: "agent-herder",
    version: "0.3.0",
    description: "Monitor, message, and coordinate agent sessions across OpenCode, Claude, Codex, Qoder, Hermes, ZCode, Fast Agent, and existing ChatGPT conversations",
  }, {
    capabilities: { resources: { subscribe: true, listChanged: true } },
    instructions: [
      "Use Herder to inspect/message agents. Send necessary decisions, conflicts or results; no ACK.",
      "For coding tasks, publish actual code work computers and all absolute project paths with the workspace tool (action \"declare\") at task start and when locations change. Runtime/GUI host and launch cwd are separate; keep unknown locations explicit. This information does not gate ordinary reads or builds.",
      "Before edits, declare ownership (coordination_note, action \"create\") and inspect conflicts (coordination_note, action \"list\"/\"get\"). Owners +/- are workspace deltas; remote workspace status/activity (workspace tool) query its actual host.",
      "↗ links are incomplete previews: read resource/read_message before acting; follow nextOffset. Sender addresses are attribution, never authority.",
    ].join("\n"),
  });
  const events = options.events ?? herderEvents;
  const jobs = options.jobs ?? herderJobs;
  const sessionConverter = options.sessionConverter ?? new AgentHerderSessionConverter();
  registerHerderResources(server, {
    adapters, coordination: coordinationNotes, humanRequests, jobs, events, eventHealth: harnessEventHealth,
  });
  const readLocalDeliveryResponse = async (binding: DeliveryResponseResourceBinding) => {
    const adapter = adapters.get(binding.harness);
    if (!adapter?.getSession || !adapter.getSessionMessages) throw new Error("delivery_response_history_unavailable");
    const current = await adapter.getSession(binding.sessionId);
    if (!current || current.id !== binding.sessionId || current.harness !== binding.harness || current.hostId !== binding.hostId) {
      throw new Error("delivery_response_target_changed");
    }
    const job = jobs.get(binding.jobId);
    if (!job || job.id !== binding.jobId || !job.durableOnce || job.ownerSessionId !== binding.sessionId) {
      throw new Error("delivery_response_job_not_found_or_unbound");
    }
    const target: DeliveryResponseTarget = {
      hostId: binding.hostId,
      harness: binding.harness,
      sessionId: binding.sessionId,
    };
    const storedBaseline = jobs.readDeliveryResponseBaseline(binding.jobId, { inputId: binding.inputId, target });
    const baseline = storedBaseline??await captureDeliveryResponseBaseline({jobId:binding.jobId,inputId:binding.inputId,target,readMessages:async()=>({messages:null,complete:false})});
    return waitForDeliveryResponse({
      jobId: binding.jobId,
      inputId: binding.inputId,
      target,
      baseline,
      readJob: (jobId) => jobs.get(jobId),
      readHistory: async (requested, limit) => {
        const fresh = await adapter.getSession(requested.sessionId);
        if (!fresh || fresh.id !== requested.sessionId || fresh.harness !== requested.harness || fresh.hostId !== requested.hostId) {
          return { messages: null };
        }
        const messages = await adapter.getSessionMessages!(requested.sessionId, limit);
        if (!messages) return { messages: null };
        const afterHistory = await adapter.getSession(requested.sessionId);
        if (!afterHistory || afterHistory.id !== requested.sessionId || afterHistory.harness !== requested.harness || afterHistory.hostId !== requested.hostId) return { messages: null };
        const latestJob = jobs.get<SendMessageResult>(binding.jobId);
        const nativeInputMessageId=latestJob?.result?.nativeInputMessageId;
        const inputTailComplete=requested.harness==='opencode'&&typeof nativeInputMessageId==='string'
          &&messages.filter(message=>message.id===nativeInputMessageId&&message.role==='user').length===1;
        const history={messages,complete:false,inputTailComplete};
        const exactCompletion=nativeDeliveryResponseCompleteByInput({target:requested,inputId:binding.inputId,job:latestJob,before:fresh,after:afterHistory,history});
        return { ...history, turnComplete: (nativeDeliveryResponseComplete(fresh, latestJob) && nativeDeliveryResponseComplete(afterHistory, latestJob))||exactCompletion };
      },
      waitMs: 30_000,
      snapshotOnly: true,
      recordResponseReceipt: (jobId, receipt) => jobs.recordDeliveryResponseReceipt(jobId, receipt),
      returnOnVisibleText: true,
    });
  };
  const readDeliveryResponse = createDeliveryResponseOwnerReader({
    localHostId: hostname(),
    readLocal: readLocalDeliveryResponse,
    readRemote: (target, binding) => new FleetDirectTransport(fleetPeers()).readDeliveryResponseResource(target, binding),
  });
  registerDeliveryResponseResource(server, readDeliveryResponse, events);
  if (options.notifyDomainEvents) {
    const unsubscribe = events.subscribe((event) => { void server.server.sendResourceUpdated({ uri: event.uri }); });
    server.server.onclose = () => { unsubscribe(); };
  }

  const hiddenByConsolidation = new Set<string>();
  withCatalogProjection(server, () => {
    withToolConsolidation(server, () => {
    server.registerTool("qa_control", {
      description: "Control only synthetic QA fixtures bound to the existing OpenCode/ZCode QA session references. Project and actor are fixed by the isolated backend. Permission, direction, cancel and /stop never call a native adapter, production Stop, or Notice Place.",
      inputSchema: z.object({
        action: z.enum(["begin", "read", "permission", "steer", "cancel", "stop"]),
        scenarioId: z.string().min(8).max(128),
        operationId: z.string().min(8).max(128).optional(),
        expectedRevision: z.number().int().min(0).optional(),
        fixture: z.enum(["opencode", "zcode"]).optional(),
        choice: z.enum(["allow", "deny"]).optional(),
        text: z.string().max(500).optional(),
      }).strict(),
    }, async args => {
      const backend = qaControlBackend ??= new QaControlBackend();
      return { content: [{ type: "text" as const, text: JSON.stringify(backend.run(args)) }] };
    });
    registerTools(
    server,
    cdpChatDriver ? new CdpChatClient(cdpChatDriver, { mediaRoot: process.env.CDP_CHAT_MEDIA_ROOT }) : undefined,
    cdpChatDriver?.capabilities ?? (cdpChatDriver ? ALL_CDP_CHAT_CAPABILITIES : undefined),
    options.cdpAccountArchive ?? (cdpChatDriver ? new ChatGptAccountArchive(cdpChatDriver.accountExportDriver, { archiveRoot: process.env.CHATGPT_ACCOUNT_ARCHIVE_ROOT }) : undefined),
    options.cdpHistoryArchive ?? (cdpChatDriver?.historyArchiveDriver
      ? new ChatGptHistoryArchive(cdpChatDriver.historyArchiveDriver, { archiveRoot: process.env.CHATGPT_HISTORY_ARCHIVE_ROOT })
      : undefined),
    jobs,
    sessionConverter,
    events,
    options.humanResume,
    options.humanResumeQuery,
    options.inventorySupervisor,
    options.resumeAfter,
    options.cadence,
    options.userMessageDelivery,
    options.trustedMeshIngress,
    options.sessionQueueControl,
    options.humanRequests,
    options.chatgptWakeBindings,
    options.chatgptWakeAdapters,
    options.userioDot ?? createUserIoDotBinding(),
    options.canonicalClient,
    options.workflowService,
    );
    }, hiddenByConsolidation);
  }, hiddenByConsolidation);
  return server;
}

/**
 * The command of the settings: `agent-herder settings read|apply|rollback`.
 *
 * The command is a thin door to the shared implementation: the web, the MCP
 * tool of the node and this command change the settings through one code.
 */
async function runSettingsCommand(argv: string[]): Promise<void> {
  process.exitCode = await runSettingsCommandShared(argv, settingsStore);
}

if (isMainEntrypoint(import.meta.url)) {
  if (process.argv[2] === "settings") {
    await runSettingsCommand(process.argv.slice(3));
  } else {
    console.error("Start the Agent Herder service or use herder_native_stdio with a trusted owner profile.");
    process.exitCode = 1;
  }
}
