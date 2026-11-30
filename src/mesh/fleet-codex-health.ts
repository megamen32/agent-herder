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
  binaryMissing?: boolean;
  providerHost: string | null;
  status: number | null;
  authPresent: boolean | null;
  modelAvailability?: Awaited<ReturnType<typeof observedModel>>;
}

export function decideCodexHealth(o: Observations) {
  const reasons: string[] = [];
  const fixes: string[] = [];
  function failure(reason: string, fix: string) {
    reasons.push(reason);
    fixes.push(fix);
  }
  if (o.binaryMissing) failure("codex_binary_unavailable", "Install Codex CLI for the executor user and check its PATH.");
  if (o.status !== null && o.status >= 500)
    failure("codex_provider_unreachable", "Check the configured provider relay and its upstream.");
  if (o.authPresent === false) failure("codex_auth_env_missing", "Provision the approved node-local credential in the executor environment.");
  const refused = reasons.length > 0;
  if (!o.version && !o.binaryMissing) failure("codex_version_unknown", "Check the executor's Codex version.");
  if (!o.providerHost) failure("codex_provider_unconfigured", "Check the provider profile for the executor user.");
  else if (o.status === null || o.status < 200 || (o.status >= 300 && o.status < 500))
    failure("codex_provider_readiness_unknown", "Verify the provider's unauthenticated readiness endpoint.");
  if (o.authPresent === null) failure("codex_auth_unknown", "Check the credential binding on the executor.");
  return {...o, can_run: refused ? false : reasons.length ? null : true, reasons, fixes};
}

export function healthError(health: ReturnType<typeof decideCodexHealth>) {
  if (health.can_run !== false) return undefined;
  return health.reasons.map((code, i) => {
    const detail = code === "codex_provider_unreachable"
      ? ` ${health.providerHost} (HTTP ${health.status ?? "unavailable"})` : "";
    return `${code} on ${health.node}${detail}. ${health.fixes[i]}`;
  }).join(" ");
}

export async function probeCodexHealth(node: string, binary: string, home: string, env: NodeJS.ProcessEnv, model?: string) {
  let providerId = "";
  let url: URL | undefined;
  let authPresent: boolean | null = null;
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
        if (typeof key === "string" && key) authPresent = Object.hasOwn(env,key) && Boolean(env[key]);
        else if (key === undefined && config.model_provider !== "opencodex") authPresent = true;
        const base = new URL(provider.base_url);
        if (["http:", "https:"].includes(base.protocol) && !base.username && !base.password && !base.search && !base.hash) url = base;
      }
    }
  } catch { /* Parser and URL errors can contain private configuration. */ }
  const versionProbe = promisify(execFile)(binary, ["--version"], {env:harnessEnv(env), timeout:2500, killSignal:"SIGKILL", maxBuffer:4096})
    .then(({stdout}) => ({version: /^codex(?:-cli)?\s+(\d+\.\d+\.\d+(?:[-+][\w.-]+)?)$/i.exec(stdout.trim())?.[1] ?? null, binaryMissing:false}))
    .catch((error: NodeJS.ErrnoException) => ({version:null, binaryMissing:error.code === "ENOENT"}));
  const status = url ? await fetch(new URL(healthPath, url), {
    method:"GET", redirect:"manual", credentials:"omit", signal:AbortSignal.timeout(2500)
  }).then(async response => {
    await response.body?.cancel();
    return response.status;
  }).catch(() => null) : null;
  return decideCodexHealth({...(model && {modelAvailability: await observedModel(home, providerId, model)}),node,...await versionProbe,providerHost:url?.host ?? null,status,authPresent});
}

export type FleetCodexProbe = (model?: string) => Promise<ReturnType<typeof decideCodexHealth>>;
/** Probe failures describe the observer, not the native create outcome. */
export async function readCodexHealth(probe?: FleetCodexProbe, model?: string) {
  try {
    if (probe) return await probe(model);
  } catch { /* Probe exceptions can include private configuration. */ }
  return {node:hostname(), version:null, providerHost:null, status:null, authPresent:null, can_run:null,
    reasons:[probe ? "codex_probe_failed" : "codex_probe_unavailable"], fixes:["Verify readiness using the native executor."]};
}

export class CodexPreflightError extends Error {
  constructor(readonly health: ReturnType<typeof decideCodexHealth>) { super(healthError(health)); }
}

/** Match the ordinary app-server launcher allowlist. Never widen it to satisfy a probe. */
export const localCodexHealth: FleetCodexProbe = (model?: string) => probeCodexHealth(
  hostname(), process.env.CODEX_BIN || "codex", process.env.CODEX_HOME || join(homedir(), ".codex"), harnessEnv(process.env), model
);
