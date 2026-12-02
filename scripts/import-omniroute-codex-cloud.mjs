#!/usr/bin/env node
// Use OmniRoute's authenticated export so its encryption and refresh logic remain authoritative.
import { randomUUID } from "node:crypto";
import { link, lstat, mkdir, open, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

const defaultPrefix = "4a39b951";
const origin = "http://127.0.0.1:20128";
const failure = (message) => { throw new Error(message); };

async function management(path, method = "GET") {
  const credential = process.env.OMNIROUTE_API_KEY;
  if (!credential) failure("OMNIROUTE_API_KEY is missing");
  const response = await fetch(origin + path, {
    method,
    headers: { authorization: `Bearer ${credential}` },
    redirect: "error",
    signal: AbortSignal.timeout(30_000),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    const code = /^[a-z_]{1,60}$/.test(body?.code ?? "") ? ` (${body.code})` : "";
    failure(`OmniRoute ${method} ${method === "GET" ? "provider inventory" : "Codex auth export"} returned HTTP ${response.status}${code}`);
  }
  return response.json();
}

async function readOptional(path, absent) {
  try {
    return JSON.parse(await readFile(path, "utf8"));
  } catch (error) {
    if (error.code === "ENOENT") return absent;
    throw error;
  }
}

async function importAccounts(prefix) {
  const localDefault = await readOptional(join(homedir(), ".codex", "auth.json"), null);
  const localId = localDefault?.tokens?.account_id;
  const { connections } = await management("/api/providers");
  const candidates = connections.filter((row) => {
    const id = row.providerSpecificData?.workspaceId;
    return row.provider === "codex" && row.authType === "oauth" && (prefix || row.isActive)
      && typeof id === "string" && /^[0-9a-f]{8}-/.test(id)
      && !id.startsWith(defaultPrefix) && id !== localId && (!prefix || id.startsWith(prefix));
  });
  if (prefix && candidates.length !== 1) failure(`Expected one OmniRoute OAuth account matching ${prefix}`);

  const config = join(process.env.XDG_CONFIG_HOME || join(homedir(), ".config"), "agent-herder");
  const registry = join(config, "codex-cloud-accounts.json");
  await mkdir(config, { recursive: true, mode: 0o700 });
  const lock = await open(registry + ".lock", "wx", 0o600);
  try {
    const accounts = await readOptional(registry, []);
    if (!Array.isArray(accounts)) failure("Invalid Codex Cloud account registry");
    const imported = [];
    for (const row of candidates) {
      const expected = row.providerSpecificData.workspaceId;
      const name = expected.slice(0, 8);
      const codexHome = join(homedir(), `.codex-cloud-${name}`);
      const auth = join(codexHome, "auth.json");
      const current = await readOptional(auth, null);
      const prior = accounts.find((account) => account.name === name);
      if (prior && prior.codexHome !== codexHome) failure(`Account registry conflict for ${name}`);
      if (current && current.tokens?.account_id !== expected) failure(`Codex CLI profile conflict for ${name}`);
      await mkdir(codexHome, { recursive: true, mode: 0o700 });
      const folder = await lstat(codexHome);
      if (!folder.isDirectory() || (folder.mode & 0o777) !== 0o700) failure(`Expected mode 0700 on the profile for ${name}`);
      if (current) {
        const file = await lstat(auth);
        if (!file.isFile() || (file.mode & 0o777) !== 0o600) failure(`Expected mode 0600 on auth.json for ${name}`);
      } else {
        const payload = await management(`/api/providers/${encodeURIComponent(row.id)}/codex-auth/export`, "POST");
        if (payload.auth_mode !== "chatgpt" || payload.tokens?.account_id !== expected
            || !["id_token", "access_token", "refresh_token"].every((key) => typeof payload.tokens[key] === "string" && payload.tokens[key])) {
          failure(`OmniRoute returned an incomplete or mismatched Codex auth export for ${name}`);
        }
        const temporaryAuth = `${auth}.${randomUUID()}.tmp`;
        try {
          await writeFile(temporaryAuth, JSON.stringify(payload) + "\n", { mode: 0o600, flag: "wx" });
          await link(temporaryAuth, auth);
        } finally {
          await rm(temporaryAuth, { force: true });
        }
      }
      if (!prior) accounts.push({ name, codexHome });
      imported.push(name);
    }
    const temporary = `${registry}.${randomUUID()}.tmp`;
    try {
      await writeFile(temporary, JSON.stringify(accounts, null, 2) + "\n", { mode: 0o600, flag: "wx" });
      await rename(temporary, registry);
    } finally {
      await rm(temporary, { force: true });
    }
    for (const name of imported) console.log(`Registered ${name}`);
  } finally {
    await lock.close();
    await rm(registry + ".lock");
  }
}

try {
  const [prefix, extra] = process.argv.slice(2);
  if (extra || (prefix && !/^[0-9a-f]{8}$/.test(prefix))) failure("Pass one eight-character account ID prefix or omit it to import active accounts.");
  await importAccounts(prefix);
} catch (error) {
  // Native errors and remote response bodies may include sensitive values.
  const text = error.constructor === Error && !error.code && /^(OmniRoute |OMNIROUTE_API_KEY |Expected |Invalid |Account registry |Codex CLI |Pass )/.test(error.message)
    ? error.message : "Codex Cloud import failed during local I/O or the OmniRoute request";
  console.error(text);
  process.exitCode = 1;
}
