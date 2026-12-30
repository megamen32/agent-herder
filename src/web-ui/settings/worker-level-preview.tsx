import React from "react";

type Status = { reason: "ready" | "ownerReserve"; room: number | null } | { reason: "busy" | "paced" | "pastMark" | "exhausted" };
type Rating = { base: number; score: number; samples: number };
type Candidate = { name: string; rating: Rating | null; status: Status };
export type Preview = {
  percent: number;
  levels: Candidate[][];
  winner: { name: string; model: string | null; level: number; status: Status } | null;
};

const score = (points: number) => (points / 100).toLocaleString("ru-RU", { maximumFractionDigits: 2 });

function statusText(status: Status) {
  switch (status.reason) {
    case "ready": return status.room == null ? "без сравнения по лимиту"
      : `${(status.room / 1000).toLocaleString("ru-RU", { maximumFractionDigits: 2 })} п. п. запаса до отметки после дела`;
    case "ownerReserve": return "короткое окно оставлено владельцу, запасной вариант";
    case "paced": return "нет места по темпу аккаунта";
    case "pastMark": return "за отметкой времени";
    case "busy": return "нет свободного места";
    case "exhausted": return "лимит исчерпан";
  }
}

export function WorkerLevelPreview({ plan }: { plan: Preview }) {
  const { winner } = plan;
  if (!plan.levels.length) return null;
  const peers = winner && (plan.levels[winner.level - 1]?.length ?? 0) > 1;
  return <details>
    <summary>Уровни силы · допуск {plan.percent}%</summary>
    <p>{winner ? <>
      Сейчас первый кандидат: <strong>{winner.name}</strong>{winner.model && <small> · {winner.model}</small>}.
      {" "}{peers && winner.status.reason === "ready" && winner.status.room != null
        ? "Наибольший известный запас в этом уровне: " : "Первый доступный уровень: "}{statusText(winner.status)}.
    </> : "Все места ждут лимита или освобождения."}</p>
    <ol>{plan.levels.map((level, index) => <li key={index}>
      {level.length > 1 && <strong>Равные: </strong>}
      {level.map(({ name, rating, status }, i) => <React.Fragment key={name}>
        {i > 0 && "; "}{name} ({rating ? <>{score(rating.score)}/100
          {rating.samples > 0 && <>, исходная оценка {score(rating.base)} + результаты {rating.samples} дел</>}</>
          : "порядок из настроек"}; {statusText(status)})
      </React.Fragment>)}
    </li>)}</ol>
    <small>По последнему снимку лимитов, без учёта занятости на конкретном деле и его правил.</small>
  </details>;
}
