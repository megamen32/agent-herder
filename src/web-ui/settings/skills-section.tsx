import React from "react";

export type SkillRow = {
  name: string;
  harness: string;
  instanceRef: string;
  status: string;
  description?: string | null;
};

export type SkillsView = {
  ok: boolean;
  skills: SkillRow[];
  harnesses: Array<{ id: string; instanceRef: string }>;
};

export function groupSkills(rows: SkillRow[]): Array<{ name: string; description?: string; harnesses: string[]; active: number }> {
  const groups = new Map<string, { name: string; description?: string; harnesses: string[]; active: number }>();
  for (const row of rows) {
    const current = groups.get(row.name) ?? { name: row.name, description: row.description ?? undefined, harnesses: [], active: 0 };
    if (!current.harnesses.includes(row.harness)) current.harnesses.push(row.harness);
    if (row.status === "installed" || row.status === "working") current.active += 1;
    groups.set(row.name, current);
  }
  return [...groups.values()].sort((a, b) => a.name.localeCompare(b.name));
}

export function skillStatusText(active: number, total: number): string {
  if (!total) return "Нет подключённых сред";
  if (!active) return "Выключен везде";
  return "Включён в " + active + " из " + total;
}

async function readSkills(): Promise<SkillsView> {
  const response = await fetch("/api/skills", { headers: { "content-type": "application/json" } });
  const data = await response.json() as SkillsView & { error?: string };
  if (!response.ok) throw new Error(data.error || ("HTTP " + response.status));
  return data;
}

export function SkillsSection(): React.ReactElement {
  const [view, setView] = React.useState<SkillsView | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [notice, setNotice] = React.useState<string | null>(null);

  const reload = React.useCallback(async () => {
    try {
      setView(await readSkills());
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Не удалось прочитать скиллы");
    }
  }, []);

  React.useEffect(() => { void reload(); }, [reload]);

  const disable = async (name: string): Promise<void> => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const response = await fetch("/api/skills", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name }),
      });
      const data = await response.json() as { error?: string };
      if (!response.ok) throw new Error(data.error || ("HTTP " + response.status));
      setNotice("Скилл «" + name + "» выключен во всех доступных средах");
      await reload();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Не удалось выключить скилл");
    } finally {
      setBusy(false);
    }
  };

  const groups = groupSkills(view?.skills ?? []);
  return (
    <section className="herder-settings-block" aria-label="Скиллы">
      <header className="herder-settings-block-head">
        <div>
          <h2>Скиллы</h2>
          <p>Все подключённые скиллы и среды, в которых они работают. Выключение применяется ко всем доступным средам.</p>
        </div>
        <button type="button" className="btn" onClick={() => void reload()} disabled={busy}>Обновить</button>
      </header>
      {error ? <p className="herder-settings-error" role="alert">{error}</p> : null}
      {notice ? <p className="herder-settings-notice" role="status">{notice}</p> : null}
      <div className="table-wrap">
        <table className="herder-settings-table">
          <thead><tr><th>Скилл</th><th>Среды</th><th>Состояние</th><th /></tr></thead>
          <tbody>
            {groups.map((skill) => (
              <tr key={skill.name}>
                <td><strong>{skill.name}</strong>{skill.description ? <small>{skill.description}</small> : null}</td>
                <td>{skill.harnesses.join(", ") || "—"}</td>
                <td>{skillStatusText(skill.active, skill.harnesses.length)}</td>
                <td><button type="button" className="btn btn-danger" onClick={() => void disable(skill.name)} disabled={busy || skill.active === 0}>Выключить везде</button></td>
              </tr>
            ))}
            {!groups.length ? <tr><td colSpan={4}>Подключённых скиллов нет или среды недоступны.</td></tr> : null}
          </tbody>
        </table>
      </div>
    </section>
  );
}
