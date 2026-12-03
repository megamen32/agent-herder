import type { McpServer } from "@modelcontextprotocol/server";
import { z } from "zod";
import type { ResumeAfterBackend } from "../resume-after.js";
import { structuredResult } from "./results.js";
import { callerSessionFromMcpContext } from "./caller-session.js";

export function registerWaitTool(server: McpServer, service?: ResumeAfterBackend): void {
  server.registerTool("wait", {
    description: "Register the wait, then end your turn; do not poll — herder will wake you. Supports timer, session turn completion, process completion, file, URL, workflow run, and webhook events.",
    inputSchema: z.object({ kind: z.enum(["timer", "session", "process", "file", "url", "workflow", "webhook"]), delayMs: z.number().int().positive().optional(), session: z.object({ harness: z.string(), sessionId: z.string() }).optional(), process: z.object({ pid: z.number().int().positive().optional(), command: z.string().optional() }).optional(), path: z.string().optional(), url: z.string().url().optional(), runId: z.string().optional(), source: z.string().optional(), event: z.string().optional(), message: z.string().min(1).optional() }),
  }, async (input, context) => {
    if (!service) throw new Error("wait service is unavailable");
    const owner = callerSessionFromMcpContext(context); if (!owner) throw new Error("wait requires native caller identity");
    if (input.kind === "timer") { const wait = await service.register({ owner, trigger: { kind: "delay", delayMs: input.delayMs ?? 60_000 }, message: input.message ?? "Workflow wait is ready" }); return structuredResult({ wait }); }
    if (input.kind === "session" && input.session) { const wait = await service.register({ owner, dependencies: [input.session], message: input.message ?? "The requested session turn completed" }); return structuredResult({ wait }); }
    throw new Error(`wait kind '${input.kind}' requires its native automation adapter`);
  });
}
