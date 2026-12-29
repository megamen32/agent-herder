import { describe, expect, it } from "vitest";
import { chatsPerDayRu, dayLabelRu, dayTicks, humanModelName, modelTotals, statDurationRu, statNumberRu, statPercentRu } from "../src/web-ui/quota-panel.js";

const plain = (text: string) => text.replace(/[  ]/g, " ");

describe("statistics numbers in Russian", () => {
  it("groups thousands with a space and keeps big numbers short", () => {
    expect(plain(statNumberRu(1229))).toBe("1 229");
    expect(plain(statNumberRu(5306))).toBe("5 306");
    expect(plain(statNumberRu(55_100))).toBe("55,1 тыс.");
    expect(statNumberRu(4)).toBe("4");
  });

  it("writes durations with a comma and long ones in days", () => {
    const duration = (seconds: number) => plain(statDurationRu(seconds));
    expect(duration(2.8 * 3600)).toBe("2,8 ч");
    expect(duration(369.8 * 3600)).toBe("15 дней");
    expect(duration(532.5 * 3600)).toBe("22 дня");
    expect(duration(49 * 3600)).toBe("2 дня");
    expect(duration(3025)).toBe("50 мин");
    expect(duration(330)).toBe("5,5 мин");
    expect(duration(30)).toBe("30 с");
    expect(statDurationRu(30)).not.toContain(" ");
    expect(statDurationRu(Number.NaN)).toBe("—");
  });

  it("writes percents with a comma", () => {
    expect(plain(statPercentRu(12.34))).toBe("12,3 %");
    expect(plain(statPercentRu(100))).toBe("100 %");
    expect(statPercentRu(100)).not.toContain(" ");
  });

  it("counts chats per day over the period", () => {
    expect(plain(chatsPerDayRu(5306, 30))).toBe("177");
    expect(chatsPerDayRu(4, 30)).toBe("0,1");
    expect(chatsPerDayRu(0, 0)).toBe("0");
  });
});

describe("chart of chats per day", () => {
  it("labels a day as a person reads it", () => {
    expect(dayLabelRu("2026-12-07")).toBe("7 дек");
    expect(dayLabelRu("2026-05-01")).toBe("1 мая");
  });

  it("shows only as many labels as fit, always including the last day", () => {
    expect(dayTicks(30, 6)).toEqual([4, 9, 14, 19, 24, 29]);
    expect(dayTicks(7, 10)).toEqual([0, 1, 2, 3, 4, 5, 6]);
    expect(dayTicks(90, 5).length).toBeLessThanOrEqual(5);
    expect(dayTicks(90, 5).at(-1)).toBe(89);
    expect(dayTicks(0, 5)).toEqual([]);
  });
});

describe("model names", () => {
  it("uses the names of the settings page", () => {
    expect(humanModelName("gpt-6.1-terra")).toBe("GPT-6.1 Terra");
    expect(humanModelName("cx/gpt-6-luna")).toBe("GPT-6 Luna");
    expect(humanModelName("gpt-6.3-astra-worker")).toBe("GPT-6.3 Astra");
    expect(humanModelName("opencodex/gpt-6.1-terra")).toBe("GPT-6.1 Terra");
    expect(humanModelName("MiniMax-M3.1-Flash")).toBe("MiniMax M3.1 Flash");
    expect(humanModelName("minimax-m4")).toBe("MiniMax M4");
    expect(humanModelName("glm-5.3-flash")).toBe("GLM 5.3 Flash");
    expect(humanModelName("free-glm-5.3-flash")).toBe("GLM 5.3 Flash");
    expect(humanModelName("zcode-native/glm-5.4")).toBe("GLM 5.4");
    expect(humanModelName("opencode-glm-5.4-native-api")).toBe("GLM 5.4");
    expect(humanModelName("deepseek-v4.1-flash-free")).toBe("DeepSeek V4.1 Flash");
    expect(humanModelName("opencodex/gpt-6.2-sol-high")).toBe("GPT-6.2 Sol");
    expect(humanModelName("opencodex/p4a08eb/gpt-6.2-sol--fast")).toBe("GPT-6.2 Sol");
    expect(humanModelName("zai-api/GLM-5.4$max")).toBe("GLM 5.4");
    expect(humanModelName("claude-opus-5-6[1m]")).toBe("Claude Opus 5.6");
    expect(humanModelName("claude-haiku-4-5-20251001")).toBe("Claude Haiku 4.5");
    expect(humanModelName("gpt-6.2")).toBe("GPT-6.2");
    expect(humanModelName("")).toBe("");
    expect(humanModelName("DeepSeek-Flash")).toBe("DeepSeek Flash");
    expect(humanModelName("opus")).toBe("Claude Opus");
    expect(humanModelName("gc/grok-4.7")).toBe("Grok 4.7");
  });

  it("keeps versions apart, adds up equal names and sorts by count", () => {
    expect(modelTotals([
      { name: "gpt-6.2-sol", count: 5 }, { name: "GLM-5.4", count: 4 }, { name: "cx/gpt-6.1-sol", count: 2 }, { name: "glm-5.4", count: 1 },
    ])).toEqual([{ name: "GPT-6.2 Sol", count: 5 }, { name: "GLM 5.4", count: 5 }, { name: "GPT-6.1 Sol", count: 2 }]);
  });
});
