import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import {
  chipFields, filterEvents, formatLogTime, inferLevel, levelClass, lineToRow, logFacets, mergeEvents, messageTemplate,
  normalizeComponent, parseKeyValues, parseMessage, splitOutcome, readLogWindow, responseRows, sessionRefs, summarizePatterns, tailWindow, toEvent,
  LogsConsole, type LogFilter, type LogLevel, type LogRow,
  humanLogText, stoppedToday, warningSummary,
} from "../src/web-ui/logs-console.js";

const base: LogRow = { time: "2026-12-15T22:35:00+00:00", last_time: "2026-12-15T22:35:00+00:00", level: "info", priority: 6, pid: 7, target: "herder-http", unit: "agent-herder.service", message: "", count: 1 };
const row = (message: string, extra: Partial<LogRow> = {}): LogRow => ({ ...base, message, ...extra });
const filter = (patch: Partial<LogFilter> = {}): LogFilter => ({ levels: new Set<LogLevel>(["error", "warn", "info", "debug"]), component: "", session: "", template: "", text: "", muted: new Set(), ...patch });

describe("parseMessage", () => {
  it("splits a labelled message into component, text and key=value fields", () => {
    expect(parseMessage("stall watchdog: scope_unavailable")).toEqual({ component: "stall watchdog", text: "scope_unavailable", fields: [] });
    expect(parseMessage("parent callback scan: children=527 thread_reads=2 elapsed_ms=377")).toEqual({
      component: "parent callback scan", text: "", fields: [["children", "527"], ["thread_reads", "2"], ["elapsed_ms", "377"]],
    });
    expect(parseMessage("herder: browser chat tab memory 3 unreadable: boom").component).toBe("browser chat tab memory 3 unreadable");
  });
  it("moves a trailing outcome word from the label into the text", () => {
    expect(splitOutcome("wait rule reconciliation failed")).toEqual({ component: "wait rule reconciliation", outcome: "failed" });
    expect(splitOutcome("parent callback failure notification could not be queued").outcome).toBe("could not be queued");
    expect(splitOutcome("failed")).toEqual({ component: "failed", outcome: "" });
    expect(parseMessage("wait rule reconciliation failed: rule_ref=x reason=y")).toEqual({ component: "wait rule reconciliation", text: "failed", fields: [["rule_ref", "x"], ["reason", "y"]] });
    expect(parseMessage("parent completion callback unconfirmed: parent_stopped").text).toBe("unconfirmed: parent_stopped");
  });
  it("reads a prefix followed by a JSON object and names the component without the binary prefix", () => {
    const parsed = parseMessage('herder-http auth_trace {"mode":"oauth","reason":"auth_accepted","route":"/mcp","status":200}');
    expect(parsed.component).toBe("auth trace");
    expect(parsed.text).toBe("auth_accepted");
    expect(parsed.fields).toContainEqual(["status", "200"]);
    const admission = parseMessage('herder_owner_admission {"event":"start","method":"session_last_assistant","owner":"chatgpt-maha","request":33}');
    expect(admission.component).toBe("owner admission");
    expect(admission.text).toBe("start · session_last_assistant");
  });
  it("reads bare JSON log lines with msg and level", () => {
    const parsed = parseMessage('{"time":"t","level":"WARN","msg":"host session disconnected","component":"connector"}');
    expect(parsed).toMatchObject({ component: "connector", text: "host session disconnected" });
    expect(parsed.fields.map(([key]) => key)).toEqual(["time", "level", "msg"]);
  });
  it("keeps plain text and treats warning: as text, not a component", () => {
    expect(parseMessage("plain words")).toEqual({ component: "", text: "plain words", fields: [] });
    expect(parseMessage("warning: could not persist").component).toBe("");
    expect(parseMessage("{broken").text).toBe("{broken");
  });
  it("drops a leading level word from the component", () => {
    expect(parseMessage("WARN stall watchdog: session=abc snapshot=skipped")).toMatchObject({
      component: "stall watchdog",
      fields: [["session", "abc"], ["snapshot", "skipped"]],
    });
    expect(normalizeComponent("info stall watchdog")).toBe("stall watchdog");
    expect(normalizeComponent("warn")).toBe("warn");
  });
  it("strips a trailing separator from unquoted values", () => {
    expect(parseKeyValues("owner=x stage=target; n=1,").fields).toEqual([["owner", "x"], ["stage", "target"], ["n", "1"]]);
    expect(parseKeyValues("path=a;b").fields).toEqual([["path", "a;b"]]);
  });
  it("unquotes quoted values", () => {
    expect(parseKeyValues('a="x y" b=\\q')).toEqual({ text: "", fields: [["a", "x y"], ["b", "\\q"]] });
  });
});

describe("inferLevel", () => {
  const level = (message: string, extra: Partial<LogRow> = {}) => {
    const r = row(message, extra);
    return inferLevel(r, parseMessage(message), message);
  };
  it("infers levels for stderr lines that the journal marks INFO", () => {
    expect(level("stall watchdog: scope_unavailable")).toBe("info");
    expect(level("wait rule reconciliation failed: rule_ref=x reason=scope_unavailable")).toBe("warn");
    expect(level("parent completion callback unconfirmed: parent_stopped")).toBe("warn");
    expect(level("warning: could not persist ChatGPT cooldown")).toBe("warn");
    expect(level("thread 'main' panicked at src/x.rs")).toBe("error");
    expect(level('auth_trace {"reason":"host_or_origin_rejected","status":403}')).toBe("warn");
    expect(level('auth_trace {"reason":"x","status":502}')).toBe("error");
    expect(level('{"level":"debug","msg":"failed"}')).toBe("debug");
  });
  it("keeps an explicit journal priority", () => {
    expect(level("anything failed", { priority: 3, level: "error" })).toBe("error");
    expect(level("fine", { priority: 7, level: "debug" })).toBe("debug");
  });
});

describe("sessions and templates", () => {
  it("collects session references from fields and text", () => {
    const message = 'owner_admission {"owner":"chatgpt-maha","session_id":"ses_ABCDEF12"} for session:3e40416c1ce7aadff0043cf672b9d7a6';
    expect(sessionRefs(parseMessage(message), message)).toEqual(["chatgpt-maha", "ses_ABCDEF12", "session:3e40416c1ce7aadff0043cf672b9d7a6"]);
  });
  it("groups messages that differ only in numbers and ids", () => {
    const a = parseMessage("parent callback scan: children=527 thread_reads=2 elapsed_ms=377");
    const b = parseMessage("parent callback scan: children=530 thread_reads=0 elapsed_ms=12");
    expect(messageTemplate(a)).toBe(messageTemplate(b));
    expect(messageTemplate(parseMessage("x: done 12 deadbeefcafe"))).toBe("x|done # #");
    expect(messageTemplate(parseMessage('t {"reason":"a","status":200}'))).not.toBe(messageTemplate(parseMessage('t {"reason":"b","status":200}')));
  });
});

describe("events", () => {
  it("builds events with stable ids, counts and a default component", () => {
    const event = toEvent(row("just text", { cursor: "s=1", count: 0 }), 4);
    expect(event).toMatchObject({ id: "s=1", component: "herder", count: 1, level: "info", raw: "just text" });
    expect(toEvent(row("x"), 2).id).toBe(`${base.time}#2#1`);
  });
  it("keeps the source component in the template and in poll merging", () => {
    const a = toEvent(row("worker started", { target: "alpha" }), 0);
    const b = toEvent(row("worker started", { target: "beta" }), 1);
    expect([a.component, b.component]).toEqual(["alpha", "beta"]);
    expect(a.template).not.toBe(b.template);
    expect(mergeEvents([a], [b], 10)).toHaveLength(2);
  });
  it("accepts structured rows, legacy lines and nothing", () => {
    expect(responseRows({ rows: [], lines: ["x"] })).toEqual([]);
    expect(responseRows({})).toEqual([]);
    expect(lineToRow("2026-12-13T12:00:00+00:00 WARN agent-herder.service svc oops")).toMatchObject({ level: "warn", message: "svc oops", priority: 0 });
    expect(lineToRow("free text")).toMatchObject({ level: "info", message: "free text", priority: 6 });
  });
  it("merges a polled repeat into the last event and caps memory", () => {
    const first = toEvent(row("a"), 0);
    const merged = mergeEvents([first], [toEvent(row("a", { count: 2, last_time: "later", cursor: "c" }), 0), toEvent(row("b"), 1)], 10);
    expect(merged.map((e) => [e.raw, e.count, e.id])).toEqual([["a", 3, "c"], ["b", 1, `${base.time}#1#1`]]);
    expect(merged[0].lastTime).toBe("later");
    expect(mergeEvents([first], [], 10)).toEqual([first]);
    expect(mergeEvents([], ["x", "y", "z"].map((m, i) => toEvent(row(m), i)), 2).map((e) => e.raw)).toEqual(["y", "z"]);
  });
});

describe("filters, facets and summary", () => {
  const events = [
    toEvent(row("stall watchdog: scope_unavailable"), 0),
    toEvent(row("stall watchdog: scope_unavailable", { count: 3 }), 1),
    toEvent(row("wait rule reconciliation failed: reason=x owner=chatgpt-maha"), 2),
    toEvent(row("Request failed", { priority: 3, level: "error" }), 3),
  ];
  it("filters by level, component, session, text, template and muted patterns", () => {
    expect(filterEvents(events, filter({ levels: new Set<LogLevel>(["warn"]) })).map((e) => e.component)).toEqual(["wait rule reconciliation"]);
    expect(filterEvents(events, filter({ component: "stall watchdog" }))).toHaveLength(2);
    expect(filterEvents(events, filter({ session: "chatgpt-maha" }))).toHaveLength(1);
    expect(filterEvents(events, filter({ text: " REQUEST " }))).toHaveLength(1);
    expect(filterEvents(events, filter({ text: "stall" }))).toHaveLength(2);
    const muted = new Set([events[0].template]);
    expect(filterEvents(events, filter({ muted }))).toHaveLength(2);
    expect(filterEvents(events, filter({ muted, template: events[0].template }))).toHaveLength(2);
  });
  it("counts each facet with the other filters applied", () => {
    const facets = logFacets(events, filter({ levels: new Set<LogLevel>(["info"]), component: "stall watchdog" }));
    expect(facets.levels).toEqual({ error: 0, warn: 0, info: 4, debug: 0 });
    expect(facets.components).toEqual([{ value: "stall watchdog", count: 4 }]);
    expect(logFacets(events, filter()).sessions).toEqual([{ value: "chatgpt-maha", count: 1 }]);
  });
  it("summarises repeats noisiest first with the worst level", () => {
    const summary = summarizePatterns(events, new Set([events[0].template]));
    expect(summary[0]).toMatchObject({ component: "stall watchdog", count: 4, muted: true, sample: "scope_unavailable" });
    expect(summary).toHaveLength(3);
  });
  it("shows inline only fields that the text does not already say", () => {
    const event = toEvent(row(`owner_admission {"event":"end","reason":"error","owner":"chatgpt-maha","request_id":"r","note":"${"x".repeat(60)}"}`), 0);
    expect(chipFields(event)).toEqual([["owner", "chatgpt-maha"], ["note", `${"x".repeat(47)}…`]]);
    expect(chipFields(event, 1)).toHaveLength(1);
  });
  it("windows the tail of a long list", () => {
    expect(tailWindow([1, 2, 3, 4], 2)).toEqual({ visible: [3, 4], hidden: 2 });
    expect(tailWindow([1], 5)).toEqual({ visible: [1], hidden: 0 });
  });
  it("summarizes warning volume and the most common warning in plain Russian", () => {
    expect(warningSummary(events)).toBe("1 предупреждение");
    expect(warningSummary([])).toBe("");
  });
  it("makes common event names readable without exposing their field payload", () => {
    expect(humanLogText("end · session_messages · error")).toBe("сообщения чатов");
    expect(humanLogText("session_status · completed")).toBe("статус чата · завершено");
  });
});

describe("formatting", () => {
  it("shows wall-clock time in the given zone and keeps unparsable values", () => {
    expect(formatLogTime("2026-12-13T12:34:56Z", "UTC")).toBe("12:34:56");
    expect(formatLogTime("2026-12-13T12:34:56Z", "Europe/Moscow")).toBe("15:34:56");
    expect(formatLogTime("not a time 03:04:05")).toBe("03:04:05");
    expect(formatLogTime("")).toBe("—");
  });
  it("maps only known levels to CSS classes", () => {
    for (const level of ["error", "warn", "info", "debug"]) expect(levelClass(level)).toBe(`log-level log-level-${level}`);
    expect(levelClass("other")).toBe("log-level");
  });
});

describe("readLogWindow", () => {
  const window = { at: "now", truncated: false, cursor: "s=fresh", rows: [] };
  const failed = () => Response.json({ error: "journal_unavailable" }, { status: 503 });

  it("recovers a rejected cursor with one replacement window and resumes from its cursor", async () => {
    const seen: string[] = [];
    const read = async (p: URLSearchParams) => {
      seen.push(p.toString());
      return p.get("after") === "s=old" ? failed() : Response.json(window);
    };
    const reset = await readLogWindow(read, 1000, "15 min ago", "s=old");
    expect(reset).toEqual({ data: window, incremental: false });
    expect((await readLogWindow(read, 1000, "15 min ago", reset.data.cursor!)).incremental).toBe(true);
    expect(seen).toEqual([
      "lines=1000&level=debug&after=s%3Dold",
      "lines=1000&level=debug&since=15+min+ago",
      "lines=1000&level=debug&after=s%3Dfresh",
    ]);
  });

  it("tries the full window only once if journald stays unavailable", async () => {
    let calls = 0;
    await expect(readLogWindow(async () => { calls++; return failed(); }, 500, "", "s=old")).rejects.toThrow("journal_unavailable");
    expect(calls).toBe(2);
  });

  it("does not recover on authentication errors or obsolete requests", async () => {
    for (const [response, current] of [[Response.json({}, { status: 401 }), true], [failed(), false]] as const) {
      let calls = 0;
      await expect(readLogWindow(async () => { calls++; return response; }, 500, "", "s=old", () => current)).rejects.toThrow();
      expect(calls).toBe(1);
    }
  });
});

it("says what stopped within a day, one row per process and reason, the latest first", () => {
  const now = 1_800_000_000_000, hour = 3_600_000;
  const run = (id: string, workflow: string, ago: number, state = "failed", error = "timed out") => ({ id, state, error, updated_at_ms: now - ago * hour, metadata: { workflow } });
  const rows = stoppedToday([run("a", "daily-check", 5), run("b", "daily-check", 2), run("b", "daily-check", 2), run("c", "ci-repair", 1, "interrupted"),
    run("d", "daily-check", 30), run("e", "daily-check", 1, "completed")], now);
  expect(rows.map((row) => [row.title, row.count, row.lastMs])).toEqual([["Исправление ошибок сборки", 1, now - hour], ["Ежедневная проверка", 2, now - 2 * hour]]);
  expect(rows[0]!.reason).toBe("Время ожидания истекло");
  expect(stoppedToday([], now)).toEqual([]);
  expect(stoppedToday([run("x", "release-prod", 1), run("y", "release_prod", 1)], now)).toHaveLength(2);
});

it("renders the logs inside the ordinary screen", () => {
  expect(renderToStaticMarkup(createElement(LogsConsole))).toContain("Сводка повторов");
});
