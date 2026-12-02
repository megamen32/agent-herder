import { ids } from "../model-catalog/parsers.js";
import { discoverClaude } from "../model-catalog/claude.js";
import { HarnessAdapter, AgentSession, CreateSessionOptions, RawTranscriptExport, SendMessageOptions, SetPermissionsOptions, localSessionHostId } from "../types/index.js";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { readFile, readdir, stat, access, open } from "node:fs/promises";
import { join, dirname, resolve } from "node:path";
import { homedir } from "node:os";
import { randomUUID } from "node:crypto";
import { spawnDetachedWorkload } from "../workload-launcher.js";

const execFileAsync = promisify(execFile);

const CLAUDE_WEB_API = "https://api.anthropic.com/v1/sessions";
async function claudeWebToken(): Promise<string> {
  const dir = process.env.HERDER_CLAUDE_WEB_CONFIG_DIR || "/home/roomhacker/.claude-web";
  const raw = JSON.parse(await readFile(join(dir, ".credentials.json"), "utf8")) as Record<string, any>;
  const token = raw.claudeAiOauth?.accessToken;
  if (typeof token !== "string" || !token) throw new Error("Claude Web OAuth token unavailable");
  return token;
}
async function claudeWebRequest(path: string, query = "", init: RequestInit = {}): Promise<any> {
  const response = await fetch(`${CLAUDE_WEB_API}/${path}${query}`, { ...init, headers: {
    authorization: `Bearer ${await claudeWebToken()}`,
    "anthropic-version": "2023-06-01",
    "anthropic-beta": "ccr-byoc-2025-07-29",
    ...(init.body ? { "content-type": "application/json" } : {}),
  }});
  if (!response.ok) throw new Error(`Claude Web API ${response.status}`);
  return response.json();
}
async function claudeWebList(parent?: string): Promise<any[]> {
  const rows: any[] = [];
  let after: string | undefined;
  for (let page = 0; page < 20; page++) {
    const query = `?limit=100${parent ? `&parent_session_id=${encodeURIComponent(parent)}` : ""}${after ? `&after_id=${encodeURIComponent(after)}` : ""}`;
    const body = await claudeWebRequest("", query);
    rows.push(...(body.data || []).filter((row: any) => !parent || row.parent_session_id === parent));
    if (!body.has_more || !body.last_id) break;
    after = body.last_id;
  }
  return rows;
}
function claudeWebSession(row: any): AgentSession {
  return { id: row.id, harness: "claude", status: row.connection_status === "connected" ? "running" : "stopped",
    title: row.title || "Untitled session", cwd: row.session_context?.cwd || "", hostId: "claude-web",
    lastActivity: row.updated_at || row.created_at || new Date().toISOString(), model: row.configured_model,
    needsPermission: false, meta: { claudeWeb: true, origin: row.origin, parentSessionId: row.parent_session_id ?? null } };
}

interface ParsedSession {
  title: string;
  cwd: string;
  lastActivity: string;
  model?: string;
  messageCount: number;
  lastMessage?: string;
  inputTokens?: number;
  outputTokens?: number;
  cacheReadTokens?: number;
  cacheWriteTokens?: number;
}

/**
 * Claude Code adapter — uses CLI commands and session files on disk.
 *
 * Claude Code stores current sessions in ~/.claude/projects/<hash>/<id>.jsonl;
 * older releases used ~/.claude/projects/<hash>/sessions/<id>.jsonl.
 * The adapter reads session files from disk for rich metadata extraction
 * (model, last message, transcript).
 */
import { registerHarnessRuntimeCapabilities, type HarnessRuntimeCapabilities } from "../types/harness-runtime.js";

const RUNTIME_CAPS: HarnessRuntimeCapabilities = { autopilotDispatch: "returnNextGoal", hookDrivenStop: true, browserChat: false, autopilotEligible: true, localInject: false, humanStopObserver: false };
registerHarnessRuntimeCapabilities('claude', RUNTIME_CAPS);
export class ClaudeCodeAdapter implements HarnessAdapter {
  readonly type = "claude" as const;
  readonly name = "Claude Code";
  readonly runtimeCapabilities = RUNTIME_CAPS;

  private claudeBin: string;
  private claudeDir: string;

  constructor(config: { claudeBin?: string; claudeDir?: string } = {}) {
    this.claudeBin = config.claudeBin || process.env.CLAUDE_BIN || "claude";
    this.claudeDir = config.claudeDir || join(homedir(), ".claude");
  }

  async init(): Promise<void> {
    try {
      await execFileAsync(this.claudeBin, ["--version"], { timeout: 10000 });
    } catch {
      throw new Error(
        `'${this.claudeBin}' not found or not executable. Make sure Claude Code CLI is installed.`
      );
    }
  }

  async listSessions(): Promise<AgentSession[]> {
    const sessions = await this.listSessionsFromDisk();
    const runningPids = await this.getRunningClaudePids();
    let remote: AgentSession[] = [];
    try { remote = (await claudeWebList()).map(claudeWebSession); } catch { /* local Claude remains available */ }
    const merged = [...remote, ...sessions].filter((session, index, all) => all.findIndex((other) => other.id === session.id && other.hostId === session.hostId) === index);
    return merged.map((s) => ({
      ...s,
      status: s.hostId === "claude-web" ? ((s as AgentSession).status ?? "stopped") : (runningPids.has(s.id) ? ("running" as const) : ("stopped" as const)),
    }));
  }

  async getSession(id: string): Promise<AgentSession | null> {
    if (id.startsWith("session_")) {
      try { return claudeWebSession(await claudeWebRequest(id)); } catch { /* local Claude session */ }
    }
    const all = await this.listSessions();
    const found = all.find((s) => s.id === id);
    if (!found) {
      const filePath = await this.findSessionFile(id);
      if (!filePath) return null;
      const parsed = await this.parseSessionFile(filePath, "");
      const runningPids = await this.getRunningClaudePids();
      return {
        id,
        harness: "claude",
        status: runningPids.has(id) ? "running" : "stopped",
        title: parsed.title,
        cwd: parsed.cwd,
        hostId: localSessionHostId(),
        lastActivity: parsed.lastActivity,
        model: parsed.model,
        needsPermission: false,
        messageCount: parsed.messageCount,
        lastMessage: parsed.lastMessage,
        meta: { filePath,
          ...(parsed.inputTokens !== undefined ? { input_tokens: parsed.inputTokens } : {}),
          ...(parsed.outputTokens !== undefined ? { output_tokens: parsed.outputTokens } : {}),
          ...(parsed.cacheReadTokens !== undefined ? { cache_read_tokens: parsed.cacheReadTokens } : {}),
          ...(parsed.cacheWriteTokens !== undefined ? { cache_write_tokens: parsed.cacheWriteTokens } : {}),
          ...((parsed.inputTokens !== undefined || parsed.outputTokens !== undefined) ? { total_tokens: (parsed.inputTokens ?? 0) + (parsed.outputTokens ?? 0) } : {}),
        },
      };
    }

    // Details for one selected session may afford a full scan: enrich model and
    // usage without making the dashboard list parse every large JSONL file.
    const filePath = found.meta?.filePath as string | undefined;
    if (filePath) {
      try {
        const parsed = await this.parseSessionFile(filePath, "", true);
        return {
          ...found,
          model: parsed.model || found.model,
          messageCount: parsed.messageCount,
          lastMessage: parsed.lastMessage || found.lastMessage,
          meta: {
            ...found.meta,
            ...(parsed.inputTokens !== undefined ? { input_tokens: parsed.inputTokens } : {}),
            ...(parsed.outputTokens !== undefined ? { output_tokens: parsed.outputTokens } : {}),
            ...(parsed.cacheReadTokens !== undefined ? { cache_read_tokens: parsed.cacheReadTokens } : {}),
            ...(parsed.cacheWriteTokens !== undefined ? { cache_write_tokens: parsed.cacheWriteTokens } : {}),
            ...((parsed.inputTokens !== undefined || parsed.outputTokens !== undefined) ? { total_tokens: (parsed.inputTokens ?? 0) + (parsed.outputTokens ?? 0) } : {}),
          },
        };
      } catch { /* keep sampled metadata */ }
    }
    return found;
  }

  async getParent(id: string): Promise<AgentSession | null> {
    if (!id.startsWith("session_")) return null;
    const row = await claudeWebRequest(id);
    return typeof row.parent_session_id === "string" ? this.getSession(row.parent_session_id) : null;
  }

  async listChildren(id: string): Promise<AgentSession[]> {
    if (!id.startsWith("session_")) return [];
    const children = new Map<string, AgentSession>();
    for (const child of await claudeWebList(id)) children.set(child.id, claudeWebSession(child));
    let after: string | undefined;
    for (let page = 0; page < 20; page++) {
      const query = `?limit=100${after ? `&after_id=${encodeURIComponent(after)}` : ""}`;
      const body = await claudeWebRequest(`${id}/events`, query);
      for (const event of body.data || []) {
        const text = JSON.stringify(event);
        const ids = text.match(/session_[A-Za-z0-9]+/g) || [];
        for (const childId of ids) {
          if (childId === id || children.has(childId)) continue;
          try {
            const child = await claudeWebRequest(childId);
            if (child.parent_session_id === id) children.set(childId, claudeWebSession(child));
          } catch { /* event payloads can contain stale references */ }
        }
      }
      if (!body.has_more || !body.last_id) break;
      after = body.last_id;
    }
    return [...children.values()];
  }

  async renameSession(id: string, options: { title: string }) {
    if (!id.startsWith("session_")) return { ok: false, error: "Claude Web session required" };
    await claudeWebRequest(id, "", { method: "PATCH", body: JSON.stringify({ title: options.title }) });
    return { ok: true, sessionId: id, title: options.title };
  }

  async cancelTurn(id: string) {
    if (!id.startsWith("session_")) return { ok: false, error: "Claude Web session required" };
    await claudeWebRequest(`${id}/interrupt`, "", { method: "POST", body: "{}" });
    return { ok: true };
  }

  async archiveSession(id: string) {
    if (!id.startsWith("session_")) return { ok: false, error: "Claude Web session required" };
    await claudeWebRequest(`${id}/archive`, "", { method: "POST", body: "{}" });
    return { ok: true };
  }


  async createSession(options: CreateSessionOptions): Promise<AgentSession> {
    if (options.reasoningEffort !== undefined || options.serviceTier !== undefined) {
      throw new Error("reasoningEffort and serviceTier require the Codex harness");
    }
    if (options.effort || options.thinkingBudget !== undefined || options.permissionMode) throw new Error("Claude creation settings require ENABLE_CLAUDE_SDK");
    const id = randomUUID();
    const cwd = resolve(options.cwd);
    const args = [
      "-p",
      "Session initialized from Agent Herder. Wait for the user's task.",
      "--session-id", id,
      "--name", options.name,
      "--output-format", "json",
    ];
    if (options.model) args.push("--model", options.model);
    spawnDetachedWorkload(this.claudeBin, args, { label: "claude-session", cwd, stdio: "ignore" });
    return {
      id, harness: "claude", status: "running", title: options.name, cwd,
      hostId: localSessionHostId(),
      lastActivity: new Date().toISOString(), model: options.model, needsPermission: false, messageCount: 0,
      meta: { transientLaunch: true },
    };
  }

  async sendMessage(id: string, options: SendMessageOptions): Promise<{ ok: boolean; error?: string }> {
    const session = await this.getSession(id);
    if (!session) return { ok: false, error: `Session ${id} not found` };

    const args = [
      "-p",
      options.message,
      "--resume",
      id,
      "--output-format",
      "json",
    ];

    if (options.queue) {
      spawnDetachedWorkload(this.claudeBin, args, { label: "claude-queue", cwd: session.cwd, stdio: "ignore" });
      return { ok: true };
    }

    try {
      await execFileAsync(this.claudeBin, args, {
        cwd: session.cwd,
        timeout: 300000,
      });
      return { ok: true };
    } catch (err) {
      return { ok: false, error: (err as Error).message };
    }
  }

  async stopSession(id: string): Promise<{ ok: boolean; error?: string }> {
    const runningPids = await this.getRunningClaudePids();
    const pid = runningPids.get(id);
    if (!pid) return { ok: false, error: `No running process found for session ${id}` };

    try {
      process.kill(pid, "SIGTERM");
      return { ok: true };
    } catch (err) {
      return { ok: false, error: (err as Error).message };
    }
  }

  async respondPermission(
    _sessionId: string,
    _permissionId: string,
    _response: "allow" | "deny",
    _remember?: boolean
  ): Promise<{ ok: boolean; error?: string }> {
    return {
      ok: false,
      error: "Claude Code CLI does not support remote permission response. Use --allowedTools when starting the session, or use the Agent SDK with a custom permission callback.",
    };
  }

  async setPermissions(_sessionId: string, options: SetPermissionsOptions): Promise<{ ok: boolean; error?: string }> {
    if (options.allowedTools || options.mode) {
      return {
        ok: false,
        error:
          "Claude Code permissions are set at launch time. Use --allowedTools flag (e.g. 'claude -p \"task\" --allowedTools \"Read,Edit,Bash\"') or configure in .claude/settings.json.",
      };
    }
    return { ok: true };
  }

  async changeModel(_sessionId: string, model: string): Promise<{ ok: boolean; error?: string }> {
    // Claude Code CLI doesn't support changing model mid-session.
    // Model is set at launch with --model flag or in settings.
    return {
      ok: false,
      error: `Claude Code CLI cannot change model for existing sessions. Start a new session with --model ${model} or set it in ~/.claude/settings.json under "model".`,
    };
  }

  async listModels() {
    return ids(await discoverClaude(this.claudeBin, process.env.CLAUDE_CONFIG_DIR || this.claudeDir));
  }

  /**
   * Get the full transcript of a session for summarization.
   * Reads the JSONL file and extracts all text content.
   */
  async getTranscript(id: string): Promise<string | null> {
    const filePath = await this.findSessionFile(id);
    return filePath ? this.extractTranscriptText(filePath) : null;
  }

  async getRawTranscript(id: string, signal?: AbortSignal): Promise<RawTranscriptExport | null> {
    const filePath = await this.findSessionFile(id);
    if (!filePath) return null;
    return {
      bytes: await readFile(filePath, { signal }),
      complete: true,
      source: { kind: "native-file", location: filePath, format: "jsonl" },
      timestampCoverage: "native",
    };
  }

  /** Only a bounded native tail is needed to monitor a closed session. */
  async readProgress(id: string) {
    const file = await this.findSessionFile(id);
    if (!file) return {};
    const handle = await open(file, "r");
    let lastTool: string | undefined;
    let lastAssistantLine: string | undefined;
    try {
      const { size } = await handle.stat();
      const tail = Buffer.alloc(Math.min(size, 65536));
      const { bytesRead } = await handle.read(tail, 0, tail.length, size - tail.length);
      for (const line of tail.toString("utf8", 0, bytesRead).split("\n")) {
        try {
          const entry = JSON.parse(line);
          if (entry.type !== "assistant" || !Array.isArray(entry.message?.content)) continue;
          for (const block of entry.message.content) {
            if (block.type === "tool_use" && typeof block.name === "string") lastTool = block.name;
            if (block.type === "text" && typeof block.text === "string" && block.text.trim()) {
              lastAssistantLine = block.text.trim().split(/\r?\n/).at(-1)?.slice(0, 240);
            }
          }
        } catch { /* A tail can begin mid-record. */ }
      }
    } finally { await handle.close(); }
    return { lastTool, lastAssistantLine };
  }

  // ---- Internal helpers ----

  private async listSessionsFromDisk(): Promise<Omit<AgentSession, "status">[]> {
    const projectsDir = join(this.claudeDir, "projects");
    const sessions: Omit<AgentSession, "status">[] = [];
    const candidates: Array<{ id: string; hash: string; filePath: string; mtimeMs: number }> = [];

    try {
      const projectHashes = await readdir(projectsDir);
      for (const hash of projectHashes) {
        const projectDir = join(projectsDir, hash);
        for (const sessionDir of [projectDir, join(projectDir, "sessions")]) {
          try {
            const files = await readdir(sessionDir, { withFileTypes: true });
            for (const file of files) {
              if (!file.isFile() || !file.name.endsWith(".jsonl")) continue;
              const filePath = join(sessionDir, file.name);
              const fileStat = await stat(filePath);
              candidates.push({ id: file.name.slice(0, -".jsonl".length), hash, filePath, mtimeMs: fileStat.mtimeMs });
            }
          } catch {
            // This Claude Code layout is absent for the project.
          }
        }
      }
    } catch {
      // No projects dir at all
    }

    candidates.sort((left, right) => right.mtimeMs - left.mtimeMs);
    const limit = boundedPositiveInteger(process.env.CLAUDE_SESSION_LIMIT, 100, 500);
    const seen = new Set<string>();
    const selected = candidates.filter((candidate) => {
      if (seen.has(candidate.id)) return false;
      seen.add(candidate.id);
      return true;
    }).slice(0, limit);
    for (let offset = 0; offset < selected.length; offset += 8) {
      const batch = await Promise.all(selected.slice(offset, offset + 8).map(async ({ id, hash, filePath }) => {
        try {
          const info = await this.parseSessionFile(filePath, hash);
          return {
            id,
            harness: "claude" as const,
            title: info.title,
            cwd: info.cwd,
            hostId: localSessionHostId(),
            lastActivity: info.lastActivity,
            model: info.model,
            needsPermission: false,
            messageCount: info.messageCount,
            lastMessage: info.lastMessage,
            meta: { projectHash: hash, filePath,
              ...(info.inputTokens !== undefined ? { input_tokens: info.inputTokens } : {}),
              ...(info.outputTokens !== undefined ? { output_tokens: info.outputTokens } : {}),
              ...(info.cacheReadTokens !== undefined ? { cache_read_tokens: info.cacheReadTokens } : {}),
              ...(info.cacheWriteTokens !== undefined ? { cache_write_tokens: info.cacheWriteTokens } : {}),
              ...((info.inputTokens !== undefined || info.outputTokens !== undefined) ? { total_tokens: (info.inputTokens ?? 0) + (info.outputTokens ?? 0) } : {}),
            },
          };
        } catch {
          return null;
        }
      }));
      sessions.push(...batch.filter((session): session is NonNullable<typeof session> => session !== null));
    }
    sessions.sort((a, b) => new Date(b.lastActivity).getTime() - new Date(a.lastActivity).getTime());
    return sessions;
  }

  private async parseSessionFile(
    filePath: string,
    _projectHash: string,
    full = false,
  ): Promise<ParsedSession> {
    const fileStat = await stat(filePath);
    const lines = full
      ? (await readFile(filePath, "utf8")).split("\n").filter(Boolean)
      : (await readSessionSample(filePath)).lines;
    let title = "Untitled session";
    let model: string | undefined;
    let messageCount = 0;
    let lastMessage: string | undefined;
    let lastHumanMsg = "";
    let lastAssistantMsg = "";
    let inputTokens = 0;
    let outputTokens = 0;
    let cacheReadTokens = 0;
    let cacheWriteTokens = 0;
    let sawUsage = false;

    for (const line of lines) {
      try {
        const entry = JSON.parse(line);
        messageCount++;

        // Extract title from first user message
        if (!title || title === "Untitled session") {
          if ((entry.type === "human" || entry.type === "user" || entry.message?.role === "user") && entry.message?.content) {
            const text = this.extractTextContent(entry.message.content);
            if (text) title = text.slice(0, 120);
          }
        }

        // Track last human and assistant messages
        if ((entry.type === "human" || entry.type === "user" || entry.message?.role === "user") && entry.message?.content) {
          const text = this.extractTextContent(entry.message.content);
          if (text) lastHumanMsg = text;
        }
        if (entry.type === "assistant" && entry.message?.content) {
          const text = this.extractAssistantText(entry.message.content);
          if (text) lastAssistantMsg = text;
        }

        const usage = entry.message?.usage || entry.usage;
        if (usage && typeof usage === "object") {
          const n = (key: string) => typeof usage[key] === "number" ? usage[key] as number : 0;
          inputTokens += n("input_tokens");
          outputTokens += n("output_tokens");
          cacheReadTokens += n("cache_read_input_tokens") + n("cache_read_tokens");
          cacheWriteTokens += n("cache_creation_input_tokens") + n("cache_write_tokens");
          sawUsage = true;
        }

        // Extract model — look for model in multiple places
        if (!model) {
          if (entry.model) {
            model = entry.model;
          } else if (entry.message?.model) {
            model = entry.message.model;
          } else if (entry.message?.metadata?.model) {
            model = entry.message.metadata.model;
          }
        }
        // Keep updating model to get the most recent one used
        if (entry.model) model = entry.model;
        else if (entry.message?.model) model = entry.message.model;
      } catch {
        // skip bad lines
      }
    }

    // Prefer last assistant message, fall back to last human message
    lastMessage = lastAssistantMsg || lastHumanMsg || undefined;
    if (lastMessage && lastMessage.length > 300) {
      lastMessage = lastMessage.slice(0, 300) + "...";
    }

    // Current transcripts carry cwd on each event. Older layouts may use project.json.
    let cwd = process.cwd();
    for (const line of lines) {
      try {
        const entry = JSON.parse(line);
        if (typeof entry.cwd === "string" && entry.cwd.trim()) cwd = entry.cwd;
      } catch { /* ignore malformed lines */ }
    }
    try {
      const parent = dirname(filePath);
      const projectFile = join(parent.endsWith("/sessions") ? dirname(parent) : parent, "project.json");
      const proj = JSON.parse(await readFile(projectFile, "utf-8"));
      if (proj.path) cwd = proj.path;
    } catch {
      // fallback
    }

    return {
      title,
      cwd,
      lastActivity: fileStat.mtime.toISOString(),
      model,
      messageCount,
      lastMessage,
      ...(sawUsage ? { inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens } : {}),
    };
  }

  /**
   * Extract plain text from a Claude message content block.
   */
  private extractTextContent(content: unknown): string {
    if (typeof content === "string") return content;
    if (Array.isArray(content)) {
      const textBlock = content.find((b: { type?: string; text?: string }) => b.type === "text" && b.text);
      return textBlock?.text || "";
    }
    return "";
  }

  /**
   * Extract text from assistant message, including tool_use summaries.
   */
  private extractAssistantText(content: unknown): string {
    if (typeof content === "string") return content;
    if (!Array.isArray(content)) return "";

    const parts: string[] = [];
    for (const block of content) {
      if (block.type === "text" && block.text) {
        parts.push(block.text);
      } else if (block.type === "tool_use" && block.name) {
        parts.push(`[Tool: ${block.name}]`);
      } else if (block.type === "tool_result") {
        // Skip tool results (too verbose)
        continue;
      }
    }
    return parts.join(" ").trim();
  }

  /**
   * Extract full transcript text from a JSONL session file for summarization.
   */
  private async extractTranscriptText(filePath: string): Promise<string> {
    const content = await readFile(filePath, "utf-8");
    const lines = content.split("\n").filter(Boolean);
    const parts: string[] = [];

    for (const line of lines) {
      try {
        const entry = JSON.parse(line);
        const role = entry.type === "human" || entry.type === "user" || entry.message?.role === "user"
          ? "User"
          : entry.type === "assistant" || entry.message?.role === "assistant"
            ? "Assistant"
            : entry.type;
        if (role === "User" || role === "Assistant") {
          const text = role === "User"
            ? this.extractTextContent(entry.message?.content)
            : this.extractAssistantText(entry.message?.content);
          if (text && text.length > 0) {
            parts.push(`${role}: ${text.slice(0, 2000)}`);
          }
        }
      } catch {
        continue;
      }
    }

    return parts.join("\n\n");
  }

  private async findSessionFile(id: string): Promise<string | null> {
    if (!id || /[\\/\x00]/.test(id)) return null;
    const projectsDir = join(this.claudeDir, "projects");
    try {
      for (const hash of await readdir(projectsDir)) {
        for (const filePath of [
          join(projectsDir, hash, `${id}.jsonl`),
          join(projectsDir, hash, "sessions", `${id}.jsonl`),
        ]) {
          try {
            await access(filePath);
            return filePath;
          } catch { /* try the next layout */ }
        }
      }
    } catch { /* no projects directory */ }
    return null;
  }

  private async getRunningClaudePids(): Promise<Map<string, number>> {
    const result = new Map<string, number>();
    try {
      const { stdout } = await execFileAsync("pgrep", ["-af", "claude"], { timeout: 5000 });
      for (const line of stdout.split("\n")) {
        const match = line.match(/^(\d+)\s+.*claude.*--session(?:-id)?\s+(\S+)/);
        if (match) {
          result.set(match[2], parseInt(match[1], 10));
        }
        const matchResume = line.match(/^(\d+)\s+.*claude.*--resume\s+(\S+)/);
        if (matchResume) {
          result.set(matchResume[2], parseInt(matchResume[1], 10));
        }
      }
    } catch {
      // pgrep returns non-zero if no matches
    }
    return result;
  }
}

async function readSessionSample(filePath: string): Promise<{ lines: string[]; fileStat: Awaited<ReturnType<typeof stat>> }> {
  const fileStat = await stat(filePath);
  const headBytes = 64 * 1024;
  const tailBytes = 512 * 1024;
  if (fileStat.size <= headBytes + tailBytes) {
    return { lines: (await readFile(filePath, "utf8")).split("\n").filter(Boolean), fileStat };
  }

  const handle = await open(filePath, "r");
  try {
    const head = Buffer.alloc(headBytes);
    const tail = Buffer.alloc(tailBytes);
    const headRead = await handle.read(head, 0, head.length, 0);
    const tailRead = await handle.read(tail, 0, tail.length, fileStat.size - tailBytes);
    const headLines = head.subarray(0, headRead.bytesRead).toString("utf8").split("\n");
    headLines.pop();
    const tailText = tail.subarray(0, tailRead.bytesRead).toString("utf8");
    const firstBreak = tailText.indexOf("\n");
    const tailLines = tailText.slice(firstBreak < 0 ? tailText.length : firstBreak + 1).split("\n").filter(Boolean);
    return { lines: [...headLines.filter(Boolean), ...tailLines], fileStat };
  } finally {
    await handle.close();
  }
}

function boundedPositiveInteger(value: string | undefined, fallback: number, maximum: number): number {
  const parsed = Number(value ?? fallback);
  return Number.isInteger(parsed) && parsed > 0 ? Math.min(parsed, maximum) : fallback;
}
