import { describe, expect, it } from "vitest";
import { z } from "zod";
import { laxInt } from "../src/mcp/lax-int.js";

// LLM clients send JSON numbers as strings ("limit": "40"). A strict
// z.number() fails inputSchema validation before the tool handler runs.
describe("laxInt", () => {
  const schema = z.object({ limit: laxInt({ min: 1, max: 200 }).optional().default(20) });

  it("accepts an integer spelled as a string and keeps the real integer", () => {
    expect(schema.parse({ limit: "40" })).toEqual({ limit: 40 });
    expect(schema.parse({ limit: 40 })).toEqual({ limit: 40 });
    expect(schema.parse({ limit: " 40 " })).toEqual({ limit: 40 });
  });

  it("keeps the declared bounds and the default", () => {
    expect(schema.parse({})).toEqual({ limit: 20 });
    expect(schema.safeParse({ limit: "0" }).success).toBe(false);
    expect(schema.safeParse({ limit: "abc" }).success).toBe(false);
    expect(schema.safeParse({ limit: 1.5 }).success).toBe(false);
    expect(schema.safeParse({ limit: "1.5" }).success).toBe(false);
    expect(schema.safeParse({ limit: "201" }).success).toBe(false);
    expect(schema.safeParse({ limit: "" }).success).toBe(false);
    expect(schema.safeParse({ limit: null }).success).toBe(false);
  });

  it("advertises an integer-or-string shape so client validators let it through", () => {
    // The MCP SDK builds tool inputSchema from the schema's input side.
    const json = z.toJSONSchema(schema, { io: "input" }) as { properties: { limit: unknown } };
    expect(json.properties.limit).toMatchObject({
      anyOf: [{ type: "integer", minimum: 1, maximum: 200 }, { type: "string", pattern: "^-?\\d+$" }],
    });
  });
});
