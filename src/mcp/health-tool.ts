import type { McpServer } from "@modelcontextprotocol/server";
import { hostname, uptime } from "node:os";
import { z } from "zod";

const healthUnavailable = (code: string, message: string) => ({
  ok: false,
  state: "unavailable" as const,
  error: { code, message },
});

/** A local, allocation-light liveness read for MCP clients and supervisors. */
export function registerHealthTool(server: McpServer): void {
  server.registerTool("health", {
    description: "Cheap local liveness check. Returns a structured unavailable error when the local health observation cannot be produced.",
    annotations: { readOnlyHint: true },
    inputSchema: z.object({}).strict(),
    outputSchema: z.object({
      ok: z.boolean(),
      state: z.enum(["healthy", "unavailable"]),
      hostId: z.string().optional(),
      uptimeSeconds: z.number().optional(),
      error: z.object({ code: z.string(), message: z.string() }).optional(),
    }),
  }, async () => {
    try {
      const hostId = hostname();
      const uptimeSeconds = uptime();
      if (!hostId || !Number.isFinite(uptimeSeconds)) {
        const unavailable = healthUnavailable("local_health_observation_unavailable", "Local process health could not be observed.");
        return { content: [{ type: "text" as const, text: JSON.stringify(unavailable) }], structuredContent: unavailable };
      }
      const healthy = { ok: true, state: "healthy" as const, hostId, uptimeSeconds };
      return { content: [{ type: "text" as const, text: JSON.stringify(healthy) }], structuredContent: healthy };
    } catch (error) {
      const unavailable = healthUnavailable("local_health_observation_unavailable", error instanceof Error ? error.message : "Local process health could not be observed.");
      return { content: [{ type: "text" as const, text: JSON.stringify(unavailable) }], structuredContent: unavailable };
    }
  });
}
