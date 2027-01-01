import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { parseWorkerAnswer, WorkerAnswer } from "../src/web-ui/worker-answer.js";

test("renders a waiting worker's outcome, linked pull request, and result", () => {
  const pr = "https://github.com/megamen32/agent-herder/pull/2142";
  const answer = parseWorkerAnswer(`\x60\x60\x60json\n${JSON.stringify({
    outcome: "waits", result: "Проверки в очереди.", checked: "nothing", pr,
  })}\n\x60\x60\x60`);
  expect(answer).toBeDefined();
  const html = renderToStaticMarkup(<WorkerAnswer answer={answer!} />);
  expect(html).toContain("Ожидает");
  expect(html).toContain(`href="${pr}"`);
  expect(html).toContain("Проверки в очереди.");
});

test("keeps ordinary JSON intact and does not create links to other URLs", () => {
  expect(parseWorkerAnswer('{"outcome":"done","result":"ok","extra":true}')).toBeUndefined();
  expect(parseWorkerAnswer('{"outcome":"done","result":true}')).toBeUndefined();
  expect(parseWorkerAnswer('{"outcome":"done","result":"ok","pr":"javascript:alert(1)"}')?.pr).toBeUndefined();
  expect(parseWorkerAnswer('{"outcome":"done","result":"ok","pr":"https://github.com.evil.example/a/b/pull/1"}')?.pr).toBeUndefined();
});
