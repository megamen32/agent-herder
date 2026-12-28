import React from "react";

type Half = { items: number; trouble: number; minutes: number };
type Lesson = { key: string; text: string | null; source: string | null; with: Half; without: Half; verdict: string };

const verdicts: Record<string, string> = {
  early: "Дел пока мало, вывод делать рано.",
  helps: "Помогает.",
  harms: "Мешает, урок пора снять.",
  no_difference: "Разницы нет, урок можно снять.",
};

export function halfText({ items, trouble, minutes }: Half) {
  if (!items) return "законченных дел пока нет";
  return `законченных дел ${items}, с трудностями ${trouble} (${Math.round(trouble / items * 100)} %), обычно ${minutes} мин`;
}

export function Lessons({ lessons }: { lessons: Lesson[] }) {
  if (!lessons.length) return <p>Уроков пока нет.</p>;
  return <>{lessons.map(lesson => <div className="worker-card" key={lesson.key}>
    <strong>{lesson.source ?? lesson.key}</strong>
    <small>{lesson.text ?? "Урок снят, новым делам его не дают."}</small>
    <div>С уроком: {halfText(lesson.with)}</div>
    <div>Без урока: {halfText(lesson.without)}</div>
    <div>{verdicts[lesson.verdict] ?? lesson.verdict}</div>
  </div>)}</>;
}

export function LessonsSection() {
  const [lessons, setLessons] = React.useState<Lesson[]>();
  const [failed, setFailed] = React.useState(false);
  React.useEffect(() => {
    let active = true;
    void fetch("/api/settings/worker-models/lessons").then(async response => {
      const answer = await response.json();
      if (!response.ok || !Array.isArray(answer.lessons)) throw new Error("no lessons");
      if (active) setLessons(answer.lessons);
    }).catch(() => { if (active) setFailed(true); });
    return () => { active = false; };
  }, []);
  return <section className="worker-models" aria-label="Опыт прошлых дел">
    <h2>Опыт прошлых дел</h2>
    <p>Половина дел получает урок, половина идёт без него. Трудность значит, что исполнителя пришлось просить ещё раз или дело осталось недоделанным.</p>
    {failed ? <p role="alert">Не удалось загрузить уроки.</p> : lessons && <Lessons lessons={lessons} />}
  </section>;
}
