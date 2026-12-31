import {describe, expect, it} from 'vitest';
import {nextQuickStatus, chatPeriodLabel, chatListTitle, chatRowState, chatFilterSummary, moreChatsLabel, listStillComing, welcomeChats, chatHeadLine, shouldClearSelection} from '../src/web-ui/session-list-quick-filters.js';
import {sessionDetailsErrorText, emptyInspectorText} from '../src/web-ui/session-error-text.js';

describe('chat list: what the page says', () => {
  it('names the period the chip numbers count', () => {
    expect(chatPeriodLabel('recent')).toBe('За сутки');
    expect(chatPeriodLabel('running')).toBe('Сейчас');
    expect(chatPeriodLabel('all')).toBe('За всё время');
  });

  it('never shows a path, an id or nothing as the chat name', () => {
    const row = (title: string, extra: Record<string, unknown> = {}) => ({id: 'ses_d549b6e4affeL9LcorSwkuT4IY', title, ...extra});
    expect(chatListTitle(row('Починить сборку'))).toBe('Починить сборку');
    expect(chatListTitle(row(''))).toBe('Чат без названия');
    expect(chatListTitle(row('ses_d549b6e4affeL9LcorSwkuT4IY'))).toBe('Чат без названия');
    expect(chatListTitle(row('/home/roomhacker/agents-projects/agent-herder'))).toBe('Чат без названия');
    expect(chatListTitle(row('~/projects/site'))).toBe('Чат без названия');
    expect(chatListTitle(row('3f2b9c1e-4a5d-4e6f-8a9b-0c1d2e3f4a5b'))).toBe('Чат без названия');
    expect(chatListTitle(row('', {meta: {activityGoal: 'Перенести сайт на новый сервер и проверить почту после переезда'}})))
      .toBe('Перенести сайт на новый сервер и проверить почту…');
    expect(chatListTitle(row('/srv/app', {lastMessage: 'Сделай отчёт за месяц'}))).toBe('Сделай отчёт за месяц');
  });

  it('shows a dot and a word only when the chat works or waits', () => {
    expect(chatRowState({statusClass: 'running', status: 'running'})).toEqual({tone: 'ok', word: 'Работает'});
    expect(chatRowState({statusClass: 'waiting', status: 'needs_input'})).toEqual({tone: 'wait', word: 'Ждёт ответа'});
    expect(chatRowState({statusClass: 'waiting', status: 'idle', needsPermission: true})).toEqual({tone: 'wait', word: 'Ждёт вашего решения'});
    expect(chatRowState({statusClass: 'idle', status: 'idle'})).toEqual({tone: 'wait', word: 'Ждёт задачи'});
    expect(chatRowState({statusClass: 'stopped', status: 'stopped'})).toBeUndefined();
    expect(chatRowState({statusClass: 'stopped', status: 'unknown'})).toBeUndefined();
    expect(chatRowState({statusClass: 'error', status: 'error'})).toEqual({tone: 'bad', word: 'Ошибка'});
  });

  it('sums up active filters in plain words, without the period and raw ids', () => {
    const settings = {hostId: 'roomhacker-server-100', harness: 'opencode', cwd: '/home/roomhacker/site', project: '', sort: 'activity' as const, showAll: true};
    expect(chatFilterSummary({settings, searchQuery: '', quickStatus: 'all', hosts: [{hostId: 'roomhacker-server-100', label: 'Сервер 100'}]}))
      .toEqual(['Сервер 100', 'OpenCode', 'папка site']);
    expect(chatFilterSummary({settings: {...settings, hostId: '', harness: '', cwd: '', showAll: false, sort: 'title'}, searchQuery: ' отчёт ', quickStatus: 'waiting', hosts: []}))
      .toEqual(['«отчёт»', 'Ждут', 'без завершённых', 'по названию']);
    expect(chatFilterSummary({settings: {...settings, hostId: '', harness: '', cwd: ''}, searchQuery: '', quickStatus: 'all', hosts: []})).toEqual([]);
    const own = {...settings, hostId: '', harness: '', cwd: ''};
    const summary = (startedBy: string) => chatFilterSummary({settings: {...own, startedBy}, searchQuery: '', quickStatus: 'all', hosts: []});
    expect([summary('mine'), summary('agents'), summary('')]).toEqual([[], ['чаты агентов'], []]);
  });

  it('names a chat by its words, not by the folder or the comment before them', () => {
    expect(chatListTitle({id: 'a', title: '/home/me/export/index.md содержит переписку'})).toBe('index.md содержит переписку');
    expect(chatListTitle({id: 'a', title: '/home/me/export/index.md', lastMessage: 'Разобрать переписку'})).toBe('Разобрать переписку');
    expect(chatListTitle({id: 'a', title: '<!-- reply 1 -->', lastMessage: 'Почини вход'})).toBe('Почини вход');
  });

  it('does not call a list empty before any agent has answered', () => {
    const page = {total: 0, warming: false, partial: true, options: {harnesses: [] as string[]}};
    expect(listStillComing(undefined)).toBe(true);
    expect(listStillComing(page)).toBe(true);
    expect(listStillComing({...page, warming: true, partial: false})).toBe(true);
    expect(listStillComing({...page, partial: false})).toBe(false);
    expect(listStillComing({...page, options: {harnesses: ['codex']}})).toBe(false);
    expect(listStillComing({...page, total: 3, warming: true})).toBe(false);
  });

  it('says how many chats are left behind «Показать ещё»', () => {
    expect(moreChatsLabel(100, 2300)).toBe('Показать ещё · осталось 2200');
    expect(moreChatsLabel(100, 100)).toBeUndefined();
    expect(moreChatsLabel(100, undefined)).toBeUndefined();
  });

  it('greets with at most three chats that work or wait now', () => {
    const e = (id: string, status: string) => ({session: {id, harness: 'codex', status}});
    const list = [e('a', 'stopped'), e('b', 'running'), e('c', 'idle'), e('d', 'needs_input'), e('f', 'running')];
    expect(welcomeChats(list).map(x => x.session.id)).toEqual(['b', 'c', 'd']);
    expect(welcomeChats([e('a', 'stopped')])).toEqual([]);
  });

  it('puts state, agent and machine of the open chat in one muted line', () => {
    expect(chatHeadLine({state: 'Работает', agent: 'opencode', machine: 'Сервер 100'})).toBe('Работает · OpenCode · Сервер 100');
    expect(chatHeadLine({state: '', agent: 'codex', machine: ''})).toBe('Codex');
  });

  it('does not open a chat nobody chose', () => {
    expect(shouldClearSelection(undefined, undefined, ['codex:a'])).toBe(false);
    expect(shouldClearSelection('codex:a', undefined, ['codex:a'])).toBe(false);
    expect(shouldClearSelection('codex:a', 'codex:a', [])).toBe(false);
    expect(shouldClearSelection('codex:gone', undefined, ['codex:a'])).toBe(true);
  });

  it('says one plain sentence per problem with what to do, never the raw server code', () => {
    const missing = sessionDetailsErrorText('Session not found');
    expect(missing?.reason).toBe('Этого чата нет на его машине');
    expect(missing?.hint).toMatch(/^Что делать: /);
    const odd = sessionDetailsErrorText('native_queue_unavailable: E42');
    expect(odd?.reason).toBe('Не удалось открыть чат');
    expect(odd?.reason).not.toContain('E42');
    expect(odd?.hint).not.toContain('E42');
    expect(sessionDetailsErrorText('request timed out')?.reason).toBe('Чат не ответил вовремя');
    const busy = sessionDetailsErrorText('node_busy');
    expect(busy?.reason).toBe('Сервер занят');
    expect(busy?.hint).toBe('Нажмите «Повторить», чтобы открыть чат.');
    for (const text of [missing, odd].flatMap(item => [item?.reason, item?.hint])) expect(text).not.toMatch(/сесси|herder/i);
    expect(emptyInspectorText(undefined, undefined)).toBe('Чат не выбран.');
    expect(emptyInspectorText('codex:a', 'Session not found')).not.toContain('Этого чата нет');
  });

  it('turns a state chip off when it is pressed again', () => {
    expect(nextQuickStatus('all', 'working')).toBe('working');
    expect(nextQuickStatus('working', 'waiting')).toBe('waiting');
    expect(nextQuickStatus('waiting', 'waiting')).toBe('all');
  });
});
