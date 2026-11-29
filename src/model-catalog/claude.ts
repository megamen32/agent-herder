import { PassThrough } from "node:stream";
import { query } from "@anthropic-ai/claude-agent-sdk";
import { parseClaudeSupportedModels } from "./parsers.js";

/** Keep streaming input open for control requests without sending a user turn. */
export async function discoverClaude(bin?: string, configDir?: string) {
  const input = new PassThrough({ objectMode: true });
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 2450);
  const session = query({ prompt: input, options: {
    abortController: controller, persistSession: false, mcpServers: {}, strictMcpConfig: true,
    ...(bin ? { pathToClaudeCodeExecutable: bin } : {}),
    ...(configDir ? { env: { ...process.env, CLAUDE_CONFIG_DIR: configDir } } : {}),
  } });
  try { return parseClaudeSupportedModels(await session.supportedModels()); }
  finally { clearTimeout(timer); input.end(); session.close(); }
}
