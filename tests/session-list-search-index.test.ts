import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { ragCoverageRu, ragIndexNoticeRu, recordRagSearchEvent, ragSearchWarning } from "../src/web-ui/rag-search-view.js";

/**
 * Поиск по сессиям и список сессий говорят прямо: пустой индекс назван
 * пустым, счётчик берётся из отрисованных строк, а подпись переключателя
 * не выглядит обратным действием.
 */

const sidebar = readFileSync(new URL("../src/web-ui/session-sidebar.tsx", import.meta.url), "utf8");
const rag = readFileSync(new URL("../src/web-ui/rag-search-view.tsx", import.meta.url), "utf8");

describe("статус индекса поиска", () => {
  it("называет пустой индекс прямо", () => {
    const notice = ragIndexNoticeRu({ status: "running", processed: 0, indexed: 0 });
    expect(notice?.text).toContain("Индекс поиска пуст");
    expect(notice?.text).toContain("ищите по списку сессий");
    expect(notice?.text).not.toContain("Обработано 0");
  });

  it("не молчит, когда индексация идёт, но фрагментов ещё нет", () => {
    const notice = ragIndexNoticeRu({ status: "running", processed: 5, indexed: 0, current: "Codex" });
    expect(notice?.text).toContain("Индекс поиска пуст");
    expect(notice?.text).toContain("5");
  });

  it("показывает прогресс, когда фрагменты уже есть", () => {
    const notice = ragIndexNoticeRu({ status: "running", processed: 12, indexed: 40, current: "Codex + ZCode" });
    expect(notice?.text).toContain("Индексируются сессии");
    expect(notice?.text).toContain("40");
    expect(notice?.text).not.toContain("Индекс поиска пуст");
  });

  it("называет пустой готовый индекс и не выдаёт сырую ошибку", () => {
    expect(ragIndexNoticeRu({ status: "complete", indexed: 0 })?.text).toContain("Индекс поиска пуст");
    expect(ragIndexNoticeRu({ status: "complete", indexed: 40 })?.text).toContain("Индекс готов");
    const failure = ragIndexNoticeRu({ status: "error", error: "ECONNREFUSED 127.0.0.1:6333" });
    expect(failure?.text).toContain("остановилась");
    expect(failure?.text).not.toContain("ECONNREFUSED");
  });

  const coverage = { seen: 3, indexed: 2, waiting: 1, refused: 0, complete: false,
    waiting_reasons: { "queued for indexing": 1 }, refused_reasons: {} };

  it("не считает индекс пустым по старым счётчикам при актуальном охвате", () => {
    expect(ragIndexNoticeRu({ status: "running", processed: 0, indexed: 0 }, coverage)).toEqual({
      tone: "status", text: "Идёт фоновый обход индекса поиска.",
    });
    expect(ragIndexNoticeRu({ status: "running", processed: 12, indexed: 40 }, coverage)?.text).not.toContain("40");
  });

  it("не выдаёт отсутствие первого отчёта за пустой индекс", () => {
    expect(ragIndexNoticeRu({ status: "running", processed: 0, indexed: 0 }, null)).toEqual({
      tone: "status", text: "Идёт фоновый обход индекса поиска. Сведения об охвате ещё не получены.",
    });
  });

  it("отличает паузу между фоновыми обходами от готовности индекса", () => {
    expect(ragIndexNoticeRu({ status: "idle", processed: 12, indexed: 40 }, coverage)).toEqual({
      tone: "status", text: "Сейчас фоновый обход индекса не выполняется.",
    });
    expect(ragIndexNoticeRu({ status: "idle" }, null)?.text).toContain("Сведения об охвате ещё не получены");
    expect(rag).toContain("ragIndexNoticeRu(settings.run, settings.coverage)");
  });

  it("не выдумывает статус, которого нет", () => {
    expect(ragIndexNoticeRu(undefined)).toBeUndefined();
    expect(ragIndexNoticeRu({ status: "paused" })).toBeUndefined();
    expect(ragIndexNoticeRu({ status: "invalid_rate" })).toEqual({
      tone: "warning", text: "Индексация приостановлена: некорректный лимит запросов.",
    });
    expect(ragIndexNoticeRu({ status: "elsewhere" })).toEqual({
      tone: "status", text: "Индексирует другой процесс herder.",
    });
  });
});

describe("панель списка сессий", () => {
  it("показывает число строк и полный размер серверной выборки", () => {
    expect(sidebar).toContain("aria-label={`, всего ${total}`}>{total}</span>");
    expect(sidebar).toContain("moreChatsLabel(shown,");
  });

  it("ждёт серверной выборки перед пустым состоянием", () => {
    expect(sidebar).toContain('pending || total!==0 ? <>Загружаю чаты…');
  });

  it("подписывает переключатель прямо и объясняет значение по умолчанию", () => {
    expect(sidebar).toContain("SESSION_LIST_SHOW_COMPLETED_LABEL");
    expect(sidebar).toContain("SESSION_LIST_SHOW_COMPLETED_HINT");
    expect(sidebar).toContain("SESSION_LIST_SHOW_COMPLETED_ARIA");
    expect(sidebar).not.toContain('aria-label="Показывать все сессии"');
  });

  it("говорит владельцу, по чему идёт поиск", () => {
    expect(sidebar).toContain("Ищет по названию, среде, папке и тексту чатов");
  });
});

describe("тексты панели", () => {
  it("не оставляет в видимой части сырых служебных счётчиков индекса", () => {
    expect(rag).toContain("Индекс поиска пуст");
    expect(rag).not.toContain("Обработано {settings.run.processed || 0}, фрагментов {settings.run.indexed || 0}.");
    expect(rag).not.toContain("Индексация остановилась: {settings.run.error");
  });
});


describe("доказательство завершения потока поиска", () => {
  it("не принимает фазу, время или некорректный список за результат", () => {
    const initial={exact:false,semantic:false,complete:false};
    const exact=recordRagSearchEvent(initial,{type:"results",source:"exact",results:[]});
    expect(exact).toEqual({...initial,exact:true});
    for(const event of [{type:"phase",stage:"semantic"},{type:"results",source:"semantic",results:null},{type:"results",source:"other",results:[]}])expect(recordRagSearchEvent(exact,event)).toEqual(exact);
    expect(ragSearchWarning(exact)).toBe("Результаты поиска неполные");
    const complete=recordRagSearchEvent(exact,{type:"complete",semanticMs:2});
    expect(complete.semantic).toBe(false);expect(ragSearchWarning(complete)).toBe("Результаты поиска неполные");
    const both=recordRagSearchEvent(complete,{type:"results",source:"semantic",results:[]});
    expect(ragSearchWarning(both)).toBe("");
    const failed=recordRagSearchEvent(both,{type:"error",message:"fixture error"});
    expect(ragSearchWarning(failed)).toBe("Результаты поиска неполные: fixture error");
    expect(ragSearchWarning(both,"broken read")).toBe("Результаты поиска неполные: broken read");
    expect(initial).toEqual({exact:false,semantic:false,complete:false});
  });
});

describe("покрытие поиска по смыслу", () => {
  it("предупреждает о непроверенных регистрациях даже после завершения обхода", () => {
    expect(ragCoverageRu({ seen: 2048, indexed: 2048, waiting: 0, refused: 0,
      truncated_profiles: 1, complete: true, waiting_reasons: {}, refused_reasons: {} })).toEqual([
      "Сессий видно: 2048, в индексе: 2048, ждут: 0, не взято: 0.",
      "Охват неполный: достигнут предел просмотра регистраций у профилей: 1. Есть непроверенные регистрации за пределами лимита.",
    ]);
  });

  it("показывает непроверенный профиль даже без известных отказанных сессий", () => {
    expect(ragCoverageRu({ seen: 1, indexed: 1, waiting: 0, refused: 0, refused_profiles: 1,
      complete: true, waiting_reasons: {}, refused_reasons: { "owner profile: RAG scope unavailable": 1 } })).toEqual([
      "Сессий видно: 1, в индексе: 1, ждут: 0, не взято: 0.",
      "Охват неполный. Не проверено профилей: 1. Число сессий в них неизвестно.",
      "Причины отказов: owner profile: RAG scope unavailable: 1.",
    ]);
  });
  it("различает отказанные сессии, непроверенные профили и предел регистраций", () => {
    expect(ragCoverageRu({ seen: 2, indexed: 1, waiting: 0, refused: 1, refused_profiles: 1,
      truncated_profiles: 1, complete: true, waiting_reasons: {}, refused_reasons: {
        "no text in the word index yet": 1, "owner profile: RAG scope unavailable": 1 } })).toEqual([
      "Сессий видно: 2, в индексе: 1, ждут: 0, не взято: 1.",
      "Охват неполный. Не проверено профилей: 1. Число сессий в них неизвестно.",
      "Причины отказов: no text in the word index yet: 1; owner profile: RAG scope unavailable: 1.",
      "Охват неполный: достигнут предел просмотра регистраций у профилей: 1. Есть непроверенные регистрации за пределами лимита.",
    ]);
  });

  it("называет сколько сессий видно, в индексе, ждут и не взято, с причинами", () => {
    expect(ragCoverageRu(null)).toEqual([]);
    expect(ragCoverageRu({ seen: 5, indexed: 2, waiting: 1, refused: 2, complete: false,
      waiting_reasons: { "embeddings unavailable": 1 }, refused_reasons: { "no text in the word index yet": 2 } })).toEqual([
      "Сессий видно: 5, в индексе: 2, ждут: 1, не взято: 2 (обход идёт).",
      "Ждут — embeddings unavailable: 1.",
      "Не взято — no text in the word index yet: 2.",
    ]);
  });
  it("различает ожидание стабильности, неизвестную ревизию и очередь даже после завершения обхода", () => {
    expect(ragCoverageRu({ seen: 8, indexed: 3, waiting: 4, refused: 1, complete: true,
      waiting_reasons: { "RAG source quiet period": 2, "RAG quiet observation unavailable": 1, "queued for indexing": 1 },
      refused_reasons: { "RAG scope denied": 1 } })).toEqual([
      "Сессий видно: 8, в индексе: 3, ждут: 4, не взято: 1.",
      "Ждут — ожидание неизменной ревизии (10 минут): 2; стабильность ревизии не подтверждена: 1; в очереди на индексацию: 1.",
      "Текущие ревизии ожидающих стабильности сессий ещё не проиндексированы.",
      "Не взято — RAG scope denied: 1.",
    ]);
  });
  it("показывает одновременно ожидание стабильности и непроверенные регистрации", () => {
    expect(ragCoverageRu({ seen: 2048, indexed: 2047, waiting: 1, refused: 0,
      truncated_profiles: 1, complete: true, waiting_reasons: { "RAG source quiet period": 1 }, refused_reasons: {} })).toEqual([
      "Сессий видно: 2048, в индексе: 2047, ждут: 1, не взято: 0.",
      "Ждут — ожидание неизменной ревизии (10 минут): 1.",
      "Текущие ревизии ожидающих стабильности сессий ещё не проиндексированы.",
      "Охват неполный: достигнут предел просмотра регистраций у профилей: 1. Есть непроверенные регистрации за пределами лимита.",
    ]);
  });
  it("не приписывает ожидание стабильности обычной очереди или старому ответу", () => {
    expect(ragCoverageRu({ seen: 2, indexed: 1, waiting: 1, refused: 0, complete: false,
      waiting_reasons: { "queued for indexing": 1 }, refused_reasons: {} })).toEqual([
      "Сессий видно: 2, в индексе: 1, ждут: 1, не взято: 0 (обход идёт).",
      "Ждут — в очереди на индексацию: 1.",
    ]);
    expect(ragCoverageRu({ seen: 1, indexed: 1, waiting: 0, refused: 0, complete: true,
      waiting_reasons: {}, refused_reasons: {} })).toEqual([
      "Сессий видно: 1, в индексе: 1, ждут: 0, не взято: 0.",
    ]);
  });
});
