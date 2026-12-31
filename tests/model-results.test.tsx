import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { ModelResultsCard, minutesRu, resultLines, resultsOf, type ResultCell } from "../src/web-ui/quota-panel.js";

const cell = (over: Partial<ResultCell>): ResultCell => ({
  model: "opencodex/gpt-6-terra", size: "M", given: 24, first: 15, repaired: 3, givenOn: 2, notDone: 2, cut: 2,
  percent: { first: 68, repaired: 14, givenOn: 9, notDone: 9 }, minutes: 42, usd: 0.4213, sparse: false, ...over,
});

describe("результаты моделей", () => {
  it("пишет числа с долями только от 20 дел, а редкие клетки помечает", () => {
    const [few, full] = resultLines([cell({}), cell({ model: "glm-5-3", size: "S", given: 3, first: 2, repaired: 0, givenOn: 1, notDone: 0, cut: 0, percent: null, minutes: null, usd: null, sparse: true })]);
    expect(full.name).toBe("GPT-6 Terra");
    expect(full.figures.map(f => f.value)).toEqual(["24", "15 · 68 %", "3 · 14 %", "2 · 9 %", "2 · 9 %", "2", "42 мин", "$0.42"]);
    expect(full.note).toBeUndefined();
    expect(few.name).toBe("GLM 5.3");
    expect(few.figures.map(f => f.value)).toEqual(["3", "2", "0", "1", "0", "0", "нет данных", "нет цены"]);
    expect(few.note).toBe("мало данных");
  });
  it("сортирует модели по имени и размеры S, M, L", () => {
    const lines = resultLines([cell({ size: "L" }), cell({ model: "deepseek-v4-flash", size: "M" }), cell({ size: "S" })]);
    expect(lines.map(l => `${l.name} ${l.size}`)).toEqual(["DeepSeek V4 Flash M", "GPT-6 Terra S", "GPT-6 Terra L"]);
  });
  it("пишет время по-человечески", () => {
    expect([minutesRu(0.4), minutesRu(42.4), minutesRu(130)]).toEqual(["меньше минуты", "42 мин", "2 ч 10 мин"]);
  });
  it("достаёт таблицу из ответа пастуха в обоих видах", () => {
    const results = { cells: [cell({})], issues: [] };
    expect(resultsOf({ isError: false, structuredContent: { results } })).toEqual(results);
    expect(resultsOf({ isError: false, content: [{ type: "text", text: JSON.stringify({ results }) }] })).toEqual(results);
    expect(resultsOf({ isError: true, content: [] })).toBeNull();
  });
  it("рисует таблицу, пустое состояние и ошибку", () => {
    const html = renderToStaticMarkup(<ModelResultsCard results={{ cells: [cell({}), cell({ size: "S", sparse: true, percent: null })], issues: ["Цены сейчас не прочитались, попробуйте «Обновить»."] }} reload={() => {}} />);
    for (const text of ["Что модели доводят до конца", "<table", "data-label=\"С первого ответа\"", "мало данных", "class=\"sparse\"", "Прервано", "Цены сейчас не прочитались"]) expect(html).toContain(text);
    expect(renderToStaticMarkup(<ModelResultsCard results={{ cells: [], issues: [] }} reload={() => {}} />)).toContain("class=\"empty\"");
    expect(renderToStaticMarkup(<ModelResultsCard results={null} reload={() => {}} />)).toContain("notice bad");
    expect(renderToStaticMarkup(<ModelResultsCard results={undefined} reload={() => {}} />)).toContain("Считаем");
  });
});
