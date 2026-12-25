// The decisions of page.js without a page: the stream in the shapes chat.deepseek.com sent on 25.12, and the state of a chat.
import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";

const context = vm.createContext({ XMLHttpRequest: class { open() {} send() {} }, location: { href: "https://chat.deepseek.com/", pathname: "/", origin: "https://chat.deepseek.com" } });
vm.runInContext(await readFile(new URL("page.js", import.meta.url), "utf8"), context);
const { patch, newTurn, feed, outcome, emptyChat, withHistory, withTurn, snapshotOf } = context.__herderDeepSeek.core;
const plain = value => JSON.parse(JSON.stringify(value));

const STREAM = [
  'event: ready\ndata: {"request_message_id":1,"response_message_id":2,"model_type":"default"}',
  'data: {"v":{"response":{"message_id":2,"parent_id":1,"role":"ASSISTANT","status":"WIP","fragments":[{"id":2,"type":"THINK","content":"Ду"}]}}}',
  'data: {"p":"response/fragments/-1/content","o":"APPEND","v":"маю"}',
  'data: {"v":"."}',
  'data: {"p":"response/fragments","o":"APPEND","v":[{"id":3,"type":"RESPONSE","content":"Пр"}]}',
  'data: {"p":"response/fragments/-1/content","v":"ив"}',
  'data: {"v":"ет"}',
  'data: {"p":"response","o":"BATCH","v":[{"p":"accumulated_token_usage","v":148},{"p":"quasi_status","v":"FINISHED"}]}',
  'event: update_chat_status\ndata: {"mute":null,"quotas":[]}',
  'data: {"p":"response/status","o":"SET","v":"FINISHED"}',
  'event: title\ndata: {"content":"Приветствие"}',
  'event: close\ndata: {"click_behavior":"none","auto_resume":false}',
].map(block => block + "\n\n");
const heard = pieces => pieces.reduce(feed, newTurn({ prompt: "Привет?", parent_message_id: null }));

test("the answer is whole however the stream is cut into pieces", () => {
  for (const pieces of [STREAM, [STREAM.join("")], [...STREAM.join("")], [STREAM.join("").replaceAll("\n", "\r\n")]]) {
    const turn = heard(pieces), chat = snapshotOf(withTurn(emptyChat(), turn, 0), 0);
    assert.equal(turn.closed, true);
    assert.deepEqual(plain(chat), { busy: false, error: null, refused: false, messages: [{ id: "user-1", role: "user", text: "Привет?" }, { id: "assistant-2", role: "assistant", text: "Привет" }] });
  }
});

test("an answer that is not finished runs, also when its stream was cut, but not for ever", () => {
  const chat = withTurn(emptyChat(), heard(STREAM.slice(0, 6)), 1_000);
  assert.equal(snapshotOf(chat, 2_000).busy, true);
  assert.equal(snapshotOf(chat, 200_000).busy, false);
  assert.equal(snapshotOf({ ...chat, open: 1 }, 200_000).busy, true);
  assert.equal(snapshotOf({ ...chat, stopped: true }, 2_000).busy, false);
});

test("a patch reaches the last item, a batch reaches several, a path to nowhere changes nothing", () => {
  for (const [root, path, op, value, expected] of [
    [{ a: [{ t: "x" }, { t: "y" }] }, "a/-1/t", "APPEND", "z", { a: [{ t: "x" }, { t: "yz" }] }],
    [{ a: {} }, "a", "BATCH", [{ p: "b", v: 1 }, { p: "c", v: 2 }], { a: { b: 1, c: 2 } }],
    [{ a: 1 }, "b/c", "SET", 2, { a: 1 }],
    [{}, "", "SET", { b: 1 }, { b: 1 }],
  ]) assert.deepEqual(plain(patch(root, path, op, value)), expected);
});

test("only the site's own no is a refusal; a request nobody answered is not", () => {
  for (const [text, status, expected] of [
    ['{"code":0,"msg":"","data":{"biz_code":5,"biz_msg":"Лимит"}}', 200, { error: "Лимит", refused: true }],
    ['{"code":40003,"msg":"INVALID_TOKEN","data":null}', 200, { error: "INVALID_TOKEN", refused: true }],
    ["", 429, { error: "http 429", refused: true }],
    ["<html>", 502, { error: "http 502", refused: false }],
    ["", 0, { error: "http 0", refused: false }],
  ]) assert.deepEqual(plain(outcome(text, status)), expected);
});

test("a chat shows the branch of its current message, and a late history does not take a turn back", () => {
  const row = (id, parent, role, content) => ({ message_id: id, parent_id: parent, role, status: "FINISHED", fragments: [{ type: role === "USER" ? "REQUEST" : "RESPONSE", content }] });
  const history = { chat_session: { current_message_id: 4 }, chat_messages: [row(1, null, "USER", "а"), row(2, 1, "ASSISTANT", "старый"), row(3, 1, "ASSISTANT", "б"), row(4, 3, "USER", "в")] };
  const chat = withHistory(emptyChat(), history, 0);
  assert.deepEqual(plain(snapshotOf(chat, 0).messages.map(message => message.id)), ["user-1", "assistant-3", "user-4"]);
  const later = { ...chat, messages: { ...chat.messages, 5: row(5, 4, "ASSISTANT", "г") }, current: 5 };
  assert.equal(snapshotOf(withHistory(later, history, 0), 0).messages.at(-1).id, "assistant-5");
});
