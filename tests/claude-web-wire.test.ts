import { expect, test } from "vitest";
import { DeliverSchema } from "../src/mcp-tools/definitions.js";

test("named Codex delivery preserves the Claude Web parent address", () => {
  const sender = {hostId:"claude-web",harness:"claude",nativeSessionId:"session_01fake"};
  expect(DeliverSchema.parse({harness:"codex",name:"hx_cb_test",cwd:"/tmp",message:"done",sender}))
    .toMatchObject({sender});
});
