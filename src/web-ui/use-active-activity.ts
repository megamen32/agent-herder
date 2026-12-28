import {useEffect, useRef, useState} from 'react';
import {parseActiveActivity, type ActiveActivitySnapshot} from './active-activity.js';

/** The answer of the activity inventory of the herder. */
export const ACTIVE_ACTIVITY_ENDPOINT = '/api/sessions/active';
/** The inventory of the activity is refreshed as often as the list of sessions. */
export const ACTIVE_ACTIVITY_REFRESH_MS = 15_000;

export type ActiveActivityState = {
  snapshot: ActiveActivitySnapshot;
  error: string;
};

const emptySnapshot = (): ActiveActivitySnapshot => ({
  rows: [], confirmed: [], activeCount: 0, runningCount: 0, waitingCount: 0, partial: false, fetchedAt: '',
});

/**
 * Read the confirmed activity of the fleet while the panel is open.
 *
 * The answer is optional: when the inventory cannot be read, the panel keeps the
 * catalog it has and says that the activity is unavailable. A failed read never
 * turns a session into a working one.
 */
export function useActiveActivity(intervalMs: number = ACTIVE_ACTIVITY_REFRESH_MS): ActiveActivityState {
  const [state, setState] = useState<ActiveActivityState>({snapshot: emptySnapshot(), error: ''});
  const run = useRef(0);
  useEffect(() => {
    const abort = new AbortController();
    let stopped = false;
    const load = async () => {
      const id = ++run.current;
      try {
        const response = await fetch(ACTIVE_ACTIVITY_ENDPOINT, {
          credentials: 'same-origin', cache: 'no-store',
          signal: AbortSignal.any([abort.signal, AbortSignal.timeout(15_000)]),
        });
        if (!response.ok) throw new Error('activity_unavailable');
        const snapshot = parseActiveActivity(await response.json());
        if (stopped || id !== run.current) return;
        setState(current => ({...current, snapshot, error: ''}));
      } catch {
        if (stopped) return;
        setState(current => ({...current, error: 'Активность сессий сейчас недоступна.'}));
      }
    };
    void load();
    const timer = setInterval(() => { if (!document.hidden) void load(); }, intervalMs);
    return () => { stopped = true; abort.abort(); clearInterval(timer); };
  }, [intervalMs]);
  return state;
}
