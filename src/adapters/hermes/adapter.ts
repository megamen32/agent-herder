import { ids, identifiers } from "../../model-catalog/parsers.js";
import { getHumanStopStore } from "../../human-stop-store.js";
import { randomUUID } from "node:crypto";
import { type ChildProcessWithoutNullStreams, type SpawnOptions } from "node:child_process";
import type {
  AgentSession,
  ControlResult,
  HarnessAdapter,
  HarnessCapabilities,
  HarnessEvent,
  ListSessionsOptions,
  RawTranscriptExport,
  SendMessageOptions,
  SessionMessageView,
  SetPermissionsOptions,
  SendMessageResult,
  MessageAdmissionResult,
  CreateSessionOptions,
} from "../../types/index.js";
import { localSessionHostId } from "../../types/index.js";
import { spawnIsolatedWorkload } from "../../workload-launcher.js";

type JsonObject = Record<string, unknown>;

/** The public tool surface of `hermes mcp serve`. Kept injectable for tests. */
export interface HermesToolClient {
  callTool(name: string, args?: JsonObject): Promise<unknown>;
  onNotification?(handler: (method: string, params: JsonObject) => void): () => void;
  close?(): Promise<void> | void;
}

export interface HermesAdapterConfig {
  /** Native Gateway tasks are the default. False explicitly selects legacy bounded CLI jobs. */
  gatewayTasks?: boolean;
  /** Existing agent-resume loopback ingress; credentials remain in its protected environment. */
  gatewayEndpoint?: string;
  hermesBin?: string;
  args?: string[];
  cwd?: string;
  env?: Record<string, string>;
  /** Provider used by health/remediation jobs launched through the CLI. */
  jobProvider?: string;
  /** Reasoning effort used by health/remediation jobs launched through the CLI. */
  jobReasoning?: string;
  /** Explicitly bounded toolsets for non-interactive jobs. */
  jobToolsets?: string;
  /** Hard wall-clock limit for one non-interactive health job. */
  jobTimeoutMs?: number;
  /** Maximum silence after meaningful CLI progress before a health job stalls. */
  jobUsefulProgressTimeoutMs?: number;
  /** Injectable child spawner for adapter-level tests. */
  spawnJob?: HermesJobSpawner;
  /** Supply a public-surface client without starting a Hermes child process. */
  client?: HermesToolClient;
  /** Upper bound for observation-only MCP bridge calls. */
  observationTimeoutMs?: number;
}

export type HermesJobSpawner = (
  command: string,
  args: string[],
  options: SpawnOptions,
) => ChildProcessWithoutNullStreams;

interface Conversation {
  session_key?: string;
  session_id?: string;
  platform?: string;
  chat_type?: string;
  display_name?: string;
  chat_name?: string;
  user_name?: string;
  updated_at?: string;
  created_at?: string;
  input_tokens?: number;
  output_tokens?: number;
  total_tokens?: number;
  cache_read_tokens?: number;
  cache_write_tokens?: number;
  model?: string;
  billing_provider?: string;
  estimated_cost_usd?: number;
  actual_cost_usd?: number;
  chat_id?: string;
  thread_id?: string;
}

interface HermesMessage {
  id?: string;
  role?: "user" | "assistant";
  content?: string;
  timestamp?: string | number;
}

interface HermesJob {
  id: string;
  title: string;
  cwd: string;
  model: string;
  execution: HermesExecutionProfile;
  timeoutMs: number;
  status: "idle" | "running" | "stopped" | "error";
  createdAt: string;
  lastActivity: string;
  messages: SessionMessageView[];
  stdout: string;
  stderr: string;
  nativeSessionId?: string;
  child?: ChildProcessWithoutNullStreams;
  timeoutTimer?: ReturnType<typeof setTimeout>;
  usefulProgressTimer?: ReturnType<typeof setTimeout>;
  timedOut?: boolean;
  terminationReason?: "timeout" | "stalled" | "cancelled" | "spawn-error";
  lastUsefulActivity?: string;
  lastProgress?: string;
  finished: boolean;
}

const MAX_JOB_OUTPUT = 256 * 1024;
const MAX_PROGRESS_MESSAGES = 128;
const MAX_PROGRESS_TEXT = 2_000;
const MCP_OBSERVATION_TIMEOUT_MS = 2_500;
const DEFAULT_JOB_TIMEOUT_MS = 20 * 60 * 1000;
const MAX_JOB_TIMEOUT_MS = 24 * 60 * 60 * 1000;

export interface HermesExecutionProfile extends Record<string, string> {
  provider: string;
  reasoning: string;
  toolsets: string;
}

function hermesNotificationSessionId(params: JsonObject): string | undefined {
  const candidates = [params.session_key, params.sessionKey, params.session_id, params.sessionId, params.conversation_id, params.conversationId];
  return candidates.find((value): value is string => typeof value === "string" && value.length > 0);
}

function hermesNotificationKind(method: string, params: JsonObject): HarnessEvent["kind"] {
  const value = `${method} ${String(params.type || "")}`.toLowerCase();
  if (/permission.*(request|ask)|approval.*request/.test(value)) return "permission.requested";
  if (/permission.*(resolve|response)|approval.*response/.test(value)) return "permission.resolved";
  if (/turn.*(start|begin|running)/.test(value)) return "turn.started";
  if (/turn.*(complete|finish|done|success)/.test(value)) return "turn.completed";
  if (/turn.*(error|fail)/.test(value)) return "turn.failed";
  if (/message|delta|content|stream/.test(value)) return "message.updated";
  if (/conversation|session/.test(value)) return "session.updated";
  return "session.updated";
}

function resultJson(value: unknown): JsonObject {
  if (typeof value === "string") {
    try { return JSON.parse(value) as JsonObject; } catch { return { error: value }; }
  }
  if (value && typeof value === "object") return value as JsonObject;
  return {};
}

function iso(value: unknown): string {
  if (typeof value === "number") return new Date(value * 1000).toISOString();
  if (typeof value === "string" && value) return value;
  return new Date(0).toISOString();
}

function errorResult(message: string): ControlResult { return { ok: false, error: message }; }

/**
 * Native tasks enter the existing authenticated Gateway plugin. Public MCP
 * provides observation; explicitly selected legacy CLI jobs stay bounded.
 */
import { registerHarnessRuntimeCapabilities, type HarnessRuntimeCapabilities } from "../../types/harness-runtime.js";

const RUNTIME_CAPS: HarnessRuntimeCapabilities = { autopilotDispatch: "returnNextGoal", hookDrivenStop: true, browserChat: false, autopilotEligible: true, localInject: true, humanStopObserver: false };
registerHarnessRuntimeCapabilities('hermes', RUNTIME_CAPS);
export class HermesAdapter implements HarnessAdapter {
  // Hermes is intentionally not added to session-convert's narrower legacy
  // HarnessType union; the central converter does not support Hermes.
  readonly type = "hermes";
  readonly name = "Hermes gateway";
  readonly runtimeCapabilities = RUNTIME_CAPS;
  readonly lazyStart = true;
  get controlCapabilities(): HarnessCapabilities { return {
    cancelTurn: !this.gatewayTasks,
    detach: true,
    resume: false,
    terminate: !this.gatewayTasks,
    recover: false,
    fork: false,
    modelSwitch: !this.gatewayTasks,
    subagents: false,
    events: true,
  }; }

  private readonly config: HermesAdapterConfig;
  private client?: HermesToolClient;
  private ownedClient = false;
  private readonly jobs = new Map<string, HermesJob>();
  private readonly spawnJob: HermesJobSpawner;
  private readonly jobTimeoutMs: number;
  private readonly jobUsefulProgressTimeoutMs: number;
  private readonly observationTimeoutMs: number;
  private readonly eventListeners = new Set<(event: HarnessEvent) => void>();
  private notificationUnsubscribe?: () => void;

  constructor(config: HermesAdapterConfig = {}) {
    this.config = config;
    this.client = config.client;
    this.spawnJob = config.spawnJob || ((command, args, options) => (
      spawnIsolatedWorkload(command, args, { ...options, label: "hermes-job" }) as ChildProcessWithoutNullStreams
    ));
    this.jobTimeoutMs = normalizeJobTimeout(config.jobTimeoutMs ?? envNumber("HERMES_HEALTH_TIMEOUT_MS") ?? DEFAULT_JOB_TIMEOUT_MS);
    this.jobUsefulProgressTimeoutMs = normalizeUsefulProgressTimeout(
      config.jobUsefulProgressTimeoutMs ?? Math.min(this.jobTimeoutMs, 120_000),
      this.jobTimeoutMs,
    );
    this.observationTimeoutMs = normalizeObservationTimeout(config.observationTimeoutMs ?? MCP_OBSERVATION_TIMEOUT_MS);
  }

  isReady(): boolean { return Boolean(this.client) || this.jobs.size > 0; }

  subscribeEvents(handler: (event: HarnessEvent) => void): () => void {
    this.eventListeners.add(handler);
    this.attachNotificationBridge();
    if (this.client) queueMicrotask(() => handler({ kind: "process.connected", harness: "hermes", data: { transport: "mcp-observation" } }));
    return () => { this.eventListeners.delete(handler); };
  }

  getExecutionProfile(): HermesExecutionProfile {
    return {
      provider: this.config.jobProvider || process.env.HERMES_HEALTH_PROVIDER || "openai-codex",
      reasoning: this.config.jobReasoning || process.env.HERMES_HEALTH_REASONING || "high",
      toolsets: this.config.jobToolsets || process.env.HERMES_HEALTH_TOOLSETS || "terminal",
    };
  }

  async init(): Promise<void> {
    if (this.client) return;
    const child = spawnIsolatedWorkload(this.config.hermesBin || process.env.HERMES_BIN || "hermes", this.config.args || ["mcp", "serve"], {
      label: "hermes-mcp-server",
      cwd: this.config.cwd || process.cwd(),
      env: { ...process.env, ...this.config.env },
      stdio: ["pipe", "pipe", "pipe"],
    }) as ChildProcessWithoutNullStreams;
    this.client = new StdioHermesToolClient(child);
    this.ownedClient = true;
    this.attachNotificationBridge();
    await this.client.callTool("conversations_list", { limit: 1 });
    this.emitEvent({ kind: "process.connected", harness: "hermes", data: { transport: "mcp-observation" } });
  }

  async dispose(): Promise<void> {
    await this.disposeObservationClient();
    for (const job of this.jobs.values()) this.stopJob(job);
  }

  async listSessions(options: ListSessionsOptions = {}): Promise<AgentSession[]> {
    const local = [...this.jobs.values()]
      .filter((job) => !options.cwd || job.cwd === options.cwd)
      .map((job) => this.jobToSession(job));
    try {
      const data = await this.observe(() => this.init().then(() => this.client!.callTool("conversations_list", { limit: 200 })).then(resultJson));
      const rows = Array.isArray(data.conversations) ? data.conversations as Conversation[] : [];
      return [...local, ...rows.filter((row) => row.session_key).map((row) => this.toSession(row))];
    } catch {
      // A health job must not depend on the optional observation-only MCP bridge.
      await this.disposeObservationClient();
      return local;
    }
  }

  private async disposeObservationClient(): Promise<void> {
    this.notificationUnsubscribe?.();
    this.notificationUnsubscribe = undefined;
    if (this.ownedClient) await this.client?.close?.();
    if (this.client) this.emitEvent({ kind: "process.disconnected", harness: "hermes", data: { transport: "mcp-observation" } });
    this.client = undefined;
    this.ownedClient = false;
  }

  async getSession(id: string): Promise<AgentSession | null> {
    const job = this.jobs.get(id);
    if (job) return this.jobToSession(job);
    if (this.gatewayTasks) {
      try {
        const data = await this.gatewayRequest({ op: "session", session_key: id });
        if (data.ok && data.session) return data.session as unknown as AgentSession;
      } catch { /* Optional public observation below remains read-only. */ }
    }
    try {
      const data = await this.observe(() => this.init().then(() => this.client!.callTool("conversation_get", { session_key: id })).then(resultJson));
      return data.error ? null : this.toSession(data as Conversation, id);
    } catch {
      await this.disposeObservationClient();
      return null;
    }
  }

  async getSessionMessages(id: string, limit = 200): Promise<SessionMessageView[] | null> {
    const job = this.jobs.get(id);
    if (job) return job.messages.slice(Math.max(0, job.messages.length - Math.max(1, limit)));
    try {
      const data = await this.observe(() => this.init().then(() => this.client!.callTool("messages_read", { session_key: id, limit })).then(resultJson));
      if (data.error) return null;
      const messages = Array.isArray(data.messages) ? data.messages as HermesMessage[] : [];
      return messages.map((message, index) => ({
        id: String(message.id || `${id}:${index}`),
        role: message.role || "system",
        timestamp: message.timestamp == null ? undefined : iso(message.timestamp),
        text: message.content || "",
        parts: [{ type: "text", text: message.content || "" }],
      }));
    } catch {
      await this.disposeObservationClient();
      return null;
    }
  }

  private async observe<T>(request: () => Promise<T>): Promise<T> {
    return withTimeout(request(), this.observationTimeoutMs);
  }

  async getTranscript(id: string): Promise<string | null> {
    const messages = await this.getSessionMessages(id);
    return messages ? messages.map((message) => `${message.role}: ${message.text || ""}`).join("\n") : null;
  }

  async getRawTranscript(id: string): Promise<RawTranscriptExport | null> {
    const messages = await this.getSessionMessages(id);
    if (!messages) return null;
    const job = this.jobs.get(id);
    if (job) {
      const trace = {
        schema: "agent-herder.hermes-cli-trace.v1",
        session_id: job.id,
        native_session_id: job.nativeSessionId,
        status: job.status,
        execution: job.execution,
        timeout_ms: job.timeoutMs,
        timed_out: job.timedOut === true,
        termination_reason: job.terminationReason,
        stdout: redactSensitive(job.stdout),
        stderr: redactSensitive(job.stderr),
      };
      return {
        bytes: new TextEncoder().encode(`${JSON.stringify(trace)}\n`),
        complete: job.status !== "running",
        source: { kind: "observed-cli-output", location: `hermes:cli:${job.nativeSessionId || job.id}`, format: "json" },
        timestampCoverage: "partial",
        limitations: ["The archive preserves bounded Hermes CLI stdout/stderr and rendered progress; it is not a native Hermes event export."],
      };
    }
    return {
      bytes: new TextEncoder().encode(`${JSON.stringify(messages)}\n`),
      complete: false,
      source: { kind: "observed-gateway-messages", location: `hermes:mcp:messages_read:${id}`, format: "json" },
      timestampCoverage: messages.every((message) => !!message.timestamp) ? "partial" : "none",
      limitations: ["Hermes public MCP bridge exposes rendered user/assistant messages only; tool records and native export are unavailable."],
    };
  }

  async sendActiveMessage(id:string,options:SendMessageOptions):Promise<SendMessageResult>{
    const inputId=options.inputId||randomUUID();
    if(this.jobs.has(id)||!this.gatewayTasks)return {ok:false,inputId,notSubmitted:true,nonRetryable:true,error:'Транспорт Hermes не поддерживает текущий native ход'};
    try{
      const session=await this.getSession(id);
      if(!session||session.status!=='running'||!session.meta?.activeTurnToken||!session.meta?.nativeActiveTurnId||!session.meta?.nativeSessionId)
        return {ok:false,inputId,notSubmitted:true,nonRetryable:true,error:'skipped_inactive: exact Hermes native turn is unavailable'};
      if(await getHumanStopStore().isHeld('hermes',session.id))return {ok:false,inputId,notSubmitted:true,nonRetryable:true,error:'Чат явно остановлен'};
      return await this.gatewayRequest({op:'steer',session_key:session.id,input_id:inputId,message:options.message,
        expected_binding:options.expectedTaskBinding||session.meta.taskBinding,expected_turn_token:session.meta.activeTurnToken,
        expected_native_turn_id:session.meta.nativeActiveTurnId,expected_native_session_id:session.meta.nativeSessionId}) as unknown as SendMessageResult;
    }catch{return {ok:false,inputId,admissionUnknown:true,nonRetryable:true,error:'Квитанция Hermes guidance недоступна; разрешён только receipt query'};}
  }
  async getCoordinationMessageAdmission(id:string,inputId:string):Promise<MessageAdmissionResult>{
    if(this.jobs.has(id)||!this.gatewayTasks)return {state:'not_found'};
    try{const key=id.startsWith('agent:')?id:(await this.getSession(id))?.id;if(!key)return {state:'unknown',error:'Native Hermes alias is unavailable'};
      const data=await this.gatewayRequest({op:'receipt',session_key:key,input_id:inputId});
      return data.admitted?{state:'admitted',pending:data.pending===true}:data.state==='not_found'?{state:'not_found'}:{state:'unknown',error:String(data.error||'Earlier Hermes native receipt is uncertain; no replay')};
    }catch{return {state:'unknown',error:'Hermes receipt unavailable; no replay'};}
  }

  async sendMessage(id: string, options: SendMessageOptions): Promise<SendMessageResult> {
    const job = this.jobs.get(id);
    if (job) return this.sendJob(job, options);
    if (this.gatewayTasks) {
      if (options.steer) return { ok: false, notSubmitted: true, error: "Hermes Gateway tasks do not hijack an active turn" };
      const inputId = options.inputId || randomUUID();
      try {
        // A named caller carries its exact earlier resolution. Ordinary home
        // follow-ups explicitly resolve the current binding; never guess a name
        // from the shared key or substitute it for a stale named task.
        const session = options.expectedTaskBinding && id.startsWith("agent:") ? undefined : await this.getSession(id);
        const binding = options.expectedTaskBinding || session?.meta?.taskBinding;
        if (!binding) return { ok: false, notSubmitted: true, error: "Resolve the current Hermes task binding before sending" };
        return await this.gatewayRequest({ op: "send", session_key: session?.id ?? id, input_id: inputId, message: options.message, expected_binding: binding }) as unknown as SendMessageResult;
      } catch {
        return { ok: false, inputId, admissionUnknown: true, nonRetryable: true, error: "Hermes native admission receipt unavailable; query this input ID only" };
      }
    }
    await this.init();
    const session = await this.getSession(id);
    if (!session) return { ok: false, error: `Hermes conversation '${id}' not found` };
    const origin = (session.meta?.origin || {}) as JsonObject;
    const platform = String(session.meta?.platform || origin.platform || "");
    const chatId = String(session.meta?.chatId || origin.chat_id || "");
    if (!platform || !chatId) return { ok: false, error: "Hermes conversation has no public messaging target" };
    if (options.queue || options.steer) {
      return { ok: false, error: "Hermes MCP messages_send has no queue or steer control" };
    }
    const data = resultJson(await this.client!.callTool("messages_send", { target: `${platform}:${chatId}`, message: options.message }));
    if (!data.error) this.emitEvent({ kind: "message.updated", harness: "hermes", sessionId: id, nativeType: "messages_send" });
    return data.error ? { ok: false, error: String(data.error) } : { ok: true };
  }

  async createSession(options: CreateSessionOptions): Promise<AgentSession> {
    if (this.gatewayTasks) {
      // A shared human dialogue is never advertised as a dedicated recovery worker.
      if (options.healthRecovery) throw new Error("A Hermes home dialogue is not a dedicated health recovery session");
      const data = await this.gatewayRequest({ op: "bind", name: options.name, cwd: options.cwd });
      if (!data.ok || !data.session) throw new Error(String(data.error || "Hermes home task binding unavailable"));
      return data.session as unknown as AgentSession;
    }
    const existing = [...this.jobs.values()].find((job) => job.title === options.name && job.cwd === options.cwd);
    if (existing) throw new Error(`Named Hermes job '${options.name}' already exists for ${options.cwd}`);
    const now = new Date().toISOString();
    const job: HermesJob = {
      id: `hermes-job-${randomUUID()}`,
      title: options.name,
      cwd: options.cwd,
      model: process.env.HERMES_HEALTH_MODEL || "gpt-5.6-luna",
      execution: this.getExecutionProfile(),
      timeoutMs: this.jobTimeoutMs,
      status: "idle",
      createdAt: now,
      lastActivity: now,
      messages: [],
      stdout: "",
      stderr: "",
      finished: false,
    };
    this.jobs.set(job.id, job);
    this.emitEvent({ kind: "session.created", harness: "hermes", sessionId: job.id, status: "idle", nativeType: "cli-job-created" });
    return this.jobToSession(job);
  }

  async changeModel(id: string, model: string): Promise<{ ok: boolean; error?: string }> {
    const job = this.jobs.get(id);
    if (!job && this.gatewayTasks) {
      const session = await this.getSession(id);
      return (session?.meta?.selectedModel ?? session?.model) === model ? { ok: true } : { ok: false, error: "Hermes home session keeps its selected Gateway model; select it explicitly before dispatch" };
    }
    if (!job) return { ok: false, error: "Hermes public MCP surface does not expose model switching" };
    if (job.status === "running") return { ok: false, error: "Hermes job is already running" };
    const normalized = model.trim();
    if (!normalized || normalized.length > 128) return { ok: false, error: "model must be a bounded non-empty string" };
    job.model = normalized.includes("/") ? normalized.slice(normalized.lastIndexOf("/") + 1) : normalized;
    job.lastActivity = new Date().toISOString();
    this.emitEvent({ kind: "model.changed", harness: "hermes", sessionId: id, nativeType: "cli-model-change", data: { model: job.model } });
    return { ok: true };
  }

  async readModelCatalog() {
    return { source: "config" as const, models: identifiers([this.config.env?.HERMES_HEALTH_MODEL ?? process.env.HERMES_HEALTH_MODEL]) };
  }

  async listModels() { return ids((await this.readModelCatalog()).models); }

  async findNamedSessions(name: string, cwd: string): Promise<AgentSession[]> {
    if (!this.gatewayTasks) return [...this.jobs.values()].filter((job) => job.title === name && job.cwd === cwd).map((job) => this.jobToSession(job));
    const data = await this.gatewayRequest({ op: "find", name, cwd });
    if (!data.ok) throw new Error(String(data.error || "Hermes task lookup failed"));
    return data.session ? [data.session as unknown as AgentSession] : [];
  }

  async getMessageAdmission(id: string, inputId: string): Promise<MessageAdmissionResult> {
    try {
      const sessionKey = id.startsWith("agent:") ? id : (await this.getSession(id))?.id ?? id;
      const data = await this.gatewayRequest({ op: "receipt", session_key: sessionKey, input_id: inputId });
      return { state: data.admitted ? "admitted" : data.state === "not_found" ? "not_found" : "unknown" };
    } catch { return { state: "unknown" }; }
  }

  private get gatewayTasks(): boolean { return this.config.gatewayTasks !== false; }

  private async gatewayRequest(body: JsonObject): Promise<JsonObject> {
    const env = this.config.env || process.env;
    const token = env.AGENT_RESUME_HERMES_TOKEN || process.env.AGENT_RESUME_HERMES_TOKEN;
    if (!token) throw new Error("Existing protected agent-resume Hermes token is unavailable");
    const endpoint = new URL(this.config.gatewayEndpoint || env.AGENT_RESUME_HERMES_ENDPOINT || "http://127.0.0.1:18791/v1/agent-resume/task");
    if (endpoint.protocol !== "http:" || !["127.0.0.1", "localhost", "[::1]"].includes(endpoint.hostname) || endpoint.username || endpoint.password) throw new Error("Hermes task ingress must be authenticated loopback HTTP");
    endpoint.pathname = "/v1/agent-resume/task"; endpoint.search = ""; endpoint.hash = "";
    const response = await fetch(endpoint, { method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" }, body: JSON.stringify(body), signal: AbortSignal.timeout(3_000), redirect: "error" });
    if (!response.ok) throw new Error("Hermes task ingress rejected request");
    const data = await response.json() as JsonObject;
    // Plugin reports unknown effective model as null; AgentSession/MCP use an optional string.
    const session = data.session as JsonObject | undefined;
    if (session?.model === null) delete session.model;
    return data;
  }

  async stopSession(id: string): Promise<ControlResult> {
    const job = this.jobs.get(id);
    return job ? this.stopJob(job) : errorResult("Hermes public MCP surface does not expose stop/cancel");
  }
  async cancelTurn(id: string): Promise<ControlResult> {
    const job = this.jobs.get(id);
    return job ? this.stopJob(job) : errorResult("Hermes public MCP surface does not expose in-turn cancel");
  }
  async terminate(id: string): Promise<ControlResult> {
    const job = this.jobs.get(id);
    return job ? this.stopJob(job) : errorResult("Hermes public MCP surface does not expose session termination");
  }
  async recover(_id: string): Promise<ControlResult> { return errorResult("Hermes public MCP surface does not expose session recovery"); }
  async forkSession(_id: string): Promise<ControlResult> { return errorResult("Hermes public MCP surface does not expose session fork"); }
  async resumeSession(_id: string): Promise<ControlResult> { return errorResult("Hermes public MCP surface does not expose session resume"); }
  async detach(id: string): Promise<ControlResult> {
    if (this.jobs.has(id)) return errorResult("Hermes CLI jobs cannot be detached while preserving their process");
    await this.dispose();
    return { ok: true };
  }

  async respondPermission(_sessionId: string, _permissionId: string, _response: "allow" | "deny"): Promise<ControlResult> {
    return errorResult("Hermes MCP approval bridge is observation-only for this adapter");
  }
  async setPermissions(_sessionId: string, _options: SetPermissionsOptions): Promise<ControlResult> {
    return errorResult("Hermes permissions are not exposed by the public MCP bridge");
  }

  private attachNotificationBridge(): void {
    if (this.notificationUnsubscribe || !this.client?.onNotification) return;
    this.notificationUnsubscribe = this.client.onNotification((method, params) => {
      const sessionId = hermesNotificationSessionId(params);
      this.emitEvent({
        kind: hermesNotificationKind(method, params),
        harness: "hermes",
        sessionId,
        nativeType: method,
        data: { method },
      });
    });
  }

  private emitEvent(event: HarnessEvent): void {
    const normalized = { ...event, at: event.at ?? new Date().toISOString() };
    for (const listener of [...this.eventListeners]) {
      try { listener(normalized); } catch { /* isolate listeners */ }
    }
  }

  private sendJob(job: HermesJob, options: SendMessageOptions): { ok: boolean; error?: string } {
    if (options.steer) return { ok: false, error: "Hermes CLI jobs do not support steering" };
    if (job.status === "running") return { ok: false, error: "Hermes job is already running" };
    const message = options.message.trim();
    if (!message) return { ok: false, error: "message must be a non-empty string" };
    const now = new Date().toISOString();
    job.status = "running";
    job.finished = false;
    this.emitEvent({ kind: "turn.started", harness: "hermes", sessionId: job.id, status: "running", nativeType: "cli-job-start" });
    job.stdout = "";
    job.stderr = "";
    job.timedOut = false;
    job.terminationReason = undefined;
    job.lastProgress = undefined;
    job.lastActivity = now;
    job.lastUsefulActivity = now;
    job.messages.push({
      id: `${job.id}:user:${job.messages.length + 1}`,
      role: "user",
      timestamp: now,
      text: message,
      parts: [{ type: "text", text: message }],
    });
    const command = this.config.hermesBin || process.env.HERMES_BIN || "hermes";
    const args = [
      // Keep tool/output progress visible to the supervisor. `-Q` suppresses
      // exactly the previews needed to distinguish useful work from a live
      // but idle process.
      "chat", "-q", message,
      "--model", job.model,
      "--provider", job.execution.provider,
      "--reasoning", job.execution.reasoning,
      "--toolsets", job.execution.toolsets,
      "--source", "agent-herder-health",
    ];
    try {
      const child = this.spawnJob(command, args, {
        cwd: job.cwd,
        env: {
          ...process.env,
          ...this.config.env,
          HERMES_YOLO_MODE: "1",
          HERMES_ACCEPT_HOOKS: "1",
          HERMES_SESSION_SOURCE: "agent-herder-health",
        },
        stdio: ["ignore", "pipe", "pipe"],
      });
      job.child = child;
      child.stdout.setEncoding("utf8");
      child.stderr.setEncoding("utf8");
      child.stdout.on("data", (chunk: string) => {
        this.appendJobOutput(job, "stdout", chunk);
      });
      child.stderr.on("data", (chunk: string) => {
        // Hermes may print its session receipt and progress on stderr. Keep
        // the raw stream bounded and expose only redacted progress previews.
        this.appendJobOutput(job, "stderr", chunk);
      });
      child.once("error", () => this.finishJob(job, null, "spawn-error"));
      child.once("exit", (code) => this.finishJob(job, code));
      job.timeoutTimer = setTimeout(() => this.timeoutJob(job), job.timeoutMs);
      job.timeoutTimer.unref?.();
      this.armUsefulProgressWatchdog(job);
      return { ok: true };
    } catch {
      this.finishJob(job, null, "spawn-error");
      return { ok: false, error: "Hermes CLI job could not be started" };
    }
  }

  private appendJobOutput(job: HermesJob, stream: "stdout" | "stderr", chunk: string): void {
    if (stream === "stdout") job.stdout = boundedAppend(job.stdout, chunk);
    else job.stderr = boundedAppend(job.stderr, chunk);
    job.lastActivity = new Date().toISOString();
    if (job.messages.filter((message) => message.id.includes(":progress:")).length >= MAX_PROGRESS_MESSAGES) return;
    const lines = stripAnsi(chunk).split(/[\r\n]+/).map((line) => redactSensitive(line).trim()).filter(Boolean);
    for (const line of lines) {
      if (/^\s*(?:session_id|session(?:\s+id)?)\s*[:=]\s*/i.test(line)) continue;
      const text = `${stream}: ${line}`.slice(0, MAX_PROGRESS_TEXT);
      if (!text || text === job.lastProgress) continue;
      job.lastProgress = text;
      if (isUsefulProgressLine(line)) {
        job.lastUsefulActivity = job.lastActivity;
        this.armUsefulProgressWatchdog(job);
      }
      job.messages.push({
        id: `${job.id}:progress:${job.messages.length + 1}`,
        role: "assistant",
        timestamp: job.lastActivity,
        text,
        parts: [{ type: "text", text }],
      });
      this.emitEvent({ kind: "message.updated", harness: "hermes", sessionId: job.id, nativeType: `cli-${stream}` });
      if (job.messages.filter((message) => message.id.includes(":progress:")).length >= MAX_PROGRESS_MESSAGES) break;
    }
  }

  private timeoutJob(job: HermesJob): void {
    if (job.finished || job.status !== "running" || !job.child) return;
    const child = job.child;
    job.timedOut = true;
    job.terminationReason = "timeout";
    try { child.kill("SIGTERM"); } catch { /* already exited */ }
    this.finishJob(job, null, "timeout");
    const forceKillTimer = setTimeout(() => {
      if (child.exitCode === null) {
        try { child.kill("SIGKILL"); } catch { /* already exited */ }
      }
    }, 5_000);
    forceKillTimer.unref?.();
  }

  private armUsefulProgressWatchdog(job: HermesJob): void {
    if (job.usefulProgressTimer) clearTimeout(job.usefulProgressTimer);
    job.usefulProgressTimer = setTimeout(() => this.stallJob(job), this.jobUsefulProgressTimeoutMs);
    job.usefulProgressTimer.unref?.();
  }

  private stallJob(job: HermesJob): void {
    if (job.finished || job.status !== "running" || !job.child) return;
    const child = job.child;
    job.terminationReason = "stalled";
    try { child.kill("SIGTERM"); } catch { /* already exited */ }
    this.finishJob(job, null, "stalled");
    const forceKillTimer = setTimeout(() => {
      if (child.exitCode === null) {
        try { child.kill("SIGKILL"); } catch { /* already exited */ }
      }
    }, 5_000);
    forceKillTimer.unref?.();
  }

  private finishJob(job: HermesJob, code: number | null, reason?: "timeout" | "stalled" | "cancelled" | "spawn-error"): void {
    if (job.finished) return;
    job.finished = true;
    if (job.timeoutTimer) clearTimeout(job.timeoutTimer);
    job.timeoutTimer = undefined;
    if (job.usefulProgressTimer) clearTimeout(job.usefulProgressTimer);
    job.usefulProgressTimer = undefined;
    if (reason) job.terminationReason = reason;
    job.child = undefined;
    job.status = code === 0 && !reason ? "stopped" : "error";
    job.lastActivity = new Date().toISOString();
    const native = extractNativeSessionId(`${job.stdout}\n${job.stderr}`);
    if (native) job.nativeSessionId = native.slice(0, 128);
    const output = redactSensitive(stripSessionReceipt(job.stdout)).trim();
    if (output || code !== 0) {
      const text = output || (reason === "timeout"
        ? "Hermes CLI job exceeded its bounded timeout and was terminated."
        : "Hermes CLI job failed before producing a final response.");
      job.messages.push({
        id: `${job.id}:assistant:${job.messages.length + 1}`,
        role: "assistant",
        timestamp: job.lastActivity,
        text,
        parts: [{ type: "text", text }],
      });
      this.emitEvent({ kind: "message.updated", harness: "hermes", sessionId: job.id, nativeType: "cli-final-output" });
    }
    this.emitEvent({ kind: job.status === "stopped" ? "turn.completed" : "turn.failed", harness: "hermes", sessionId: job.id, status: job.status === "stopped" ? "idle" : "error", nativeType: `cli-${reason || "exit"}` });
  }

  private stopJob(job: HermesJob): ControlResult {
    if (job.child && job.status === "running") {
      const child = job.child;
      try { job.child.kill("SIGTERM"); } catch { /* already exited */ }
      if (job.timeoutTimer) clearTimeout(job.timeoutTimer);
      job.timeoutTimer = undefined;
      if (job.usefulProgressTimer) clearTimeout(job.usefulProgressTimer);
      job.usefulProgressTimer = undefined;
      job.terminationReason = "cancelled";
      job.finished = true;
      job.child = undefined;
      job.status = "stopped";
      job.lastActivity = new Date().toISOString();
      this.emitEvent({ kind: "turn.completed", harness: "hermes", sessionId: job.id, status: "idle", nativeType: "cli-cancelled" });
      void child;
    }
    return { ok: true, sessionId: job.id };
  }

  private jobToSession(job: HermesJob): AgentSession {
    const last = [...job.messages].reverse().find((message) => message.role !== "tool");
    return {
      id: job.id,
      harness: "hermes",
      status: job.status,
      title: job.title,
      cwd: job.cwd,
      hostId: localSessionHostId(),
      lastActivity: job.lastActivity,
      model: job.model,
      needsPermission: false,
      messageCount: job.messages.length,
      lastMessage: last?.text,
      meta: {
        transport: "hermes-cli-job",
        createdAt: job.createdAt,
        nativeSessionId: job.nativeSessionId,
        execution: job.execution,
        timeoutMs: job.timeoutMs,
        timedOut: job.timedOut === true,
        terminationReason: job.terminationReason,
        lastUsefulActivity: job.lastUsefulActivity,
        usefulProgressTimeoutMs: this.jobUsefulProgressTimeoutMs,
        progressSource: "hermes-cli-output",
      },
    };
  }

  private toSession(row: Conversation, fallbackId?: string): AgentSession {
    const id = String(row.session_key || fallbackId || "");
    const origin = { platform: row.platform, chat_id: row.chat_id, thread_id: row.thread_id, chat_type: row.chat_type };
    return {
      id,
      harness: "hermes",
      status: "idle",
      title: row.display_name || row.chat_name || id,
      cwd: this.config.cwd || process.cwd(),
      hostId: localSessionHostId(),
      lastActivity: iso(row.updated_at),
      model: row.model,
      needsPermission: false,
      messageCount: undefined,
      costUsd: typeof row.actual_cost_usd === "number" ? row.actual_cost_usd : undefined,
      meta: {
        createdAt: row.created_at && Number.isFinite(Date.parse(row.created_at)) ? new Date(row.created_at).toISOString() : undefined,
        transport: "hermes-mcp",
        sessionId: row.session_id,
        sessionKey: id,
        platform: row.platform,
        chatId: row.chat_id,
        origin,
        ...(row.billing_provider ? { billing_provider: row.billing_provider } : {}),
        ...(typeof row.input_tokens === "number" ? { input_tokens: row.input_tokens } : {}),
        ...(typeof row.output_tokens === "number" ? { output_tokens: row.output_tokens } : {}),
        ...(typeof row.total_tokens === "number" ? { total_tokens: row.total_tokens } : {}),
        ...(typeof row.cache_read_tokens === "number" ? { cache_read_tokens: row.cache_read_tokens } : {}),
        ...(typeof row.cache_write_tokens === "number" ? { cache_write_tokens: row.cache_write_tokens } : {}),
        ...(typeof row.estimated_cost_usd === "number" ? { hermes_estimated_cost_usd: row.estimated_cost_usd } : {}),
        lineage: { kind: "unknown", reason: "Hermes MCP does not expose session parent/child lineage" },
        history: { source: "live-cache", complete: false, warning: "Public Hermes MCP exposes rendered messages, not native session export" },
      },
    };
  }
}

function boundedAppend(current: string, chunk: string): string {
  const next = current + chunk;
  return next.length <= MAX_JOB_OUTPUT ? next : next.slice(next.length - MAX_JOB_OUTPUT);
}

function envNumber(name: string): number | undefined {
  const raw = process.env[name];
  if (raw === undefined || raw.trim() === "") return undefined;
  const value = Number(raw);
  return Number.isFinite(value) ? value : undefined;
}

function normalizeJobTimeout(value: number): number {
  if (!Number.isFinite(value) || value < 1_000 || value > MAX_JOB_TIMEOUT_MS) {
    throw new Error(`Hermes health job timeout must be between 1000 and ${MAX_JOB_TIMEOUT_MS} ms`);
  }
  return Math.floor(value);
}

function normalizeUsefulProgressTimeout(value: number, jobTimeoutMs: number): number {
  if (!Number.isFinite(value) || value < 1_000 || value > jobTimeoutMs) {
    throw new Error("Hermes useful progress timeout must be between 1000 ms and the job timeout");
  }
  return Math.floor(value);
}

function normalizeObservationTimeout(value: number): number {
  if (!Number.isFinite(value) || value < 10 || value > 60_000) {
    throw new Error("Hermes observation timeout must be between 10 and 60000 ms");
  }
  return Math.floor(value);
}

function stripAnsi(value: string): string {
  return value.replace(/\u001b\[[0-?]*[ -\/]*[@-~]/g, "");
}

function isUsefulProgressLine(line: string): boolean {
  const normalized = line.trim();
  if (!normalized) return false;
  if (/^initializing agent(?:\.{3})?$/i.test(normalized)) return false;
  if (/^[─━\-_=]{8,}$/.test(normalized)) return false;
  return true;
}

function redactSensitive(value: string): string {
  return value
    .replace(/(authorization\s*:\s*bearer\s+)[^\s,;]+/gi, "$1[redacted]")
    .replace(/(bearer\s+)[^\s,;]+/gi, "$1[redacted]")
    .replace(/\b(api[_-]?key|access[_-]?token|refresh[_-]?token|token|secret|password|credential)\s*[:=]\s*([^\s,;]+)/gi, "$1=[redacted]")
    .replace(/([?&](?:token|key|secret|password|signature)=)[^&\s]+/gi, "$1[redacted]");
}

function extractNativeSessionId(value: string): string | undefined {
  const patterns = [
    /(?:^|\n)\s*session_id\s*[:=]\s*([^\s\n]+)/i,
    /(?:^|\n)\s*session(?:\s+id)?\s*:\s*([^\s\n]+)/i,
  ];
  for (const pattern of patterns) {
    const match = value.match(pattern)?.[1];
    if (match) return match;
  }
  return undefined;
}

function stripSessionReceipt(value: string): string {
  return value
    .replace(/^\s*session_id\s*[:=]\s*[^\n]+\n?/gim, "")
    .replace(/^\s*session(?:\s+id)?\s*:\s*[^\n]+\n?/gim, "");
}

function withTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Hermes observation MCP timed out")), timeoutMs);
    promise.then(
      (value) => { clearTimeout(timer); resolve(value); },
      (error) => { clearTimeout(timer); reject(error); },
    );
  });
}

class StdioHermesToolClient implements HermesToolClient {
  private nextId = 1;
  private readonly pending = new Map<number, { resolve: (value: unknown) => void; reject: (reason: Error) => void }>();
  private buffer = "";
  private initialized?: Promise<void>;
  private readonly notificationListeners = new Set<(method: string, params: JsonObject) => void>();
  constructor(private readonly child: ChildProcessWithoutNullStreams) {
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => this.consume(chunk));
    child.once("error", (error) => this.failPending(error));
    child.once("exit", (code, signal) => this.failPending(new Error(`Hermes MCP process exited (${code ?? "null"}, ${signal ?? "none"})`)));
  }
  onNotification(handler: (method: string, params: JsonObject) => void): () => void {
    this.notificationListeners.add(handler);
    return () => { this.notificationListeners.delete(handler); };
  }
  async callTool(name: string, args: JsonObject = {}): Promise<unknown> {
    await this.ensureInitialized();
    return this.unwrap(await this.request("tools/call", { name, arguments: args }));
  }
  private async ensureInitialized(): Promise<void> {
    if (!this.initialized) {
      this.initialized = this.request("initialize", {
        protocolVersion: "2025-03-26",
        capabilities: {},
        clientInfo: { name: "agent-herder", version: "0.1.0" },
      }).then(async () => {
        this.notify("notifications/initialized", {});
      });
    }
    await this.initialized;
  }
  private request(method: string, params: JsonObject): Promise<unknown> {
    const id = this.nextId++;
    this.child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    return new Promise((resolve, reject) => this.pending.set(id, { resolve, reject }));
  }
  private notify(method: string, params: JsonObject): void {
    this.child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method, params })}\n`);
  }
  private failPending(error: Error): void {
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
  }
  async close(): Promise<void> { this.child.kill(); }
  private consume(chunk: string): void {
    this.buffer += chunk;
    for (;;) {
      const newline = this.buffer.indexOf("\n");
      if (newline < 0) return;
      const line = this.buffer.slice(0, newline).trim();
      this.buffer = this.buffer.slice(newline + 1);
      if (!line) continue;
      try {
        const message = JSON.parse(line) as { id?: number; result?: unknown; method?: string; params?: JsonObject };
        if (typeof message.method === "string" && message.id === undefined) {
          for (const listener of [...this.notificationListeners]) {
            try { listener(message.method, message.params || {}); } catch { /* isolate listeners */ }
          }
        }
        if (typeof message.id === "number") {
          const pending = this.pending.get(message.id);
          if (pending) {
            const error = (message as { error?: { message?: string } }).error;
            error ? pending.reject(new Error(error.message || "Hermes MCP request failed")) : pending.resolve(this.unwrap(message.result));
          }
        }
        this.pending.delete(message.id as number);
      } catch { /* Ignore non-JSON diagnostics on stdout; tool errors are returned by MCP. */ }
    }
  }
  private unwrap(result: unknown): unknown {
    const content = (result as JsonObject | undefined)?.content;
    if (Array.isArray(content)) {
      const text = content.find((part) => (part as JsonObject)?.type === "text") as JsonObject | undefined;
      return text?.text ?? result;
    }
    return result;
  }
}
