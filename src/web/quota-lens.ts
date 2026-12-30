// quota-lens: кто тратит квоты моделей (opt-in, ENABLE_QUOTA_LENS=1).
// Мягкие зависимости: node:sqlite, ~/.omniroute/storage.sqlite, ~/.codex/auth.json,
// ~/.fast-agent/sessions — всё опционально; при отсутствии ручки отдают {error}.
// Никаких новых npm-зависимостей: только node:sqlite и глобальный fetch.
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

// динамический импорт мимо tsc: модуль может отсутствовать в старых node
const dynamicImport = (module: string): Promise<any> => import(/* @vite-ignore */ module);

export function isQuotaLensEnabled(): boolean {
  const value = (process.env.ENABLE_QUOTA_LENS ?? "").trim().toLowerCase();
  return value === "1" || value === "true" || value === "yes" || value === "on";
}

const omniDbPath = () => process.env.QUOTA_LENS_DB?.trim() || join(homedir(), ".omniroute", "storage.sqlite");
const codexAuthFile = () => process.env.QUOTA_LENS_CODEX_AUTH?.trim() || join(homedir(), ".codex", "auth.json");
const fastAgentHomePath = () => process.env.QUOTA_LENS_FAST_AGENT_HOME?.trim() || join(homedir(), ".fast-agent", "sessions");

async function omniQuery<T = Record<string, unknown>>(sql: string, params: unknown[] = []): Promise<T[]> {
  const dbPath = omniDbPath();
  if (!existsSync(dbPath)) throw new Error(`omniroute db not found: ${dbPath}`);
  const { DatabaseSync } = await dynamicImport("node:sqlite");
  const open = (): { close(): void; prepare(sql: string): { all(...params: unknown[]): unknown[] } } => {
    try {
      return new DatabaseSync(dbPath, { readOnly: true });
    } catch {
      return new DatabaseSync(dbPath);
    }
  };
  const db = open();
  try {
    return db.prepare(sql).all(...params) as T[];
  } finally {
    db.close();
  }
}

async function omniQuerySafe<T = Record<string, unknown>>(sql: string, params: unknown[] = []): Promise<T[] | { error: string }> {
  try {
    return await omniQuery<T>(sql, params);
  } catch (error) {
    return { error: String((error as Error).message).slice(0, 160) };
  }
}

function localCodexAuth(path = codexAuthFile()): { token: string; accountId: string } {
  if (!existsSync(path)) return { token: "", accountId: "" };
  const parsed = JSON.parse(readFileSync(path, "utf8")) as { tokens?: { access_token?: string; account_id?: string } };
  const token = parsed.tokens?.access_token ?? "";
  const payloadPart = token.split(".")[1] ?? "";
  let accountId = parsed.tokens?.account_id ?? "";
  try {
    const payload = JSON.parse(Buffer.from(payloadPart, "base64url").toString("utf8"));
    accountId ||= payload?.["https://api.openai.com/auth"]?.chatgpt_account_id ?? "";
  } catch {}
  return { token, accountId };
}

function jwtClaim(jwt: string, claim: string): string {
  try {
    const payload = JSON.parse(Buffer.from(jwt.split(".")[1] ?? "", "base64url").toString("utf8"));
    return payload?.["https://api.openai.com/auth"]?.[claim] ?? "";
  } catch {
    return "";
  }
}

// Preserve absent windows as null and keep provider seconds unchanged.
function quotaWindow(value: any): Record<string, unknown> | null {
  if (!value || typeof value !== "object") return null;
  return Object.fromEntries(["used_percent", "limit_window_seconds", "reset_after_seconds", "reset_at"]
    .filter((key) => typeof value[key] === "number" && Number.isFinite(value[key]))
    .map((key) => [key, value[key]]));
}

/** The reader's own bounded deadline; the guard race must stay above it so a
 * slow-but-successful same-account read is evidence, not a discard. */
export const CODEX_USAGE_FETCH_TIMEOUT_MS = 10_000;

export async function readCodexUsage(authPath?: string): Promise<Record<string, unknown>> {
  const { token, accountId } = localCodexAuth(authPath);
  if (!token) return { error: "no local ~/.codex/auth.json" };
  try {
    const response = await fetch("https://chatgpt.com/backend-api/wham/usage", {
      headers: {
        Authorization: `Bearer ${token}`,
        "chatgpt-account-id": accountId,
        "User-Agent": "agent-herder-quota-lens/1.0",
      },
      signal: AbortSignal.timeout(CODEX_USAGE_FETCH_TIMEOUT_MS),
    });
    if (!response.ok) return { error: `HTTP ${response.status}` };
    const data = await response.json() as any;
    const rl = data.rate_limit ?? {};
    return {
      plan: data.plan_type,
      email: data.email,
      primary_used: rl.primary_window?.used_percent,
      primary_reset_s: rl.primary_window?.reset_after_seconds,
      secondary_used: rl.secondary_window?.used_percent,
      limit_reached: rl.limit_reached,
      allowed: rl.allowed,
      primary_window_seconds: rl.primary_window?.limit_window_seconds,
      primary_reset_at: rl.primary_window?.reset_at,
      secondary_window_seconds: rl.secondary_window?.limit_window_seconds,
      secondary_reset_s: rl.secondary_window?.reset_after_seconds,
      secondary_reset_at: rl.secondary_window?.reset_at,
      primary_window: quotaWindow(rl.primary_window),
      secondary_window: quotaWindow(rl.secondary_window),
    };
  } catch (error) {
    return { error: String((error as Error).message).slice(0, 160) };
  }
}

const WINDOW_DAYS = (days: string | null, fallback: number) => {
  const parsed = Number(days);
  return Number.isFinite(parsed) && parsed > 0 && parsed <= 90 ? parsed : fallback;
};

async function summary(days: number) {
  return omniQuerySafe(
    `SELECT model, provider, count(*) calls, sum(tokens_in+tokens_out) tokens,
            count(DISTINCT api_key_name) keys, max(timestamp) last_call, sum(status >= 400) errors
     FROM call_logs
     WHERE timestamp >= datetime('now', ?) AND model NOT IN ('', 'connection-test', 'model-sync')
     GROUP BY model, provider ORDER BY tokens DESC LIMIT 200`,
    [`-${days} days`],
  );
}

async function keySummary(days: number) {
  return omniQuerySafe(
    `SELECT coalesce(api_key_name, '(internal)') key, count(*) calls,
            sum(tokens_in+tokens_out) tokens, max(timestamp) last_call
     FROM call_logs
     WHERE timestamp >= datetime('now', ?) AND model NOT IN ('', 'connection-test', 'model-sync')
     GROUP BY key ORDER BY tokens DESC LIMIT 50`,
    [`-${days} days`],
  );
}

async function callRows(model: string | null, key: string | null, days: number, limit: number) {
  let sql = `SELECT timestamp, provider, model, api_key_name, status, tokens_in+tokens_out tokens, request_type, path
     FROM call_logs WHERE timestamp >= datetime('now', ?)`;
  const params: unknown[] = [`-${days} days`];
  if (model) { sql += " AND model = ?"; params.push(model); }
  if (key) {
    sql += key === "(internal)" ? " AND api_key_name IS NULL" : " AND api_key_name = ?";
    if (key !== "(internal)") params.push(key);
  }
  sql += " ORDER BY timestamp DESC LIMIT ?";
  params.push(limit);
  return omniQuerySafe(sql, params);
}

function listFastAgentSessions(): Record<string, unknown>[] | { error: string } {
  const home = fastAgentHomePath();
  if (!existsSync(home)) return { error: `no dir: ${home}` };
  const out: Record<string, unknown>[] = [];
  const entries = readdirSync(home, { withFileTypes: true })
    .filter((e) => e.isDirectory())
    .slice(0, 60);
  for (const entry of entries) {
    const dir = join(home, entry.name);
    const sessionFile = join(dir, "session.json");
    if (!existsSync(sessionFile)) continue;
    try {
      const session = JSON.parse(readFileSync(sessionFile, "utf8")) as any;
      const agent = session?.continuation?.active_agent || "dev";
      const historyFile = join(dir, `history_${agent}.json`);
      let messages = 0;
      if (existsSync(historyFile)) {
        const raw = JSON.parse(readFileSync(historyFile, "utf8"));
        messages = Array.isArray(raw) ? raw.length : Object.keys(raw?.messages ?? raw ?? {}).length;
      }
      out.push({
        id: session.session_id || entry.name,
        created: session.created_at,
        last_activity: session.last_activity,
        first_user: (session.metadata?.first_user_preview || "").slice(0, 120),
        messages,
      });
    } catch {}
  }
  return out;
}

export async function handleQuotaLensRequest(pathname: string, params: URLSearchParams): Promise<unknown> {
  if (!pathname.startsWith("/api/quota-lens")) return null;
  if (!isQuotaLensEnabled()) return { enabled: false, hint: "set ENABLE_QUOTA_LENS=1 to opt in" };
  const days = WINDOW_DAYS(params.get("days"), 7);
  if (pathname === "/api/quota-lens/status") {
    return {
      enabled: true,
      omniroute_db: existsSync(omniDbPath()),
      codex_auth: existsSync(codexAuthFile()),
      fast_agent_home: existsSync(fastAgentHomePath()),
    };
  }
  if (pathname === "/api/quota-lens/summary") return summary(days);
  if (pathname === "/api/quota-lens/keys") return keySummary(days);
  if (pathname === "/api/quota-lens/rows") {
    return callRows(params.get("model"), params.get("key"), days, Math.min(Number(params.get("limit")) || 400, 2000));
  }
  if (pathname === "/api/quota-lens/codex") return readCodexUsage();
  if (pathname === "/api/quota-lens/fastagent") return listFastAgentSessions();
  return { error: `unknown quota-lens route: ${pathname}` };
}
