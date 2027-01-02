import React from "react";
import type { QuotaTarget } from "./quota-target.js";

/** One bar's facts, decided in crates/herder/src/domain/limit_period.rs (mark). `endAt`: the reset the mark counts to when a held free reset comes before the provider's one; `note`: why one is left to burn. */
export type LimitMark = { usedPercent: number; passedPercent?: number | null; tone?: "neutral" | "amber" | "red"; caption?: string | null; aria?: string | null; endAt?: number | null; note?: string | null };
export type LimitWindow = LimitMark & { name: string; resetAt?: number | null; targetControl?: QuotaTarget };

const WEEKDAY_IN = ["в воскресенье", "в понедельник", "во вторник", "в среду", "в четверг", "в пятницу", "в субботу"];
/** «Обновится в среду, 00:00»; today and tomorrow by name, farther by date. */
export function resetText(resetAt: number, now: Date): string {
  const at = new Date(resetAt * 1000);
  const time = at.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
  const day = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((day(at) - day(now)) / 86_400_000);
  if (days <= 0) return `Обновится сегодня в ${time}`;
  if (days === 1) return `Обновится завтра в ${time}`;
  if (days < 7) return `Обновится ${WEEKDAY_IN[at.getDay()]}, ${time}`;
  return `Обновится ${at.toLocaleDateString("ru-RU", { day: "numeric", month: "long" })}, ${time}`;
}

export const share = (value: number) => Math.min(100, Math.max(0, value));

/** A limit bar: the filled part is what was used, the thin line is how much of the period has passed. */
export function LimitBar({ window: w, now = new Date() }: { window: LimitWindow; now?: Date }) {
  const used = Math.round(w.usedPercent);
  const target = w.targetControl?.active;
  const mark = target?.mark ?? w.passedPercent;
  const passed = mark == null ? undefined : share(mark);
  return <div className={`limit-bar tone-${w.tone ?? "neutral"}`}>
    <div className="limit-bar-head"><span>{w.name}</span><b>использовано {used} %</b></div>
    <div className="limit-bar-track">
      <div className="limit-bar-fill" style={{ width: `${share(w.usedPercent)}%` }} />
      {passed != null && <span className={target ? "limit-bar-mark limit-bar-target" : "limit-bar-mark"} role="img" aria-label={target ? `Отметка цели: оставить ${100 - passed} % сейчас` : w.aria || w.caption || `Прошло ${Math.round(passed)} % периода`} style={{ left: `${passed}%` }} />}
    </div>
    {!target && passed != null && w.caption && <small className="limit-bar-caption" aria-hidden="true" style={{ marginLeft: `${passed}%`, transform: `translateX(-${passed}%)` }}>{w.caption}</small>}
    {w.note && <small className="limit-bar-reset">{w.note}</small>}
    {(w.endAt ?? w.resetAt) != null && <small className="limit-bar-reset">{resetText(w.endAt ?? w.resetAt ?? 0, now)}</small>}
  </div>;
}
