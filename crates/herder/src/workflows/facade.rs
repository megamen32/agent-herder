pub(super) const FACADE_DTS: &str = r#"
declare var globalThis: any;
declare var workflowGlobal: any;
/** Ask a model in a fresh child session of this instance. `model` must be an id of the instance catalog; structured asks resolve only after schema validation. */
interface AgentTool { name: string; description?: string; effect: "read" | "write"; inputSchema: unknown; }
interface AgentAskOptions { tools?: AgentTool[]; finalSchema?: unknown; instance?: string; limits?: { maxRounds?: number; maxToolCalls?: number; maxOutputBytes?: number }; timeoutMs?: number; }
declare function agent(harness: string, model?: string): { ask<T = string>(prompt: string, options?: AgentAskOptions): Promise<T> };
interface StepFacade {
  decide: typeof decide;
  ask: typeof ask; agent: typeof agent; mcp: typeof mcp; deliver: typeof deliver;
  callback: typeof callback; sleep: typeof sleep; wait: typeof wait; git: typeof git;
  herder: typeof herder; log: typeof log; phase: typeof phase; now: typeof now;
  report: typeof report; artifact: typeof artifact; step: typeof step; exec: typeof exec;
}
interface StepOptions { deps: unknown; }
declare function decide(name: string, args: unknown): Promise<any>;
/** Journal a named, dependency-addressed unit of work. Calls in its body must use the scoped facade. */
declare function step<T>(name: string, fn: (s: StepFacade) => Promise<T> | T): Promise<T>;
declare function step<T>(name: string, options: StepOptions, fn: (s: StepFacade) => Promise<T> | T): Promise<T>;
/** Pause the run for `value` milliseconds; the pause survives a restart. */
declare function sleep(value: number): Promise<null>;
/** Resource waits require an attached transport; notifications only wake a reread. */
interface WorkflowResourceWait { kind: "mcpResource"; target: string; uri: string; deadlineMs?: number }
declare function wait(condition: unknown): Promise<any>;
/** Call an MCP tool through the owner's GPTAdmin binding; `target` is the server reference, for example "shell:<host>". Not limited to reads and not idempotent. */
declare function mcp(target: string, tool: string, args: unknown, options?: CutOptions): Promise<any>;
/** herder may stop before the answer of a call is saved. Reads and keyed calls of herder itself are then asked again.
 * Any other call ends the run, unless the script says what is right: "repeat" when a second call does no harm (a read);
 * "throw" for a write: the call throws workflow_call_cut and the script reads back whether it happened. */
interface CutOptions { onCut?: "repeat" | "throw" }
/** Native local process execution, enabled only by trusted owner policy. No implicit shell. */
interface ExecOptions {
  /** Retry once if the original command was cut and its result is lost. For safe-to-repeat commands only. */
  onCut?: "repeat";
  argv: string[];
  cwd?: string;
  stdin?: string;
  env?: Record<string, string>;
  timeoutMs?: number;
  maxOutputBytes?: number;
}
interface ExecResult {
  executionId: string;
  exitCode: number | null;
  signal: string | null;
  stdout: string;
  stderr: string;
  durationMs: number;
  timedOut: boolean;
  cancelled: boolean;
  truncated: boolean;
  stdoutBytes: number;
  stderrBytes: number;
}
/** Configuration/spawn errors reject with code; nonzero exit codes resolve normally. */
interface ExecError extends Error { code: string; executionId?: string; }
declare function exec(options: ExecOptions): Promise<ExecResult>;
/** A supplied key is stable across runs of this owner's workflow. Otherwise the call position determines it. */
declare function deliver(value: ({ session_ref: string } | { sessionRef: string }) & { message: string; request_key?: string }): Promise<null>;
/** Send `text` to a Claude cloud session. */
declare function callback(sessionId: string, text: string, options?: CutOptions): Promise<null>;
/** Current time in milliseconds since the Unix epoch; journaled, so a replay sees the same value. */
declare function now(): Promise<number>;
/** Classify a pull's draft, title and labels without any journaled calls. */
declare function pullWithdrawalReason(draft: boolean, title: string, labels: readonly string[]): "draft" | "do not merge (title or label)" | "hold (label)" | undefined;
// Cron body of the autopilot discovery workflow; the host returns before any read when the flag is off.
declare function autopilot(): Promise<unknown>;
// Poll of the admitted chat-run job: `{ active }` while its chat still runs this start.
declare function autopilotRun(args: unknown): Promise<{ active: boolean }>;
/** Append `value` to the run's event list. */
declare function log(value: unknown): Promise<null>;
/** Record an intermediate structured result; status exposes the latest report. */
declare function report(value: unknown): Promise<null>;
interface ArtifactOptions { title: string; description?: string; kind: "markdown" | "json"; primary?: boolean; }
/** Attach durable content to this run. */
declare function artifact(id: string, content: string | unknown, options: ArtifactOptions): Promise<null>;
/** Append a named step to the run's event list. */
declare function phase(value: string): Promise<null>;
/** Call `fn(attempt)` until it resolves or `count` attempts are used; rethrows the last error. */
declare function retry<T>(count: number, fn: (attempt: number) => Promise<T>): Promise<T>;
/** Return the first result; rethrows the last error when every function fails. */
declare function fallback<T>(...fns: Array<() => Promise<T>>): Promise<T>;
/** One step of an `ask` route: where to ask, which model, and how hard to try it. */
interface AskStep {
  /** A model id of the step's instance catalog. */
  model?: string;
  /** Recorded for the run log; `instance` picks where the step runs. */
  harness?: string;
  /** An instance_ref from `discover instances`, e.g. "opencode-noticeplace-local"; omit for this workflow's own instance. */
  instance?: string;
  /** Working directory of a step on another instance; defaults to this workflow's. */
  cwd?: string;
  /** Cap on transient retries (default unlimited). */
  retries?: number;
  /** Exponential backoff base in ms (default 10000, capped at 300000 with jitter). */
  backoffMs?: number;
  /** Idle time in ms before asking the child for status. */
  timeoutMs?: number;
  /** Optional wall-clock limit in ms. */
  maxMs?: number;
  /** Codex reasoning effort, with light accepted as an alias for low. */
  effort?: string;
  /** Up to two same-session corrections for a structured answer. */
  schemaRetries?: number;
}
/**
 * Ask a child session with declarative retries and fallbacks, e.g.
 * ask(prompt, { route: [{ model: "gpt-6.1-terra", retries: 3, backoffMs: 10000, timeoutMs: 1800000 }, { model: "gpt-6.2-sol" },
 *   { instance: "opencode-noticeplace-local", model: "zai-coding-plan/glm-5.4" }] }).
 * Transient errors continue the same session. Quota errors advance the route or wait for reset.
 */
declare function ask<T = string>(prompt: string, options?: { model?: string; route?: AskStep[]; retries?: number; backoffMs?: number; timeoutMs?: number; maxMs?: number; effort?: string; schema?: object; schemaRetries?: number; mutating?: boolean; questions?: boolean; coordinatorTopic?: string; session?: string; onlyUnsent?: boolean; releaseLongQuota?: boolean }): Promise<T>;
declare const REVIEW_SCHEMA: object;
declare function review(options: { path: string; base: string; head: string; files?: string[]; focus: string; acceptance: string; route?: AskStep[]; schema?: object; mode?: "bounded" | "full" }): Promise<{ verdict: "approve" | "request_changes"; findings: Array<{ file: string; line: number; severity: "blocker" | "major" | "minor"; message: string; fix: string }> }>;
interface GitDiffFile { path: string; status: string; additions: number; deletions: number; }
interface GitDiff { base_commit: string; head_commit: string; files: GitDiffFile[]; diff: string; truncated: boolean; omitted: string[]; }
interface GitPull {
  url: string; state: "OPEN" | "MERGED" | "CLOSED"; draft: boolean; branch: string; mergeable: string | null;
  conflict: boolean | null; base: string;
  checks: { passed: number; failed: { name: string; detailsUrl: string | null }[]; pending: string[] };
}
declare function git(operation: { op: "pull"; url: string }): Promise<GitPull>;
/** Read-only git for one repository on this host. */
declare function git(operation: { op: "branches"; path: string; main?: string }): Promise<GitBranches>;
declare function git(operation: { op: "diff"; path: string; base: string; head: string; files?: string[]; max_bytes?: number; full?: boolean }): Promise<GitDiff>;
interface GitBranches {
  repo: string;
  main: string;
  main_commit: string;
  branches: GitBranch[];
  summary: string;
}
interface GitBranch {
  branch: string;
  remote: boolean;
  /** Calendar days between the last commit of the branch and today, local time. */
  age_days: number;
  /** Date of the last commit of the branch, local time. */
  committed: string;
  /** Last commit time of the branch in seconds since the Unix epoch. */
  committed_at: number;
  /** Commits reachable from the branch but not from main. */
  outside_main: number;
  /** Of those, commits other than merges whose patch does not exist on main; the rule of `git cherry`. */
  unique: number;
  /** Of those, commits whose patch already exists on main: what a squash merge leaves behind. */
  equivalent: number;
  /** Directory of the worktree holding the local branch, when there is one. */
  worktree_path: string | null;
}
/** Local reads under the caller's rights, plus goal_set, mailbox_join and mailbox_post with a nonce. One call is limited to 20 s. */
/** Select fields of a successful read before journaling; [selection] maps over arrays. */
type WorkflowReadSelection = true | { [field: string]: WorkflowReadSelection } | [WorkflowReadSelection];
declare function herder(tool: string, args: { [key: string]: unknown }, options?: CutOptions & { select?: WorkflowReadSelection }): Promise<any>;
type WorkflowSecretValue = string | { secretRef: string };
interface WorkflowHttpRequest {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS";
  url: string;
  query?: { [key: string]: WorkflowSecretValue | number | boolean | Array<WorkflowSecretValue | number | boolean> };
  headers?: { [key: string]: WorkflowSecretValue };
  cookies?: { [key: string]: WorkflowSecretValue };
  captureCookies?: boolean;
  body?: unknown;
  timeoutMs?: number;
  retries?: number;
  redirects?: number;
  maxResponseBytes?: number;
}
interface WorkflowHttpResponse {
  status: number;
  headers: { [key: string]: string[] };
  cookies: Array<{ name: string; value: { secretRef: string } }>;
  text: string;
  json: any | null;
}
/** Native bounded HTTP. Secrets require an owner grant in state metadata (httpOrigin), HTTPS, and same-origin redirects. Cookie capture is off unless requested. */
declare function http(request: WorkflowHttpRequest): Promise<WorkflowHttpResponse>;
/** Call one existing bezbrowser child tool through a GPTAdmin node target. */
declare function browser(target: string, tool: string, args: { [key: string]: unknown }): Promise<any>;
interface WorkflowStateSetOptions { secret?: boolean; metadata?: unknown; expectedRevision?: number; }
/** Durable workflow-scoped state. Secret reads return a secret reference, never plaintext. */
declare const state: {
  get(key: string): Promise<any | { secretRef: string } | null>;
  list(): Promise<Array<{ key: string; value: any | null; metadata: any | null; secret: boolean; redacted: boolean; secret_ref: string | null; revision: number; last_writer_run: string | null; last_writer_at_ms: number }>>;
  set(key: string, value: any, options?: WorkflowStateSetOptions): Promise<{ revision: number }>;
  delete(key: string, revision: number): Promise<null>;
};
"#;

