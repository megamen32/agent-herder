import { observedModel } from "./codex-model-observation.js";
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import { hostname, homedir } from "node:os";
import { parse } from "smol-toml";
import { harnessEnv } from "../web/settings-harness-env.js";

interface Observations {
  node: string;
  version: string | null;
  providerHost: string | null;
  status: number | null;
  authPresent: boolean;
  modelAvailability?: Awaited<ReturnType<typeof observedModel>>;
}

export function decideCodexHealth(o: Observations) {
  const reasons: string[] = [];
  const fixes: string[] = [];
  function failure(reason: string, fix: string) {
    reasons.push(reason);
    fixes.push(fix);
  }
  if (!o.version) failure("codex_binary_unavailable", "Install Codex CLI for the executor user and check its PATH.");
  if (!o.providerHost) failure("codex_provider_unconfigured", "Install the approved provider profile for the executor user.");
  else if (o.status === null || o.status < 200 || o.status >= 300)
    failure("codex_provider_unreachable", "Check the configured provider relay and its upstream.");
  if (!o.authPresent) failure("codex_auth_env_missing", "Provision the approved node-local credential in the executor environment.");
  return {...o, can_run: reasons.length === 0, reasons, fixes};
}

export function healthError(health: ReturnType<typeof decideCodexHealth>) {
  if (health.can_run) return undefined;
  return health.reasons.map((code, i) => {
    const detail = code === "codex_provider_unreachable"
      ? ` ${health.providerHost} (HTTP ${health.status ?? "unavailable"})` : "";
    return `${code} on ${health.node}${detail}. ${health.fixes[i]}`;
  }).join(" ");
}

export async function probeCodexHealth(node: string, binary: string, home: string, env: NodeJS.ProcessEnv, model?: string) {
  let providerId = "";
  let url: URL | undefined;
  let authPresent = true;
  let healthPath = "/health";
  try {
    const config = parse(await readFile(join(home, "config.toml"), "utf8"));
    const providers = config.model_providers;
    if (config.model_provider === "opencodex") healthPath = "/readyz";
    if (providers && typeof providers === "object" && typeof config.model_provider === "string") {
      providerId = config.model_provider;
      const provider = Object.hasOwn(providers, config.model_provider) ? Reflect.get(providers, config.model_provider) : undefined;
      if (provider && typeof provider === "object") {
        const key = provider.env_key;
        authPresent = (key === undefined && config.model_provider !== "opencodex") || (typeof key === "string" && Object.hasOwn(env,key) && Boolean(env[key]));
        const base = new URL(provider.base_url);
        if (["http:", "https:"].includes(base.protocol) && !base.username && !base.password && !base.search && !base.hash) url = base;
      }
    }
  } catch { /* Parser and URL errors can contain private configuration. */ }
  const versionProbe = promisify(execFile)(binary, ["--version"], {env:harnessEnv(env), timeout:2500, killSignal:"SIGKILL", maxBuffer:4096})
    .then(({stdout}) => /^codex(?:-cli)?\s+(\d+\.\d+\.\d+(?:[-+][\w.-]+)?)$/i.exec(stdout.trim())?.[1] ?? null)
    .catch(() => null);
  const status = url ? await fetch(new URL(healthPath, url), {
    method:"GET", redirect:"manual", credentials:"omit", signal:AbortSignal.timeout(2500)
  }).then(async response => {
    await response.body?.cancel();
    return response.status;
  }).catch(() => null) : null;
  return decideCodexHealth({...(model && {modelAvailability: await observedModel(home, providerId, model)}),node,version:await versionProbe,providerHost:url?.host ?? null,status,authPresent});
}

export type FleetCodexProbe = (model?: string) => Promise<ReturnType<typeof decideCodexHealth>>;
export class CodexPreflightError extends Error {
  constructor(readonly health: ReturnType<typeof decideCodexHealth>) { super(healthError(health)); }
}

/** Match the ordinary app-server launcher allowlist. Never widen it to satisfy a probe. */
export const localCodexHealth: FleetCodexProbe = (model?: string) => probeCodexHealth(
  hostname(), process.env.CODEX_BIN || "codex", process.env.CODEX_HOME || join(homedir(), ".codex"), harnessEnv(process.env), model
);
