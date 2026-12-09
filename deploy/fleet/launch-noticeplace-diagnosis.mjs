#!/usr/bin/env node
import { readFile, stat } from 'node:fs/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { resolve } from 'node:path';

const fail = message => { console.error(`[noticeplace-diagnosis] ${message}`); process.exit(2); };
const match = fileURLToPath(import.meta.url).match(/^(.*\/releases\/[a-f0-9]{40})\/deploy\/fleet\/launch-noticeplace-diagnosis\.mjs$/u);
if (!match) fail('launcher must run from an immutable SHA release bundle');
const releaseRoot = match[1];
const configPath = process.argv[2] || process.env.NOTICEPLACE_V1_CONFIG;
if (!configPath) fail('pass a protected diagnosis_once config path');
async function protectedText(path) {
  const info = await stat(path);
  if (!info.isFile() || (info.mode & 0o777) !== 0o600 || info.uid !== process.getuid?.()) fail('protected config and environment must be user-owned mode 0600');
  return readFile(path, 'utf8');
}
let config;
try { config = JSON.parse(await protectedText(configPath)); }
catch { fail('protected diagnosis_once config is unavailable'); }
const reference = value => typeof value === 'string' && value.trim() && !/[\r\n\0]/u.test(value);
if (config?.schemaVersion !== 1 || config.executionMode !== 'diagnosis_once'
  || config.noticeplaceBearerEnv !== 'NOTICEPLACE_HEALTH_LAUNCH_TOKEN'
  || config.mcp?.bearerEnv !== 'AGENT_HERDER_HTTP_TOKEN'
  || config.mcp?.endpoint !== 'http://127.0.0.1:18787/mcp'
  || config.mcp?.publicOrigin !== 'https://agent.bezrabotnyi.com'
  || ![config.noticeplaceEnvFile, config.ownerProfileFile, config.policyPath, config.stateDirectory, config.cwd].every(reference)
  || config.instance?.instanceRef !== 'opencode-noticeplace-local' || config.instance.harness !== 'opencode'
  || config.instance.model !== 'minimax-coding-plan/MiniMax-M3.1-Flash'
  || !['start', 'queue'].includes(config.instance.deliveryMode) || config.instance.baseUrl !== 'http://127.0.0.1:4095'
  || config.bind?.host !== '127.0.0.1' || !Number.isInteger(config.bind.port) || config.bind.port < 1 || config.bind.port > 65535) fail('explicit diagnosis_once protected references and native binding are required');
try {
  const lines = (await protectedText(config.noticeplaceEnvFile)).split(/\r?\n/u);
  for (const key of [config.noticeplaceBearerEnv, config.mcp.bearerEnv]) {
    const line = lines.find(row => row.trim().startsWith(`${key}=`));
    const value = process.env[key] || line?.slice(line.indexOf('=') + 1).trim().replace(/^(['"])(.*)\1$/u, '$2');
    if (!value) fail('configured protected credential reference is unavailable');
    process.env[key] = value;
  }
} catch { fail('protected environment is unavailable'); }
let dependencies;
try {
  const module = await import(pathToFileURL(resolve(releaseRoot, 'dist/automation/v1-noticeplace-diagnosis-runtime.js')).href);
  dependencies = await module.createNoticePlaceDiagnosisRuntime(config);
} catch { fail('diagnosis_once runtime bootstrap refused configuration'); }
if (dependencies?.executionMode !== 'diagnosis_once' || dependencies.autopilot || !dependencies.policyStore || !dependencies.attempts || !dependencies.runner || !dependencies.ownerState) fail('diagnosis_once runtime dependencies are incomplete');
const { createV1NoticePlaceServer } = await import(pathToFileURL(resolve(releaseRoot, 'dist/v1-noticeplace-server.js')).href);
const server = createV1NoticePlaceServer(dependencies);
server.on('error', () => fail('HTTP facade failed to bind'));
server.listen(config.bind.port, config.bind.host, () => console.error(`[noticeplace-diagnosis] listening on ${config.bind.host}:${config.bind.port}`));
const shutdown = () => server.close(async () => { await dependencies.close?.(); process.exit(0); });
process.once('SIGTERM', shutdown);
process.once('SIGINT', shutdown);
