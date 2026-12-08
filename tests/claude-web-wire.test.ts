import { expect, test } from "vitest";
import { DeliverSchema } from "../src/mcp-tools/definitions.js";

test("named Codex delivery preserves the Claude Web parent address", () => {
  const sender = {hostId:"claude-web",harness:"claude",nativeSessionId:"session_01fake"};
  expect(DeliverSchema.parse({harness:"codex",name:"hx_cb_test",cwd:"/tmp",message:"done",sender}))
    .toMatchObject({sender});
});

test("canonical transport passes exact Claude Web enrollment to the Rust owner", async () => {
  const { FleetGptAdminTransport } = await import("../src/mesh/fleet-gptadmin-transport.js");
  const target = "mcp:shell:fixture:AgentHerder";
  const calls: string[] = [];
  const sender = {hostId:"claude-web",harness:"claude",nativeSessionId:"session_01fake"};
  const transport = new FleetGptAdminTransport({
    endpoint:"http://127.0.0.1/mcp", headersProvider:() => ({}), nativeHerderAuthority: target,
    fetch: async (_url, options) => {
      const request = JSON.parse(String(options?.body));
      if (request.method === "notifications/initialized") return new Response(null, {status:204});
      if (request.method === "tools/call") calls.push(request.params.arguments.code);
      return Response.json({jsonrpc:"2.0",id:request.id,result:{cloud_completion_enrolled:true}});
    },
  });
  const register = {instance_ref:"codex-local",native_session_id:"thread",request_key:"key",
    cloud_completion:{sender,turn_id:"turn",name:"hx_cb_test"}};
  await transport.call(target,"session_register",register);
  expect(calls).toHaveLength(1);
  expect(calls[0]).toContain('"cloud_completion"');
  await expect(transport.call(target,"session_register",{...register,
    cloud_completion:{...register.cloud_completion,sender:{...sender,hostId:"another-host"}}}))
    .rejects.toThrow("native_herder_call_not_allowed");
});
