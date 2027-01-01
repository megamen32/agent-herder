import React from "react";

type Figure = {
  effort: string; size: string; kind: string; samples: number; solved: number; failed: number;
  seconds: number | null; tokens: number | null; limitShare: number | null;
};
export type SharedFile = {
  schema: number; provider: string; model: string; source: string;
  date: string | null; herderVersion: string | null; rows: Figure[];
};

/** Copy the public format field by field; never copy extra server properties. */
export function preview(file: SharedFile, source: string): SharedFile {
  return {
    schema: file.schema, provider: file.provider, model: file.model, source,
    date: file.date, herderVersion: file.herderVersion,
    rows: file.rows.map(row => ({
      effort: row.effort, size: row.size, kind: row.kind, samples: row.samples,
      solved: row.solved, failed: row.failed, seconds: row.seconds, tokens: row.tokens, limitShare: row.limitShare,
    })),
  };
}

export function githubLink(file: SharedFile, text: string): string {
  const name = `crates/herder/model-figures/${file.provider}/${file.model}/${file.source}.json`;
  const query = new URLSearchParams({ filename: name, value: text });
  return `https://github.com/megamen32/agent-herder/new/main?${query}`;
}

/** Nothing is uploaded: creating the preview, downloading and opening GitHub are separate actions. */
export function ShareFigures({ files }: { files?: SharedFile[] }) {
  const [selected, setSelected] = React.useState(0);
  const [source, setSource] = React.useState<string>();
  const file = files?.[selected];
  const shown = file && source ? preview(file, source) : undefined;
  const text = shown ? JSON.stringify(shown, null, 2) + "\n" : "";
  const download = () => {
    if (!shown) return;
    const url = URL.createObjectURL(new Blob([text], { type: "application/json" }));
    const anchor = document.createElement("a");
    anchor.href = url; anchor.download = `${shown.source}.json`; anchor.click();
    URL.revokeObjectURL(url);
  };
  if (!files?.length) return <p className="hint">Для экспорта пока недостаточно подходящих измерений, либо история ещё читается.</p>;
  return <section aria-label="Поделиться измерениями">
    <button className="btn" onClick={() => setSource(`anonymous-${crypto.randomUUID()}`)}>Подготовить экспорт измерений</button>
    {shown && <>
      <p>Проверьте файл целиком. Здесь нет текстов дел, проектов, путей и аккаунтов. Ничего не отправляется автоматически. Открытие GitHub передаст ему содержимое файла; PR вы создадите сами.</p>
      <label>Модель{" "}<select value={selected} onChange={event => setSelected(Number(event.target.value))}>
        {files.map((item, index) => <option key={`${item.provider}/${item.model}`} value={index}>{item.provider}/{item.model}</option>)}
      </select></label>
      <pre style={{ overflow: "auto", maxHeight: "24rem" }}>{text}</pre>
      <button className="btn" onClick={download}>Скачать файл</button>{" "}
      <a className="btn" href={githubLink(shown, text)} target="_blank" rel="noreferrer">Открыть файл на GitHub и создать PR</a>{" "}
      <a href="https://github.com/megamen32/agent-herder/blob/main/docs/model-figures.md" target="_blank" rel="noreferrer">Как отправить вручную</a>
    </>}
  </section>;
}
