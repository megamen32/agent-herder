import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { halfMeter, halfText, Lessons } from "../src/web-ui/settings/worker-models.js";

const none = { items: 0, trouble: 0, minutes: 0 };

test.each([
  [none, "законченных дел пока нет"],
  [{ items: 40, trouble: 13, minutes: 14 }, "законченных дел 40, с трудностями 13 (33 %), обычно 14 мин"],
])("half %j", (half, text) => expect(halfText(half)).toBe(text));

test.each([
  [none, { text: "дел пока нет" }],
  [{ items: 40, trouble: 13, minutes: 14 }, { fill: 68, text: "68 % гладко" }],
])("half %j as a bar, longer is better", (half, meter) => expect(halfMeter(half)).toEqual(meter));

test("a lesson is shown with both halves and what they say", () => {
  const show = (lessons: any[]) => renderToStaticMarkup(React.createElement(Lessons, { lessons }));
  expect(show([])).toContain("Уроков пока нет");
  const page = show([
    { key: "lessons/a", text: "look first", source: "Пять сборок впустую", with: none, without: none, verdict: "early" },
    { key: "lessons/b", text: null, source: null, with: none, without: none, verdict: "harms" },
  ]);
  for (const part of ["Пять сборок впустую", "look first", "вывод делать рано", "lessons/b", "Урок снят", "Мешает"]) expect(page).toContain(part);
});
