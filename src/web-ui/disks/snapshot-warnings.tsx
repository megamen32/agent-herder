import * as React from "react";
import { size, type Disk } from "./model.js";

export function snapshotWarnings(rubbish: Disk["rubbish"]) {
  const active = rubbish?.in_use_gib;
  return {
    active: active != null && Number.isFinite(active) && active > 0
      ? `${size(active)} занимали файлы и папки, которые использовались на момент снимка.` : undefined,
    work: [...new Set(rubbish?.unsaved_work?.map(item => item.path))],
  };
}

export function DiskWarnings({ rubbish }: { rubbish: Disk["rubbish"] }) {
  const { active, work } = snapshotWarnings(rubbish);
  if (!active && !work.length) return null;
  return <aside className="notice wait" aria-label="Предупреждения по снимку">
    {active && <div>{active}</div>}
    {work.length > 0 && <details>
      <summary>Git: есть работа, которую можно потерять</summary>
      <p className="hint">Перед очисткой проверьте, что изменения сохранены и отправлены. Предупреждение взято из снимка.</p>
      <ul className="rows">{work.map(path => <li key={path} className="disk-candidate-path">{path}</li>)}</ul>
    </details>}
  </aside>;
}
