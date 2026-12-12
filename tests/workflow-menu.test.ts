import { readFileSync } from "node:fs";
import ts from "typescript";
import { describe, expect, it } from "vitest";

const source = ts.createSourceFile("main.tsx",
  readFileSync(new URL("../src/web-ui/main.tsx", import.meta.url), "utf8"),
  ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);

function menuHandler(target: "autopilot" | "jobs" | "quota"): string {
  const menus: ts.VariableDeclaration[] = [];
  const findMenu = (node: ts.Node) => {
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.name.text === "chatMenuContent") menus.push(node);
    ts.forEachChild(node, findMenu);
  };
  findMenu(source);
  const menu = menus[0];
  if (!menu?.initializer) throw new Error("chatMenuContent missing");
  let handler: string | undefined;
  const visit = (node: ts.Node) => {
    if (ts.isJsxElement(node)) {
      const attributes = node.openingElement.attributes.properties;
      const href = attributes.find((item): item is ts.JsxAttribute =>
        ts.isJsxAttribute(item) && item.name.getText(source) === "href");
      const matches = target === "jobs"
        ? node.children.some(child => ts.isJsxText(child) && child.text.trim() === "Запланированные задачи")
        : href?.initializer?.getText(source).includes('pageLink("' + target + '")');
      if (matches) {
        const click = attributes.find((item): item is ts.JsxAttribute =>
          ts.isJsxAttribute(item) && item.name.getText(source) === "onClick");
        if (click?.initializer && ts.isJsxExpression(click.initializer) && click.initializer.expression) {
          handler = click.initializer.expression.getText(source);
        }
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(menu.initializer);
  if (!handler) throw new Error("menu handler missing: " + target);
  return handler;
}

function fixture(target: "autopilot" | "jobs" | "quota") {
  const values: Record<string, unknown> = {
    showWorkflows: true, showJobs: false, showQuota: false, automationSettings: undefined,
  };
  let mutations = 0;
  let prevented = 0;
  const setters = ["ShowWorkflows", "ShowLogs", "ShowSearch", "ShowFleet", "ShowProjects",
    "ShowJobs", "ShowStatistics", "ShowQuota", "AutomationSettings", "ChatMenuOpen"];
  const names = setters.map(name => "set" + name);
  const functions = setters.map(name => (value: unknown) => {
    mutations += 1;
    values[name.charAt(0).toLowerCase() + name.slice(1)] = value;
  });
  const click = new Function(...names, "return (" + menuHandler(target) + ");")(...functions) as
    (event: { metaKey: boolean; ctrlKey: boolean; shiftKey: boolean; altKey: boolean; preventDefault(): void }) => void;
  return {
    values,
    click(ctrlKey = false) {
      click({ metaKey: false, ctrlKey, shiftKey: false, altKey: false,
        preventDefault() { prevented += 1; } });
    },
    counts: () => ({ mutations, prevented }),
  };
}

describe("More menu exits Workflows", () => {
  it.each(["autopilot", "jobs", "quota"] as const)("shows only the selected %s screen", target => {
    const fake = fixture(target);
    fake.click();
    expect(fake.values.showWorkflows).toBe(false);
    const visible = [
      fake.values.showWorkflows && "workflows", fake.values.showJobs && "jobs",
      fake.values.showQuota && "quota", fake.values.automationSettings,
    ].filter(Boolean);
    expect(visible).toEqual([target]);
  });

  it.each(["autopilot", "quota"] as const)("leaves modified-click navigation to the browser for %s", target => {
    const fake = fixture(target);
    fake.click(true);
    expect(fake.values.showWorkflows).toBe(true);
    expect(fake.counts()).toEqual({ mutations: 0, prevented: 0 });
  });
});
