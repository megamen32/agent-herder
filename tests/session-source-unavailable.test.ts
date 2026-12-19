import { describe, expect, it } from "vitest";
import { pausesDetailPolling, sessionDetailsErrorText } from "../src/web-ui/session-error-text.js";

// The body production answered for a ChatGPT chat whose tab herder could not read
// (GET /api/sessions/chatgpt/chatgpt%3A%3A6b204666-…/details, 409, audit 19.12).
const productionBody = '{"admissionUnknown":false,"error":"source_unavailable"}';
const apiMessage = (body: string) => (JSON.parse(body) as { error?: string }).error ?? "";

describe("a chat whose source herder cannot read right now", () => {
  it("is explained as an open ChatGPT chat, not as a failure to open", () => {
    const text = sessionDetailsErrorText(apiMessage(productionBody));
    expect(text?.reason).toBe("Источник недоступен: чат открыт в ChatGPT");
    expect(text?.reason).not.toMatch(/Не удалось/);
  });
  it("stops the background refresh until the owner selects the chat again", () => {
    expect(pausesDetailPolling(apiMessage(productionBody))).toBe(true);
    for (const other of [undefined, "", "timeout", "Session not found", "500 Internal Server Error"]) {
      expect(pausesDetailPolling(other)).toBe(false);
    }
  });
});
