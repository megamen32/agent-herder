import React from "react";
import { afterEach, expect, it, vi } from "vitest";
import { ModelFiguresExport } from "../src/web-ui/model-figures-export.js";

type Node = React.ReactElement<{ children?: React.ReactNode; onClick?: () => void; role?: string }>;
function find(node: React.ReactNode, predicate: (node: Node) => boolean): Node | undefined {
  if (Array.isArray(node)) {
    for (const child of node) {
      const match = find(child, predicate);
      if (match) return match;
    }
  } else if (React.isValidElement(node)) {
    const element = node as Node;
    if (predicate(element)) return element;
    return find(element.props.children, predicate);
  }
  return undefined;
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("previews repeated exports from one browser under one opaque source", () => {
  const values = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => { values.set(key, value); },
  });
  let state: unknown[] = [];
  let cursor = 0;
  vi.spyOn(React, "useState").mockImplementation((initial?: unknown) => {
    const slot = cursor++;
    if (!(slot in state)) state[slot] = initial;
    return [state[slot], (value: unknown) => { state[slot] = value; }];
  });
  const render = (name = "synthetic--a.json") => {
    cursor = 0;
    return ModelFiguresExport({ figures: [{ name, shipped: false, file: { sources: [{ source: "0".repeat(32) }] } }] });
  };
  const prepare = (name?: string, reopen = false) => {
    if (reopen) state = [];
    find(render(name), node => node.type === "button" && node.props.children === "Показать файл измерений")!.props.onClick!();
    const text = find(render(name), node => node.type === "pre")?.props.children;
    return typeof text === "string" ? JSON.parse(text).sources[0].source : undefined;
  };
  const first = prepare();
  expect(first).toMatch(/^[a-f0-9]{32}$/);
  expect(prepare()).toBe(first);
  expect(prepare(undefined, true)).toBe(first);
  expect(prepare("synthetic--b.json", true)).not.toBe(first);
  expect(prepare(undefined, true)).toBe(first);
  vi.stubGlobal("localStorage", { getItem: () => { throw Error("blocked storage fixture"); } });
  expect(prepare(undefined, true)).toBeUndefined();
  expect(find(render(), node => node.props.role === "status")).toBeDefined();
});
