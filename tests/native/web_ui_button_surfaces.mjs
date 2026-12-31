// Run against the Vite bundle, without a Herder instance or real accounts.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://herder-buttons-fixture.test';
const screenshots = process.env.BUTTON_SCREENSHOTS;
const before = process.env.BUTTON_AUDIT_ONLY === '1';
const index = await fs.readFile(path.join(root, 'index.html'));
const navSource = await fs.readFile('src/web-ui/codex-navigation.tsx', 'utf8');
const routes = Object.fromEntries([...navSource.split('export const PAGE_PATHS = {')[1].split('} as const')[0]
  .matchAll(/^\s*"?([\w-]+)"?: "(\/[^"]*)",$/gm)].map(([, id, url]) => [id, url]));
assert.ok(Object.keys(routes).length >= 17, 'navigation routes were not found');

const now = '2026-12-31T00:00:00Z';
const hostId = 'fixture-machine';
const session = { id: 'fixture-chat', harness: 'codex', hostId, title: 'План на январь', cwd: '/fixture', status: 'idle', messageCount: 1, meta: {} };
const workflow = { name: 'weekly-review', source: 'phase("Review");', revision: 1, updated_at_ms: Date.parse(now) };
const machine = { hostId, label: 'Тестовая машина', state: 'ready', createHarnesses: ['codex'] };
const fleetChat = { key: 'fixture-chat', title: session.title, status: session.status,
  address: { hostId, harness: session.harness, nativeSessionId: session.id } };
const empty = { sessions: [], jobs: [], hosts: [], machines: [], pages: [], items: [], requests: [], choices: [],
  projects: [], adapters: [], notices: [], overview: [], topics: [], complete: true, total: 0, applied: {} };
const responses = {
  '/api/fleet/hosts': { ...empty, defaultHostId: hostId, scopeKey: 'fixture', hosts: [machine] },
  '/api/fleet/sessions': { ...empty, hosts: [machine], sessions: [fleetChat] },
  '/api/fleet/chats': { ...empty, sessions: [session], total: 1 },
  '/api/sessions': { ...empty, sessions: [session], total: 1 },
  '/api/human-questions': { questions: [{
    id: 'fixture-question', source: 'workflow', status: 'pending', kind: 'user', read_only: false,
    title: 'Январский отчёт', session: { hostId, harness: session.harness, nativeSessionId: session.id },
    fields: [{ id: 'format', question: 'Какой формат отчёта выбрать?', multi: false, allow_free_text: true,
      options: [{ label: 'Краткий' }, { label: 'Подробный' }] }],
  }] },
  '/api/jobs': { jobs: [{ id: 'fixture-job', kind: 'fixture', state: 'running', createdAt: now, updatedAt: now }] },
  '/api/scheduled-tasks': { tasks: [], errors: [] },
  '/api/progress': { structuredContent: { tasks: [], topics: [], runs: [] } },
  '/api/unfinished': { sessions: [] },
  '/api/mcp-connection': { url: `${origin}/mcp`, enabled: true, tokens: [] },
  '/api/autopilot/policy': { source: 'default', revision: 'fixture', coverage: '',
    policy: { schemaVersion: 1, enabled: true, harnesses: ['codex'], scope: { mode: 'all_ingress' },
      maxContinuationsPerSession: 4, timeout: { mode: 'hold', delayMs: 120000 },
      card: { includeUserMessage: true, includeAssistantMessage: true, includeReason: true } } },
  '/api/settings/worker-models': { models: {
    sizes: { S: ['Быстрая', 'Основная'] }, places: {}, projects: {} },
  },
  '/api/workflows': { workflows: [workflow] },
  '/api/workflows/weekly-review': { workflow },
  '/api/workflows/weekly-review/graph': { graph: { revision: 1, nodes: [{ id: 'review', kind: 'phase', label: 'Review' }] } },
  '/api/workflow-runs': { runs: [] },
  '/api/workflow-automations': { automations: [] },
  '/api/statistics/activity': JSON.parse(await fs.readFile(new URL('../fixtures/activity-statistics.json', import.meta.url))),
};

const browser = await chromium.launch({ executablePath: process.env.HERDER_FIXTURE_CHROMIUM });
const audit = new Map();
let checked = 0, buttons = 0;
const ratios = new Map();
try {
  for (const [width, height] of [[1440, 900], [390, 844]]) for (const theme of ['dark', 'light']) {
    const context = await browser.newContext({ viewport: { width, height }, serviceWorkers: 'block', reducedMotion: 'reduce' });
    try {
      await context.addInitScript(theme => {
        if (window === window.top) localStorage.setItem('agent-herder.theme', theme);
        window.EventSource = class { close() {} };
      }, theme);
      await context.route('**/*', route => {
        const url = new URL(route.request().url()), pathname = url.pathname;
        if (url.origin !== origin || route.request().method() !== 'GET') return route.abort();
        if (Object.values(routes).includes(pathname)) return route.fulfill({ contentType: 'text/html', body: index });
        if (pathname.startsWith('/assets/') || pathname === '/manifest.webmanifest') return route.fulfill({ path: path.join(root, pathname) });
        if (!pathname.startsWith('/api/')) return route.abort();
        if (pathname.endsWith('/details')) return route.fulfill({ json: {
          session, history: { source: 'native', complete: true },
          messages: [{ id: 'hello', role: 'user', timestamp: now, parts: [{ type: 'text', text: 'Подготовь план на январь.' }] }],
        } });
        return route.fulfill(responses[pathname] ? { json: responses[pathname] } : { status: 404, json: { error: 'Данных пока нет' } });
      });
      const page = await context.newPage();
      page.setDefaultTimeout(7500);
      const visit = async (id, url, ready) => {
        await page.goto(origin + url);
        await page.locator(ready).first().waitFor({ timeout: 5000 }).catch(async error => { throw Error(id + ': ' + (await page.locator('body').innerText()).slice(0, 900), { cause: error }); });
        if (id === 'questions') await page.getByText('Какой формат отчёта выбрать?', { exact: true }).waitFor();
        if (id === 'chat') await page.locator('.session-row').first().waitFor();
        if (id === 'chat-open') await page.getByText('Подготовь план на январь.', { exact: true }).waitFor();
        if (id === 'machines') await page.locator('.fleet-chat').first().waitFor();
        if (id === 'autopilot') await page.getByRole('switch', { name: 'Общий автопилот' }).waitFor();
        if (id === 'jobs') await page.locator('.job-open').waitFor();
        if (id === 'statistics') await page.locator('.statistics-tiles .tile, .statistics-tiles article').first().waitFor();
        if (id === 'unfinished') await page.frameLocator('iframe').locator('#modes').waitFor();
        await examine(id);
        if (id === 'workflows') {
          await page.getByRole('button', { name: 'Сценарии', exact: true }).click();
          await page.getByRole('button', { name: 'weekly review', exact: true }).click();
          await page.locator('.wf-technical > summary').click();
          await page.getByRole('button', { name: 'Сохранить', exact: true }).waitFor();
          await examine('workflow-editor');
        }
        if (id === 'settings') {
          await page.getByRole('tab', { name: 'Подключение' }).click();
          await page.getByRole('region', { name: 'Подключение MCP' }).waitFor();
          await examine('connection');
        }
      };
      const examine = async id => {
        await page.mouse.move(width - 1, 0);
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        let pageButtons = 0;
        for (const frame of page.frames()) {
          const result = await frame.evaluate(() => {
            const canvas = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
            const pixel = color => {
              canvas.clearRect(0, 0, 1, 1);
              canvas.fillStyle = color;
              canvas.fillRect(0, 0, 1, 1);
              return canvas.getImageData(0, 0, 1, 1).data;
            };
            const hasColor = color => pixel(color)[3] > 0;
            const plain = [];
            let count = 0;
            for (const button of document.querySelectorAll('button, [role=button], input:is([type=button], [type=reset], [type=submit])')) {
              if (!button.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) continue;
              const css = getComputedStyle(button);
              count++;
              const border = ['Top', 'Right', 'Bottom', 'Left'].some(side =>
                parseFloat(css[`border${side}Width`]) > 0 && hasColor(css[`border${side}Color`]));
              if (!hasColor(css.backgroundColor) && css.backgroundImage === 'none' && !border) {
                plain.push(`${button.className || button.tagName}: ${(button.getAttribute('aria-label') || button.textContent).trim().replace(/\s+/g, ' ').slice(0, 65)}`);
              }
            }
            return { plain, count };
          });
          pageButtons += result.count;
          if (!audit.has(id)) audit.set(id, new Set());
          result.plain.forEach(button => audit.get(id).add(button));
        }
        assert.ok(pageButtons > 0, `${id} did not render any buttons`);
        checked++;
        buttons += pageButtons;
        if (screenshots) await page.screenshot({ path: path.join(screenshots, `${id}-${width}-${theme}.png`), animations: 'disabled' });
      };
      for (const [id, url] of Object.entries(routes)) {
        const ready = id === 'chat' ? (width === 390 ? '.sessions-pane' : '.chat-pane') : ['autopilot', 'autocontinue', 'launch-policy'].includes(id)
          ? '.autopilot-settings-overlay' : '.page-scroll h1';
        await visit(id, url, ready);
      }
      if (!before) {
        const sample = await page.evaluate(() => {
          const value = getComputedStyle(document.documentElement);
          const light = token => {
            const hex = value.getPropertyValue(token).trim();
            return [1, 3, 5].reduce((sum, at, i) => {
              const c = parseInt(hex.slice(at, at + 2), 16) / 255;
              return sum + (c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4) * [.2126, .7152, .0722][i];
            }, 0);
          };
          return ['--button-bg', '--button-hover'].map(bg => {
            const [a, b] = [light('--button-ink'), light(bg)].sort((x, y) => y - x);
            return (a + .05) / (b + .05);
          });
        });
        assert.ok(sample.every(ratio => ratio >= 4.5), `${theme}: quiet button contrast ${sample}`);
        ratios.set(theme, sample.map(ratio => ratio.toFixed(2)).join('/'));
        const newChat = page.locator('button.nav-item-new');
        await page.keyboard.press('Tab');
        await newChat.focus();
        const focus = await newChat.evaluate(button => ({
          visible: button.matches(':focus-visible'), outline: getComputedStyle(button).outlineStyle,
          width: parseFloat(getComputedStyle(button).outlineWidth),
        }));
        assert.ok(focus.visible && focus.outline !== 'none' && focus.width >= 2, `Missing keyboard focus at ${width}px: ${JSON.stringify(focus)}`);
      }
      await visit('chat-open', '/#/session/codex%3Afixture-chat?hostId=fixture-machine', '.chat-pane');
      if (width === 390) {
        await page.locator('.nav-menu-toggle').click();
        await page.locator('.chat-menu').waitFor();
        await examine('menu');
      } else {
        await page.locator('.command-trigger').click();
        await page.locator('.command-dialog[open]').waitFor();
        await examine('commands');
      }
    } finally { await context.close(); }
  }
} finally { await browser.close(); }

const failures = [...audit].filter(([, plain]) => plain.size);
for (const [id, plain] of failures) console.log(`${id}\n  ${[...plain].sort().join('\n  ')}`);
console.log(`${Object.keys(routes).length} routes, ${checked} rendered views, ${buttons} visible button instances; ${failures.reduce((n, [, plain]) => n + plain.size, 0)} plain entries by view`);
if (!before) {
  assert.equal(failures.length, 0, 'buttons need a visible background or border before interaction');
  console.log(`Quiet button text contrast at rest/on hover: ${[...ratios].map(([theme, result]) => `${theme} ${result}`).join(', ')}; keyboard focus visible at both widths in both themes`);
}
