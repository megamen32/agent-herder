import { describe, expect, it } from "vitest";
import { createElement } from 'react';
import { sessionAddress, restoreAddress, resolveAddressLink, selectedTurn } from '../src/web-ui/session-sidebar.js';
import { renderToStaticMarkup } from 'react-dom/server';
import { continuationEntries, deliveryHost, hostOutbox, UnaddressedQueue, draftKey, pinnedHost, outboxStatusUrl } from '../src/web-ui/composer-queue.js';
import {
  planContinuation,
  pruneOutbox,
  MessageAdmissionDispatcher,
  cancelOutcomeOfJob,
  appendOutboxEntry,
  beginOutboxAttempt,
  classifyMessageDelivery,
  deliveryConnectionFailure,
  deliveryModeLabel,
  isOutboxUnfinished,
  newInputId,
  outboxStatusLabel,
  readDefaultDeliveryMode,
  readDeliveryModePinned,
  readStoredOutbox,
  reconcileMessageStatus,
  removeOutboxEntry,
  updateOutboxEntry,
  writeDefaultDeliveryMode,
  writeDeliveryModePinned,
  writeStoredOutbox,
  DELIVERY_MODE_PINNED_STORAGE_KEY,
  DELIVERY_MODE_STORAGE_KEY,
  OUTBOX_STORAGE_KEY,
  type OutboxEntry,
} from "../src/web-ui/composer-delivery.js";


class MemoryStorage {
  private map = new Map<string, string>();
  getItem(key: string) { return this.map.get(key) ?? null; }
  setItem(key: string, value: string) { this.map.set(key, value); }
  removeItem(key: string) { this.map.delete(key); }
}

const entry = (overrides: Partial<OutboxEntry> = {}): OutboxEntry => ({
  inputId: "id-1", sessionKey: "codex:s1", text: "задача", mode: "queue", createdAt: Date.now(), status: "sending", ...overrides,
});

describe('host-scoped delivery', () => {
  it('keeps a linked turn only when selecting the same host or confirming an unaddressed link', () => {
    const key='codex:same';
    expect(selectedTurn(sessionAddress(key,'A','turn-A'),key,'B')).toBeUndefined();
    expect(selectedTurn(sessionAddress(key,'A','turn-A'),key,'A')).toBe('turn-A');
    expect(selectedTurn(sessionAddress(key,undefined,'turn-A'),key,'B')).toBe('turn-A');
    expect(selectedTurn(sessionAddress(key,'A','turn-A'),'codex:other','A')).toBeUndefined();
  });
  it('restores a clicked host from a copied link or storage before reading details', () => {
    const key='codex:same', b=sessionAddress(key,'B & C','turn1');
    expect(restoreAddress(b,sessionAddress(key,'A'))).toEqual({key,hostId:'B & C'});
    expect(restoreAddress('',b)).toEqual({key,hostId:'B & C'});
    expect(restoreAddress('',key)).toEqual({key});
    expect(restoreAddress(sessionAddress(key),b)).toEqual({key});
    expect(b).toContain('turn=turn1');
    const addresses=['A','B'].map(hostId=>({hostId,harness:'codex',nativeSessionId:'same'}));
    expect(resolveAddressLink(key,undefined,addresses,'A',true,[]).kind).toBe('ambiguous');
    expect(resolveAddressLink(key,'B',addresses,'A',true,[])).toEqual({kind:'local',key});
  });
  it('expires and caps only delivered or addressed terminal entries', () => {
    const now = 100_000_000, ttl = 86_400_000;
    for (const [status,hostId,age,expected] of [
      ['failed',undefined,ttl+1,1], ['failed','primary',ttl,1], ['failed','primary',ttl+1,0],
      ['delivered',undefined,ttl,1], ['delivered',undefined,ttl+1,0], ['pending','primary',ttl+1,1],
    ] as const) expect(pruneOutbox([entry({status,hostId,createdAt:now-age})],now)).toHaveLength(expected);
    const rows = Array.from({length:51},(_,i)=>entry({status:'failed',inputId:String(i),createdAt:now}));
    expect(pruneOutbox(rows,now)).toEqual(rows);
    const addressed = rows.map(row=>({...row,hostId:'primary'}));
    expect(pruneOutbox(addressed,now)).toEqual(addressed.slice(1));
  });
  it('pins background reads until the selection or owner scope changes', () => {
    const pin = {key:'same',hostId:'first',scope:'owner'};
    expect(pinnedHost(pin,'same','owner','second')).toBe('first');
    expect(pinnedHost(pin,'other','owner','second')).toBe('second');
    expect(pinnedHost(pin,'same','other','second')).toBe('second');
    expect(pinnedHost(undefined,'same','owner','second')).toBe('second');
  });
  it('keeps saved addresses independent of the current selection', () => {
    for (const [saved, selected, expected] of [
      [{hostId:'secondary'}, 'primary', 'secondary'], [{}, 'primary', undefined],
      [undefined, 'primary', 'primary'], [undefined, undefined, 'catalog'],
    ] as const) expect(deliveryHost(saved, selected, 'catalog')).toBe(expected);
    expect(deliveryHost({})).toBeUndefined();
  });

  it('keeps pending and delivered entries on their original host', () => {
    const entries = ['primary', 'secondary', undefined].flatMap(hostId =>
      ['ready','delivered'].map(status => ({hostId,status})));
    expect(hostOutbox(entries,'secondary')).toEqual(entries.slice(2,4));
    expect(hostOutbox(entries,undefined)).toEqual([]);
  });

  it('isolates drafts and cancels only the stopped host', async () => {
    const dispatcher = new MessageAdmissionDispatcher();
    const seen: string[] = [];
    const keys = ['primary','secondary',undefined].map(host=>draftKey('same',host));
    expect(new Set(keys).size).toBe(3);
    const jobs = keys.slice(0,2).map(key=>dispatcher.run(key, async()=>{ seen.push(key); }));
    dispatcher.cancelPending(keys[1]);
    await Promise.all(jobs);
    expect(seen).toEqual([keys[0]]);
  });

  it('blocks duplicate continuation until local reconciliation', () => {
    const text = planContinuation([], 'same', ()=>'new').text;
    const entries = [entry({sessionKey:'same',text,status:'ready',hostId:'primary',inputId:'next'}),
      entry({sessionKey:'same',text,status:'unknown',inputId:'legacy'})];
    const blocked = (rows: OutboxEntry[]) => planContinuation(continuationEntries(rows,'primary'),'same',()=>'new').alreadyPending;
    expect(blocked(entries)).toBe(true);
    expect(blocked(removeOutboxEntry(entries,'legacy'))).toBe(false);
    expect(continuationEntries([entry({hostId:'other'})],'primary')).toEqual([]);
    const html = renderToStaticMarkup(createElement(UnaddressedQueue,{entries,onReviewed:()=>{},onCheck:()=>{}}));
    expect(html).toContain('Проверить доставку');
    expect(html).toContain('Сверено');
  });

  it('recovers unsent text and attachments without dispatch controls', () => {
    const images = [{id:'abc', fileName:'note.png', mimeType:'image/png', bytes:10, url:'/api/session-images/abc'}];
    const entries = [entry({status:'ready',text:'unsent draft',images}),entry({hostId:'other',text:'foreign'})];
    const html = renderToStaticMarkup(createElement(UnaddressedQueue,{entries,onReviewed:()=>{},onCheck:()=>{}}));
    expect(html).toContain('unsent draft');
    expect(html).toContain('note.png');
    expect(html).toContain('Удалить черновик');
    expect(html).not.toMatch(/foreign|Проверить доставку/);
    const failed = entry({status:'failed',images,createdAt:0,text:'rejected draft'});
    const recovered = renderToStaticMarkup(createElement(UnaddressedQueue,{entries:pruneOutbox([failed],Date.now()),onReviewed:()=>{},onCheck:()=>{}}));
    expect(recovered).toContain('rejected draft');
    expect(recovered).toContain('note.png');
  });
});

describe("composer delivery modes and status labels", () => {
  it("labels both delivery modes in plain Russian", () => {
    expect(deliveryModeLabel("steer")).toBe("В текущий ход");
    expect(deliveryModeLabel("queue")).toBe("После ответа");
  });

  it("labels every outbox status without inventing native delivery", () => {
    expect(outboxStatusLabel("sending")).toBe("Отправляется…");
    expect(outboxStatusLabel("accepted")).toBe("Сервер принял");
    expect(outboxStatusLabel("delivered")).toBe("Доставлено");
    expect(outboxStatusLabel("deferred")).toBe("Ожидает окончания ответа");
    expect(outboxStatusLabel("pending")).toBe("Подтверждается доставка");
    expect(outboxStatusLabel("unknown")).toBe("Доставка не подтверждена");
    expect(outboxStatusLabel("failed")).toBe("Не удалось");
  });

  it("gives every submitted message a distinct stable inputId", () => {
    const ids = new Set(Array.from({ length: 50 }, () => newInputId()));
    expect(ids.size).toBe(50);
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      expect(newInputId()).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    }
  });
});

describe("composer delivery response classification", () => {
  it("treats a generic ok as server acceptance, not native delivery", () => {
    const patch = classifyMessageDelivery({ ok: true }, true);
    expect(patch.status).toBe("accepted");
  });

  it("marks confirmed admission or a turn id as delivered", () => {
    expect(classifyMessageDelivery({ ok: true, admitted: true }, true).status).toBe("delivered");
    expect(classifyMessageDelivery({ ok: true, turnId: "turn-9" }, true).status).toBe("delivered");
  });

  it("distinguishes deferred queue delivery and pending confirmation", () => {
    expect(classifyMessageDelivery({ ok: true, delivery: "deferred" }, true).status).toBe("deferred");
    expect(classifyMessageDelivery({ ok: true, pending: true }, true).status).toBe("pending");
  });

  it("keeps admission unknown explicit instead of guessing", () => {
    const patch = classifyMessageDelivery({ ok: true, admissionUnknown: true }, true);
    expect(patch.status).toBe("unknown");
    expect(patch.note).toContain("не отправляйте это сообщение повторно без проверки");
  });

  it("checks admissionUnknown before treating an ambiguous rejection as a plain failure", () => {
    // ok:false + admissionUnknown — неоднозначный приём native-ошибкой не становится безопасным повтором
    expect(classifyMessageDelivery({ ok: false, admissionUnknown: true, error: "native turn error" }, false).status).toBe("unknown");
  });

  it("reconciles background delivery job outcomes instead of waiting forever", () => {
    expect(reconcileMessageStatus({ ok: true, delivery: "deferred", job: { id: "j1", state: "failed", error: "boom" } }, true)).toMatchObject({ status: "failed", error: "boom", nonRetryable: true });
    expect(reconcileMessageStatus({ ok: true, delivery: "deferred", job: { id: "j1", state: "failed" } }, true).error).toBe("Фоновая доставка сообщения не удалась");
    const interrupted = reconcileMessageStatus({ ok: true, delivery: "deferred", job: { id: "j1", state: "interrupted" } }, true);
    expect(interrupted.status).toBe("unknown");
    expect(interrupted.note).toContain("не повторяйте отправку");
    expect(reconcileMessageStatus({ ok: true, delivery: "deferred", job: { id: "j1", state: "interrupted" } }, true).note).toContain("interrupted");
    expect(reconcileMessageStatus({ ok: true, delivery: "deferred", job: { id: "j1", state: "queued" } }, true).status).toBe("deferred");
    // прямое подтверждение доставки не понижается исходом фоновой доставки
    expect(reconcileMessageStatus({ ok: true, admitted: true, job: { id: "j1", state: "failed" } }, true).status).toBe("delivered");
  });

  it("marks server rejections as failures and can make them non-retryable", () => {
    const rejected = classifyMessageDelivery({ error: "mode must be queue or sync" }, false);
    expect(rejected.status).toBe("failed");
    expect(rejected.error).toBe("mode must be queue or sync");
    expect(rejected.nonRetryable).toBeUndefined();
    expect(classifyMessageDelivery({ ok: false, error: "сессия занята", nonRetryable: true }, true).nonRetryable).toBe(true);
    expect(classifyMessageDelivery(undefined, false).error).toBe("Сервер отклонил сообщение");
  });

  it("treats answers without any confirmation as unknown", () => {
    expect(classifyMessageDelivery({}, true).status).toBe("unknown");
    expect(classifyMessageDelivery(null, true).status).toBe("unknown");
  });

  it("never calls a broken connection a safe retry", () => {
    const patch = deliveryConnectionFailure(new TypeError("Failed to fetch"));
    expect(patch.status).toBe("unknown");
    expect(patch.note).toContain("повторная отправка может задублировать задачу");
  });
});

describe("composer outbox entries", () => {
  it("keeps messages in send order and never duplicates an inputId", () => {
    const first = entry({ inputId: "a", text: "первая" });
    const second = entry({ inputId: "b", text: "вторая" });
    let list = appendOutboxEntry([], first);
    list = appendOutboxEntry(list, second);
    expect(list.map((item) => item.text)).toEqual(["первая", "вторая"]);
    const retried = appendOutboxEntry(list, { ...first, status: "sending" });
    expect(retried).toHaveLength(2);
    expect(retried[0]).toMatchObject({ inputId: "a", status: "sending" });
    expect(retried[1].inputId).toBe("b");
  });

  it("patches only the matching entry and keeps the rest untouched", () => {
    const list = [entry({ inputId: "a" }), entry({ inputId: "b", status: "deferred" })];
    const next = updateOutboxEntry(list, "a", classifyMessageDelivery({ ok: true, admitted: true }, true));
    expect(next[0].status).toBe("delivered");
    expect(next[1]).toBe(list[1]);
    expect(updateOutboxEntry(list, "missing", { status: "failed" })).toBe(list);
  });

  it("clears stale notes and errors when the status changes", () => {
    const list = [entry({ inputId: "a", status: "deferred", note: "старая заметка", error: "старая ошибка" })];
    expect(updateOutboxEntry(list, "a", { status: "delivered" }).note).toBeUndefined();
    const kept = updateOutboxEntry(list, "a", { status: "deferred" });
    expect(kept[0].note).toBe("старая заметка");
  });

  it("removes dismissed entries by inputId", () => {
    const list = [entry({ inputId: "a" }), entry({ inputId: "b" })];
    expect(removeOutboxEntry(list, "a").map((item) => item.inputId)).toEqual(["b"]);
  });
});

describe("composer outbox persistence", () => {
  it("keeps a new failure visible when there are more than fifty unfinished tasks", () => {
    const storage = new MemoryStorage();
    const pending = Array.from({ length: 64 }, (_, index) => entry({ inputId: `pending-${index}`, status: "pending" }));
    writeStoredOutbox(storage, [...pending, entry({ inputId: "new-failure", status: "failed" })]);
    expect(readStoredOutbox(storage)).toHaveLength(65);
    expect(readStoredOutbox(storage).at(-1)?.inputId).toBe("new-failure");
  });

  it("reports storage failure so the composer can stop before submitting untracked text", () => {
    const storage = { getItem: () => null, setItem: () => { throw new Error("quota"); }, removeItem: () => {} };
    expect(writeStoredOutbox(storage, [entry()])).toBe(false);
  });
  it("round-trips entries through storage", () => {
    const storage = new MemoryStorage();
    const list = [entry({ inputId: "a", status: "delivered" }), entry({ inputId: "b", status: "deferred" })];
    writeStoredOutbox(storage, list);
    expect(readStoredOutbox(storage).map((item) => [item.inputId, item.status])).toEqual([["a", "delivered"], ["b", "deferred"]]);
  });

  it("revives entries interrupted by reload as pending reconciliation, never as a silent resend", () => {
    const storage = new MemoryStorage();
    writeStoredOutbox(storage, [entry({ inputId: "a", hostId: "selected-host", status: "sending", text: "незавершённая" })]);
    const restored = readStoredOutbox(storage);
    expect(restored).toHaveLength(1);
    expect(restored[0]).toMatchObject({ inputId: "a", hostId: "selected-host", status: "pending", text: "незавершённая" });
    expect(restored[0].note).toContain("уточняю состояние доставки у сервера");
  });

  it("drops malformed rows instead of failing the whole queue", () => {
    const storage = new MemoryStorage();
    storage.setItem(OUTBOX_STORAGE_KEY, JSON.stringify([{ inputId: 5 }, "junk", entry({ inputId: "ok", status: "failed", error: "сеть" })]));
    const restored = readStoredOutbox(storage);
    expect(restored).toHaveLength(1);
    expect(restored[0]).toMatchObject({ inputId: "ok", status: "failed", error: "сеть" });
    storage.setItem(OUTBOX_STORAGE_KEY, "not-json");
    expect(readStoredOutbox(storage)).toEqual([]);
  });

  it("caps the queue at 50 newest entries and prunes terminal rows older than a day", () => {
    const storage = new MemoryStorage();
    const many = Array.from({ length: 60 }, (_, index) => entry({ inputId: `id-${index}`, status: "delivered" }));
    writeStoredOutbox(storage, many);
    const restored = readStoredOutbox(storage);
    expect(restored).toHaveLength(50);
    expect(restored[0].inputId).toBe("id-10");
    const stale = entry({ inputId: "stale", createdAt: Date.now() - 25 * 60 * 60 * 1000, status: "delivered" });
    const fresh = entry({ inputId: "fresh", createdAt: Date.now() - 25 * 60 * 60 * 1000, status: "pending" });
    writeStoredOutbox(storage, [stale, fresh]);
    expect(readStoredOutbox(storage).map((item) => item.inputId)).toEqual(["fresh"]);
  });

  it("never drops unfinished entries when applying the terminal cap", () => {
    const storage = new MemoryStorage();
    const unfinished = Array.from({ length: 60 }, (_, index) => entry({ inputId: `p-${index}`, status: "pending" }));
    writeStoredOutbox(storage, unfinished);
    expect(readStoredOutbox(storage)).toHaveLength(60);
    expect(unfinished.every((item) => isOutboxUnfinished(item))).toBe(true);
    expect(isOutboxUnfinished(entry({ status: "delivered" }))).toBe(false);
    expect(isOutboxUnfinished(entry({ status: "failed" }))).toBe(false);
  });

  it("keeps accepted entries out of terminal pruning until their outcome is known", () => {
    const storage = new MemoryStorage();
    writeStoredOutbox(storage, [entry({ inputId: "acc", createdAt: Date.now() - 25 * 60 * 60 * 1000, status: "accepted" })]);
    expect(readStoredOutbox(storage)).toHaveLength(1);
  });

  it("stores the person's default delivery mode and its pinned flag in localStorage keys", () => {
    const storage = new MemoryStorage();
    expect(readDefaultDeliveryMode(storage)).toBe("queue");
    writeDefaultDeliveryMode(storage, "steer");
    expect(storage.getItem(DELIVERY_MODE_STORAGE_KEY)).toBe("steer");
    expect(readDefaultDeliveryMode(storage)).toBe("steer");
    expect(readDeliveryModePinned(storage)).toBe(false);
    writeDeliveryModePinned(storage, true);
    expect(storage.getItem(DELIVERY_MODE_PINNED_STORAGE_KEY)).toBe("1");
    expect(readDeliveryModePinned(storage)).toBe(true);
    writeDeliveryModePinned(storage, false);
    expect(storage.getItem(DELIVERY_MODE_PINNED_STORAGE_KEY)).toBeNull();
  });
});

describe("composer admission order", () => {
  it("preserves an unattempted queued message across reload while the first POST is delayed", async () => {
    const storage = new MemoryStorage();
    const dispatcher = new MessageAdmissionDispatcher();
    let entries = [entry({ inputId: "first", status: "ready" }), entry({ inputId: "second", status: "ready" })];
    writeStoredOutbox(storage, entries);
    let finish!: () => void;
    const first = dispatcher.run("session", async () => {
      entries = beginOutboxAttempt(storage, entries, "first")!;
      await new Promise<void>(resolve => { finish = resolve; });
    });
    const second = dispatcher.run("session", async () => { entries = beginOutboxAttempt(storage, entries, "second")!; });
    await new Promise(resolve => setTimeout(resolve, 0));
    const restored = readStoredOutbox(storage);
    expect(restored.map(item => [item.inputId, item.status])).toEqual([["first", "pending"], ["second", "ready"]]);
    expect(beginOutboxAttempt(storage, restored, "second")?.find(item => item.inputId === "second")?.status).toBe("sending");
    finish(); await Promise.all([first, second]);
  });

  it("cancels only unattempted submissions on stop without later POST or cancelling another chat", async () => {
    const dispatcher = new MessageAdmissionDispatcher();
    const called: string[] = [];
    let finish!: () => void;
    const first = dispatcher.run("session", async () => { called.push("first"); await new Promise<void>(resolve => { finish = resolve; }); }, { inputId: "first" });
    let cancelled = 0;
    const second = dispatcher.run("session", async () => { called.push("second"); }, { inputId: "second", onCancelled: () => { cancelled++; } });
    await dispatcher.run("other", async () => { called.push("other"); });
    dispatcher.cancelPending("session");
    expect(cancelled).toBe(1);
    expect(dispatcher.hasPending("second")).toBe(false);
    expect(dispatcher.hasPending("first")).toBe(true);
    finish(); await Promise.all([first, second]);
    expect(called).toEqual(["first", "other"]);
    await dispatcher.run("session", async () => { called.push("explicit new intent"); }, { inputId: "second" });
    expect(called).toContain("explicit new intent");
  });

  it("does not cross the persisted attempt boundary when storage is full", () => {
    const storage = { getItem: () => null, removeItem: () => {}, setItem: () => { throw new Error("quota"); } };
    const entries = [entry({ inputId: "unsent", status: "ready" })];
    expect(beginOutboxAttempt(storage, entries, "unsent")).toBeNull();
    expect(entries[0].status).toBe("ready");
  });

  it("keeps later submissions behind the first admission but leaves another session independent", async () => {
    const dispatcher = new MessageAdmissionDispatcher();
    const called: string[] = [];
    let admit!: () => void;
    const first = dispatcher.run("one", () => { called.push("first"); return new Promise<void>(resolve => { admit = resolve; }); });
    const second = dispatcher.run("one", async () => { called.push("second"); });
    await dispatcher.run("other", async () => { called.push("independent"); });
    expect(called).toEqual(["first", "independent"]);
    admit(); await Promise.all([first, second]);
    expect(called).toEqual(["first", "independent", "second"]);
  });
});

// Fast unit, expected <1s/max5s: a reload must retain the exact uploaded image.
it("keeps image references with a queued message across browser reload", () => {
  const storage = new MemoryStorage();
  const id = "a".repeat(64), images = [{ id, fileName: "figure.png", mimeType: "image/png", bytes: 100, url: `/api/session-images/${id}` }];
  writeStoredOutbox(storage, [entry({ status: "deferred", images })]);
  expect(readStoredOutbox(storage)[0].images).toEqual(images);
});

// Fast unit expected<1s/max5s: prevent duplicate native input during queue cancellation.
it("converts a cancelled queue only with a verified pre-dispatch receipt", () => {
 expect(cancelOutcomeOfJob({ state: "cancelled", result: { notSubmitted: true } })).toBe("cancelled");
 expect(cancelOutcomeOfJob({ state: "cancelled", result: { admitted: true } })).toBe("delivered");
 expect(cancelOutcomeOfJob({ state: "cancelled", result: { admissionUnknown: true } })).toBe("failed");
 expect(cancelOutcomeOfJob({ state: "cancelled" })).toBe("failed");
});


it("preserves the exact session, input and optional original host in outbox status reads", () => {
  expect(outboxStatusUrl("chatgpt:chatgpt::a/b", "input ?", "host&x")).toBe("/api/sessions/chatgpt/chatgpt%3A%3Aa%2Fb/message-status?inputId=input%20%3F&hostId=host%26x");
  expect(outboxStatusUrl("codex:a", "input", undefined)).toBe("/api/sessions/codex/a/message-status?inputId=input");
  expect(outboxStatusUrl("codex:a", "input", "")).toBe("/api/sessions/codex/a/message-status?inputId=input");
});
