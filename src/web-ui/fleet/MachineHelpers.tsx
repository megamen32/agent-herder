import {useEffect, useState} from 'react';

type Helper = {
  id: string;
  label: string;
  configured: boolean;
  enabled: boolean | null;
  active: boolean | null;
  lastRun: string | null;
  lastResult: string | null;
  fault: string | null;
};

const helpersUrl = '/api/fleet/helpers';

async function loadHelpers(signal?: AbortSignal): Promise<Helper[]> {
  const response = await fetch(helpersUrl, {cache: 'no-store', signal});
  if (!response.ok) throw new Error('Не удалось прочитать список помощников.');
  return await response.json();
}

function faultLabel(code: string): string {
  switch (code) {
    case 'unit_unavailable': return 'Нет данных от systemd';
    case 'condition_failed': return 'Не выполнено условие запуска';
    case 'not_running': return 'Включён, но не работает';
    case 'exit-code': return 'Завершился с ошибкой';
    case 'timeout': return 'Превышено время работы';
    default: return `Ошибка systemd: ${code}`;
  }
}

export function MachineHelpers() {
  const [rows, setRows] = useState<Helper[] | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState('');

  useEffect(() => {
    const controller = new AbortController();
    loadHelpers(controller.signal).then(setRows, () => {
      if (!controller.signal.aborted) setError('Не удалось прочитать состояние помощников.');
    });
    return () => controller.abort();
  }, []);

  async function refresh() {
    setPending('');
    setError('');
    try {
      setRows(await loadHelpers(AbortSignal.timeout(15_000)));
    } catch {
      setError('Не удалось обновить состояние помощников.');
    } finally {
      setPending(null);
    }
  }

  async function change(row: Helper) {
    if (pending !== null || row.enabled === null) return;
    const enabled = !row.enabled;
    setPending(row.id);
    setError('');
    try {
      const response = await fetch(`${helpersUrl}/${encodeURIComponent(row.id)}`, {
        method: 'PUT',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({enabled}),
        signal: AbortSignal.timeout(65_000),
      });
      if (response.ok || (response.status === 409 && response.headers.get('content-type')?.includes('application/json'))) {
        const actual: Helper = await response.json();
        setRows(previous => previous?.map(item => item.id === actual.id ? actual : item) ?? null);
        if (!response.ok) setError('Не удалось применить переключение. Показано состояние по ответу systemd.');
      } else {
        throw new Error();
      }
    } catch {
      // A failed reply does not establish that the action had no effect. Read
      // again instead of automatically resending the mutation.
      try {
        setRows(await loadHelpers(AbortSignal.timeout(15_000)));
        setError('Не получено подтверждение переключения. Состояние перечитано.');
      } catch {
        setRows(null);
        setError('Не удалось проверить переключение. Обновите список перед новой попыткой.');
      }
    } finally {
      setPending(null);
    }
  }

  return <section className="fleet-chats" aria-label="Помощники на этой машине">
    <div className="fleet-chats-head">
      <h2 className="section-title">Помощники на машине этого сайта</h2>
      <button type="button" className="btn" onClick={refresh} disabled={pending !== null}>Обновить</button>
    </div>
    {error && <p className="notice bad" role="alert">{error}</p>}
    {!rows ? !error && <p className="hint" role="status">Читаю состояние помощников…</p> :
      rows.length === 0 ? <p className="hint">Нет помощников, установленных Пастухом.</p> :
      <ul className="rows">
        {rows.map(row => <li key={row.id} className="fleet-machine">
          <div className="row-top">
            <strong>{row.label}</strong>
            {row.enabled === null ? <span>Состояние неизвестно</span> :
              <button type="button" className="btn" role="switch" aria-checked={row.enabled}
                aria-label={row.label}
                disabled={pending !== null || (!row.configured && !row.enabled)}
                onClick={() => change(row)}>
                {pending === row.id ? 'Проверяю…' : row.enabled ? 'Включён' : 'Выключен'}
              </button>}
          </div>
          <div className="row-sub">
            Последний запуск: {row.lastRun ?? 'нет данных'}
            {row.active && ' · Работает сейчас'}
            {row.lastResult === 'success' && ' · Успешно'}
            {!row.configured && ' · Требуется настройка'}
          </div>
          {row.fault && <div className="row-sub">{faultLabel(row.fault)}</div>}
        </li>)}
      </ul>}
  </section>;
}
