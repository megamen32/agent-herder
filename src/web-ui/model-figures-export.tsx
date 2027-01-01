import React from "react";

export type FigurePreview = {
  name: string;
  shipped: boolean;
  file: { sources: Array<{ source: string }> };
};

const REPO = "https://github.com/megamen32/agent-herder";
const DIR = "crates/herder/model-figures/";

export function ModelFiguresExport({ figures }: { figures: FigurePreview[] }) {
  const [preview, setPreview] = React.useState<{ name: string; shipped: boolean; text: string }>();
  const [notice, setNotice] = React.useState("");
  const first = figures[0];
  const [selected, select] = React.useState("");
  const figure = figures.find(item => item.name === selected) ?? first;

  function prepare() {
    if (!figure) return;
    // One random label per model file in this browser, not a fingerprint.
    // Reopening or refreshing an export must not add another independent vote.
    let source: string;
    try {
      const key = "agent-herder.model-figures.source:" + figure.name;
      const saved = localStorage.getItem(key);
      if (saved !== null && !/^[0-9a-f]{32}$/.test(saved)) throw Error("invalid saved source");
      source = saved ?? Array.from(crypto.getRandomValues(new Uint8Array(16)),
        byte => byte.toString(16).padStart(2, "0")).join("");
      if (saved === null) localStorage.setItem(key, source);
    } catch {
      setPreview(undefined);
      setNotice("Не удалось сохранить метку источника. Разрешите локальное хранилище браузера и повторите.");
      return;
    }
    const file = { ...figure.file, sources: figure.file.sources.map(row => ({ ...row, source })) };
    setPreview({ name: figure.name, shipped: figure.shipped, text: JSON.stringify(file, null, 2) + "\n" });
    setNotice("");
  }

  function download() {
    if (!preview) return;
    const url = URL.createObjectURL(new Blob([preview.text], { type: "application/json" }));
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = preview.name;
    anchor.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  const github = preview?.shipped
    ? REPO + "/edit/main/" + DIR + encodeURIComponent(preview.name)
    : REPO + "/new/main/" + DIR + "?filename=" + encodeURIComponent(preview?.name ?? "");

  return <section className="card model-results" aria-label="Экспорт измерений">
    <h3>Поделиться измерениями</h3>
    <p className="hint">Файл готовится здесь. На GitHub ничего не отправится, пока вы сами не вставите файл и не создадите PR.</p>
    {!figure ? <p className="hint">Пока нет групп с пятью завершёнными попытками на одной публичной версии модели.</p> : <>
      <label>Модель{" "}<select value={figure.name} onChange={event => {
        select(event.target.value);
        setPreview(undefined);
        setNotice("");
      }}>
        {figures.map(item => <option key={item.name} value={item.name}>{item.name}</option>)}
      </select></label>
      <button className="btn" onClick={prepare}>Показать файл измерений</button>
    </>}
    {preview && <>
      <pre className="model-results-scroll" tabIndex={0} aria-label="Полный файл измерений">{preview.text}</pre>
      <button className="btn" onClick={download}>Скачать JSON</button>
      <a className="btn" href={github} target="_blank" rel="noopener noreferrer" onClick={() => {
        const failed = () => setNotice("Не удалось скопировать. Скачайте JSON или скопируйте его из предпросмотра.");
        navigator.clipboard?.writeText(preview.text).then(() => setNotice("JSON скопирован."), failed) ?? failed();
      }}>Скопировать JSON и открыть GitHub</a>
      <p className="hint">{preview.shipped
        ? "Добавьте объект из sources в существующий массив sources, сохранив остальные источники."
        : "Вставьте JSON целиком в новый файл."}</p>
    </>}
    {notice && <p role="status">{notice}</p>}
    <a href={REPO + "/blob/main/docs/model-figures.md"} target="_blank" rel="noopener noreferrer">Как отправить PR вручную</a>
  </section>;
}
