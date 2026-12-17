import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, it, expect } from "vitest";
import { AppErrorBoundary, CrashScreen, crashRecoveryUrl, describeCrash, hasModelSource } from "../src/web-ui/session-metadata.js";

describe("hasModelSource", () => {
  it.each([
    [null, false],
    [undefined, false],
    ["", false],
    ["gpt-6.2-sol-instant", false],
    ["account:zai-start-plan/glm-5", true],
    [42, false],
  ])("%s -> %s", (model, expected) => {
    expect(hasModelSource(model)).toBe(expected);
  });
});

describe("describeCrash", () => {
  it.each([
    [new TypeError("Cannot read properties of null (reading 'includes')"), "Cannot read properties of null (reading 'includes')"],
    [new Error(""), "Error"],
    ["  boom ", "boom"],
    ["", "Неизвестная ошибка"],
    [null, "Неизвестная ошибка"],
    [{ code: 1 }, "Неизвестная ошибка"],
  ])("%s", (error, expected) => {
    expect(describeCrash(error)).toBe(expected);
  });
});

describe("crash screen", () => {
  it("shows the error and a way back to the session list", () => {
    const html = renderToStaticMarkup(<CrashScreen message="null.includes" onHome={() => {}} onReload={() => {}} />);
    expect(html).toContain('role="alert"');
    expect(html).toContain("null.includes");
    expect(html).toContain("К списку сессий");
    expect(html).toContain("Перезагрузить");
  });

  it("derives a failed state from a render error and passes children through otherwise", () => {
    expect(AppErrorBoundary.getDerivedStateFromError(new Error("x"))).toEqual({ error: new Error("x"), failed: true });
    expect(renderToStaticMarkup(<AppErrorBoundary><span>ok</span></AppErrorBoundary>)).toBe("<span>ok</span>");
  });
});

describe("crashRecoveryUrl", () => {
  it.each([
    ["https://h/#/session/chatgpt%3Ax?hostId=s100", "https://h/"],
    ["https://h/?page=statistics#/session/a", "https://h/"],
    ["https://h/?token=t&page=logs", "https://h/?token=t"],
    ["https://h/sub/?a=1", "https://h/sub/?a=1"],
  ])("%s -> %s", (href, expected) => {
    expect(crashRecoveryUrl(href)).toBe(expected);
  });
});
