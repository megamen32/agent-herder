import React from "react";

type PlaceRating = { model: string | null; score: number | null; effort: string | null; corrected: boolean };
export type CodingRating = {
  source: string;
  url: string;
  date: string | null;
  problem: string | null;
  places: Record<string, PlaceRating>;
};

export function CodingRatingLine({ rating, name }: { rating: CodingRating; name: string }) {
  const place = rating.places[name];
  const score = place?.score;
  return <small>
    Код: {score == null ? "нет оценки" : `${score.toLocaleString("ru-RU", { maximumFractionDigits: 2 })}/100`}
    {place?.corrected && " (ручная поправка)"}
    {place?.effort && ` · усилие исходного замера: ${place.effort}`}
    {" · "}<a href={rating.url} target="_blank" rel="noreferrer">{rating.source}</a>
    {rating.date && ` · копия от ${rating.date}`}
  </small>;
}

export function CodingRatingOverride({ name, model, overrides, onChange }: {
  name: string;
  model: string;
  overrides?: Record<string, number>;
  onChange: (overrides: Record<string, number>) => void;
}) {
  const current = overrides?.[model];
  return <label title="Пустое поле возвращает оценку источника. Поправка действует только для этой версии.">
    Поправка оценки кода
    <input key={`${model}:${current ?? ""}`} type="number" min="0" max="100" step="any"
      aria-label={`Поправка оценки кода: ${name}`} defaultValue={current ?? ""}
      onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }}
      onBlur={event => {
        const input = event.currentTarget;
        if (!input.validity.valid) { input.value = String(current ?? ""); return; }
        const value = input.value === "" ? undefined : input.valueAsNumber;
        if (value === current) return;
        const next = { ...overrides };
        if (value === undefined) delete next[model];
        else next[model] = value;
        onChange(next);
      }} />
  </label>;
}
