import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { ModelLimitSection } from "../src/web-ui/quota-panel.js";

it("shows measured model rates, confidence, outside use and the 14-day line", () => {
  const html = renderToStaticMarkup(<ModelLimitSection accounts={[{
    account: "codex:file-pro100",
    name: "ChatGPT · pro100",
    models: [{
      model: "gpt-6.3-astra", modelVersion: "gpt-6.3-astra", tokensPerPercent: 33_000_000,
      dollarsPerPercent: 22.16, accuracy: "точно (±8 %)", steps: 18, days: 7,
      outsideUse: 0.3, ratioTo: "gpt-6.2-sol", ratio: 1.9,
      dollarsPerPercentInterval: { low: 21.86, high: 22.42 },
    }],
    windows: [{ window: "weekly", points: [{ at: 1, percent: 2 }, { at: 2, percent: 8 }] }],
  }]} />);
  for (const text of ["Сколько лимита берёт модель", "GPT 6.3 Astra", "33 млн токенов", "$22,16", "в 1,9 раза дороже GPT 6.2 Sol", "точно (±8 %)", "Часть лимита тратится мимо пастуха (около 30 %)", "Подробности", "параллельные чаты друг другу не мешают", "Использовано за последние 14 дней"]) expect(html).toContain(text);
});
