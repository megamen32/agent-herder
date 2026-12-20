// Unit tests of the fake Dot's pure room state (no I/O): node --test tests/native/fixture_dots.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { DOT_OWNER, DOT_ROOM, DOT_TBO, dotReply, said } from "./fixture_dots.mjs";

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
