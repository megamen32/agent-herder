// Unit tests of the fake Dot's pure room state and of the page operation on a stub page: node --test tests/native/fixture_dots.test.mjs
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { DOT_OWNER, DOT_ROOM, DOT_TASK, DOT_TBO, DOT_TOPIC, dotReply, said } from "./fixture_dots.mjs";

test("the Dot id has the pro100 shape: 64 hex, a tilde, 32 hex", () => {
  assert.match(DOT_TBO, /^[0-9a-f]{64}~[0-9a-f]{32}$/);
  assert.match(DOT_ROOM, /^[0-9a-f]{32}$/);
});

test("saying something adds the person's message and the Dot's reply, oldest first", () => {
  const once = said([], "hi", Date.UTC(2026, 11, 20));
  assert.deepEqual(once.map(m => [m.account_user_id === DOT_OWNER, m.content.text]), [[true, "hi"], [false, dotReply("hi")]]);
  assert.ok(once.every(m => m.role === "user" && m.deleted_at === null && m.created_at === "2026-12-20T00:00:00.000Z"));
  const twice = said(once, "again", Date.UTC(2026, 11, 20, 1));
  assert.equal(new Set(twice.map(m => m.id)).size, 4);
  assert.deepEqual(twice.slice(0, 2), once);
});

test("a list the site refused the page is a refusal, not an empty list", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
  const load = () => window.fetch("/backend-api/tbo/" + DOT_TBO + "/activity/topics?limit=25");
  let open = false;
  const summary = {
    getAttribute: name => (name === "aria-label" ? "Summary" : String(open)), hasAttribute: () => true,
    click() { open = !open; if (open) load(); },
  };
  const page = answer => {
    globalThis.window = { fetch: async () => answer };
    globalThis.location = { pathname: "/dots/" + DOT_TBO, href: "https://chatgpt.com/dots/" + DOT_TBO, search: "", hash: "" };
    globalThis.document = { querySelectorAll: selector => (selector === "button[aria-label]" ? [summary] : []) };
    const fail = reason => { throw new Error(reason); };
    return operation({ op: "dotTasks", tbo: DOT_TBO, scope: "s", topic: null }, { fail, visible: () => true });
  };
  const refusal = status => new Response("{}", { status, headers: { "Retry-After": "7" } });
  for (const status of [429, 500]) {
    await assert.rejects(page(refusal(status)), error => error.message === "provider" && error.status === status && error.retryAfter === "7");
  }
  assert.deepEqual((await page(Response.json({ data: [DOT_TASK] }))).tasks.map(task => task.id), [DOT_TOPIC]);
  assert.equal(open, false, "the panel is closed again");
});
