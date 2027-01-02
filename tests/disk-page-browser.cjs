// Run from the checkout root with Playwright on NODE_PATH. Fixtures only.
const { chromium } = require('playwright');
const assert = require('node:assert/strict');
const path = require('node:path');
const { mkdtemp, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const { test } = require('node:test');

const measured = { root: '/', hours_ago: 6, unreadable_folders: 0, free_bytes: 192 * 2 ** 30 };
const item = (path, gib, idle_days, dir) => ({ path, gib, idle_days, dir });
const rootChildren = [
  item('/workspace', 80 / 1024, 0, true), item('/target', 55 / 1024, 12, true),
  item('/family-video.mp4', 40 / 1024, 30, false), item('/.cache', 35 / 1024, 4, true),
  item('/backup.tar', 25 / 1024, 21, false), item('/worktrees', 20 / 1024, 2, true),
];
const folders = {
  '/': { path: '/', gib: 280 / 1024, children: rootChildren, other_gib: 25 / 1024 },
  '/workspace': { path: '/workspace', gib: 80 / 1024, children: [
    item('/workspace/film.mov', 32 / 1024, 1, null), item('/workspace/photos', 40 / 1024, 1, null),
  ], other_gib: 8 / 1024 },
  '/workspace/photos': { path: '/workspace/photos', gib: 40 / 1024, children: [
    item('/workspace/photos/film.mov', 32 / 1024, 6, null),
  ], other_gib: 8 / 1024 },
};

const macMovies = '/Volumes/Archive/Movies';
const macFilm = macMovies + '/film.mov';
const macArchive = { ...measured, root: '/Volumes/Archive', free_bytes: null };

test('disks: navigation, safe copy marks, and receipt recovery', async () => {
  const cacheDir = await mkdtemp(path.join(tmpdir(), 'disk-page-browser-'));
  let browser, server;
  try {
    server = await (await import('vite')).createServer({
      configFile: 'vite.config.ts', cacheDir, server: { host: '127.0.0.1', port: 0, hmr: false, watch: null },
      // The unbundled dev entry imports the server-only digest via a shared type module.
      // Production tree-shakes it. The disk screen must never call the fixture.
      plugins: [{
        name: 'disk-browser-fixture', enforce: 'pre',
        resolveId: id => id === 'node:crypto' ? '\0disk-fixture-crypto' : null,
        load: id => id === '\0disk-fixture-crypto'
          ? 'export const createHash = () => { throw new Error("Unexpected server digest in the browser") }'
          : null,
      }],
    });
    await server.listen();
    browser = await chromium.launch({ executablePath: process.env.CHROME });
    for (const [width, height] of [[1440, 900], [390, 844]]) {
      for (const theme of ['dark', 'light']) {
        const page = await browser.newPage({ viewport: { width, height } });
        await page.addInitScript(theme => localStorage.setItem('agent-herder.theme', theme), theme);
        page.setDefaultTimeout(9500);
        const requests = [], writes = [], comparisons = [], receiptReads = [];
        let batch, macAvailable = true;
        const proposal = { host: 'server-100', path: '/target',
          reason: 'Эта сборка осталась от старой версии.', advice: 'Проверьте, нужна ли она для отката.' };
        const missingProposal = { host: 'server-100', path: '/workspace/photos/short.txt',
          reason: 'Проверьте старую заметку.', advice: 'В снимке могут отсутствовать мелкие файлы.' };
        await page.route('**/api/**', route => {
          const req = route.request(), url = new URL(req.url());
          if (url.pathname === '/api/disks/review') {
            if (req.method() === 'PUT') {
              batch = req.postDataJSON();
              writes.push(batch);
              assert.equal(batch.host, 'server-100');
              assert.match(batch.id, /^[0-9a-f-]{36}$/);
              assert.deepEqual(batch.decisions, [
                { path: '/workspace/film.mov', action: 'keep' },
                { path: '/workspace/photos/film.mov', action: 'remove' },
                { path: '/target', action: 'keep' }, { path: '/worktrees', action: 'move' },
                { path: '/backup.tar', action: 'remove' },
              ]);
              // Commit succeeded but the browser got no receipt from the write.
              return route.fulfill({ status: 503, json: { error: 'disk_review_unavailable' } });
            }
            const receiptId = url.searchParams.get('receipt');
            if (receiptId) receiptReads.push(receiptId);
            const saved = batch && url.searchParams.get('host') === batch.host ? batch : undefined;
            return route.fulfill({ json: {
              proposals: saved || url.searchParams.get('host') !== 'server-100' ? [] : [proposal, missingProposal],
              batches: saved ? [saved] : [],
              receipt: receiptId && saved?.id === receiptId ? saved : null,
            } });
          }
          if (url.pathname === '/api/disks/copies') {
            assert.equal(req.method(), 'POST');
            const { scopes } = req.postDataJSON();
            comparisons.push(scopes);
            return route.fulfill({ json: {
              scopes: scopes.map(scope => ({ ...scope, status: 'complete' })),
              groups: scopes.length === 2 ? [{ bytes_per_file: 32 * 2 ** 20, can_plan: false, members: [
                { host: 'server-100', paths: ['/workspace/film.mov'] },
                { host: 'mac-mini', paths: [macFilm] },
              ] }] : [{ bytes_per_file: 32 * 2 ** 20, can_plan: true, members: [
                { host: 'server-100', paths: ['/workspace/film.mov'] },
                { host: 'server-100', paths: ['/workspace/photos/film.mov'] },
              ] }, { bytes_per_file: 32 * 2 ** 20, can_plan: false, members: [
                { host: 'server-100', paths: ['/workspace/camera.mov'] },
                { host: 'server-100', paths: ['/workspace/photos/camera.mov'] },
              ] }],
            } });
          }
          if (url.pathname !== '/api/disks') return route.fulfill({ status: 404, json: { error: 'not_in_fixture' } });
          const host = url.searchParams.get('host'), folder = url.searchParams.get('path');
          requests.push([req.method(), host, folder]);
          if (host === 'mac-mini') {
            if (!macAvailable) return route.fulfill({ json: { host, disks: [] } });
            if (!folder) return route.fulfill({ json: { host, disks: [{ measured }, { measured: macArchive }] } });
            if (folder === '/') return route.fulfill({ json: { host, measured, folder: {
              path: '/', gib: 0, other_gib: 0, children: [],
            } } });
            if (folder === macArchive.root) return route.fulfill({ json: { host, measured: macArchive, folder: {
              path: folder, gib: 32 / 1024, other_gib: 0, children: [item(macMovies, 32 / 1024, 2, true)],
            } } });
            assert.equal(folder, macMovies, 'open the mounted disk, not the machine root');
            return route.fulfill({ json: { host, measured: macArchive, folder: {
              path: macMovies, gib: 32 / 1024, other_gib: 0, children: [item(macFilm, 32 / 1024, 2, null)],
            } } });
          }
          assert.equal(host, 'server-100');
          if (folder) return route.fulfill({ json: { host, measured, folder: folders[folder] } });
          return route.fulfill({ json: { host, disks: [{ measured, rubbish: { groups: [
            { kind: 'archive', items: [rootChildren[4]] },
            { kind: 'build_output', items: [rootChildren[1]] },
          ], in_use_gib: 25 / 1024, unsaved_work: [rootChildren[5]] } }] } });
        });

        const faults = [];
        page.on('pageerror', error => faults.push(String(error)));
        page.on('console', message => { if (message.type() === 'error') faults.push(message.text()); });
        page.on('response', response => { if (response.status() >= 500) faults.push(`${response.status()} ${response.url()}`); });
        const navigation = await page.goto(new URL('/disks', server.resolvedUrls.local[0]).href);
        await page.getByText('Удаление файлов пока недоступно. Отметки не меняют файлы.', { exact: true }).waitFor();
        assert.equal(navigation.status(), 200);
        await page.getByRole('heading', { name: 'Диски', exact: true }).waitFor().catch(async error => {
          throw new Error(`${error.message}\n${faults.join('\n')}\n${(await page.locator('body').innerText()).slice(0, 1000)}`);
        });
        const list = page.getByRole('region', { name: 'Содержимое папки' });
        const map = page.getByRole('region', { name: 'Карта размеров' });
        const row = list.getByRole('button', { name: /workspace/ });
        const tile = map.getByRole('button', { name: /workspace/ });
        const warnings = page.getByRole('complementary', { name: 'Предупреждения по снимку' });
        await warnings.getByText('25 МиБ занимали файлы и папки, которые использовались на момент снимка.').waitFor({ timeout: 5000 });
        await warnings.getByText('Git: есть работа, которую можно потерять').click();
        await warnings.getByText('/worktrees', { exact: true }).waitFor();
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        if (process.env.DISK_PICTURES) {
          await warnings.evaluate(element => element.scrollIntoView({ block: 'center' }));
          await page.screenshot({ path: path.join(process.env.DISK_PICTURES, `${width}-warnings-${theme}.png`) });
        }
        await warnings.getByText('Git: есть работа, которую можно потерять').click();
        await row.waitFor().catch(async error => {
          throw new Error(`${error.message}\n${faults.join('\n')}\n${JSON.stringify(requests)}\n${(await page.locator('body').innerText()).slice(0, 1700)}`);
        });
        assert.equal(await page.locator('html').getAttribute('data-theme'), theme);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        assert.match(await page.getByText('Свободно', { exact: true }).locator('..').innerText(), /192/);
        if (width === 390) assert.ok((await list.boundingBox()).y < (await map.boundingBox()).y);
        await map.getByRole('button', { name: /target/ }).click();
        assert.equal(await list.getByRole('button', { name: /target/ }).getAttribute('aria-pressed'), 'true');
        await row.click();
        assert.equal(await tile.getAttribute('aria-pressed'), 'true');
        // Resize evidence uses only this fixture. Do not copy real host paths into a PR.
        if (process.env.DISK_PICTURES) {
          await page.evaluate(() => document.querySelector('.page-disks').scrollTo(0, 0));
          await page.screenshot({ path: path.join(process.env.DISK_PICTURES, `${width}-${theme}.png`) });
          if (width === 390) {
            await map.evaluate(element => element.scrollIntoView({ block: 'center' }));
            await page.screenshot({ path: path.join(process.env.DISK_PICTURES, `390-map-${theme}.png`) });
          }
        }
        await list.getByRole('button', { name: /target/ }).click();
        await page.getByRole('region', { name: 'Предложения агентов' }).getByLabel('Решение для target').selectOption('keep');
        await row.press('ArrowRight');
        await list.getByRole('button', { name: /photos/ }).waitFor();
        const copies = page.getByRole('region', { name: 'Копии файлов' });
        assert.deepEqual(comparisons, [], 'browsing never hashes files');
        const machine = page.getByLabel('Машина', { exact: true });
        await machine.selectOption('mac-mini');
        await page.getByLabel('Диск', { exact: true }).selectOption(macArchive.root);
        const movies = list.getByRole('button', { name: /Movies/ });
        await movies.click();
        await page.getByRole('button', { name: 'Открыть папку' }).click();
        await list.getByRole('button', { name: /film.mov/ }).waitFor();
        await copies.getByRole('button', { name: 'Запомнить эту папку' }).click();
        await copies.getByText('Откройте другую папку для сравнения.').waitFor();
        assert.equal(await copies.getByRole('button', { name: 'Сравнить копии файлов' }).isDisabled(), true);
        await machine.selectOption('server-100');
        await row.press('ArrowRight');
        await list.getByRole('button', { name: /photos/ }).waitFor();
        await copies.getByText(macMovies, { exact: true }).waitFor();
        assert.deepEqual(comparisons, [], 'pinning a folder and switching machines never hashes files');
        assert.deepEqual(writes, [], 'remembering a folder is not a cleanup decision');
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        const compare = copies.getByRole('button', { name: 'Сравнить копии файлов' });
        if (process.env.DISK_PICK_PICTURES) {
          await compare.evaluate(element => element.closest('section').scrollIntoView({ block: 'center' }));
          await page.screenshot({ path: path.join(process.env.DISK_PICK_PICTURES, `${width}-pick-comparison-${theme}.png`) });
        }
        await compare.click();
        await copies.locator('.disk-copy-members').getByText(macFilm, { exact: true }).waitFor();
        await copies.getByText('Освобождаемое место не подтверждено.').waitFor();
        await list.getByRole('button', { name: /film.mov.*Копия/ }).waitFor();
        await map.getByRole('button', { name: /film.mov.*Копия/ }).waitFor();
        assert.deepEqual(comparisons, [[
          { host: 'server-100', path: '/workspace' }, { host: 'mac-mini', path: macMovies },
        ]]);
        assert.equal(await copies.getByRole('button', { name: 'Отметить копии к удалению' }).count(), 0);
        const remoteLink = copies.getByRole('button', { name: new RegExp('^Показать в списке: ' + macFilm) });
        await remoteLink.click();
        const macRow = list.getByRole('button', { name: /film.mov.*Копия/ });
        await macRow.waitFor();
        assert.equal(await page.getByLabel('Машина', { exact: true }).inputValue(), 'mac-mini');
        assert.equal(await page.getByLabel('Диск', { exact: true }).inputValue(), macArchive.root);
        assert.equal(await macRow.getAttribute('aria-pressed'), 'true');
        assert.equal(await map.getByRole('button', { name: /film.mov.*Копия/ }).getAttribute('aria-pressed'), 'true');
        assert.equal(await page.getByRole('button', { name: 'Открыть папку' }).isDisabled(), true);
        await copies.getByRole('button', { name: /^Показать в списке: \/workspace\/film.mov/ }).click();
        await list.getByRole('button', { name: /photos/ }).waitFor();
        const savedDraft = page.getByRole('region', { name: 'Решения по очистке' }).getByLabel('Решение для target');
        assert.equal(await savedDraft.inputValue(), 'keep', 'a trip to the backup must not discard unsaved marks');
        await savedDraft.selectOption('');
        assert.equal(comparisons.length, 1, 'opening either copy does not repeat the comparison');
        assert.deepEqual(writes, [], 'inspecting the backup cannot write a decision');
        if (process.env.DISK_PICTURES) {
          await remoteLink.evaluate(element => element.scrollIntoView({ block: 'center' }));
          await page.screenshot({ path: path.join(process.env.DISK_PICTURES, `${width}-copies-between-machines-${theme}.png`) });
        }
        macAvailable = false;
        await remoteLink.click();
        await page.getByText('Для этой машины пока нет данных о размерах папок.').waitFor();
        await copies.getByRole('button', { name: /^Показать в списке: \/workspace\/film.mov/ }).click();
        await list.getByRole('button', { name: /photos/ }).waitFor();
        assert.equal(comparisons.length, 1, 'a missing snapshot leaves the comparison and its return link available');
        // Find local copies and choose the working file explicitly.
        await copies.getByRole('button', { name: 'Снять выбор папки' }).click();
        await copies.getByRole('button', { name: 'Найти копии' }).click();
        await copies.getByText('/workspace/photos/camera.mov', { exact: true }).waitFor();
        await list.getByRole('button', { name: /photos.*Есть копии/ }).waitFor();
        await map.getByRole('button', { name: /photos.*Есть копии/ }).waitFor();
        const showCopy = file => copies.getByRole('button', { name: `Показать в списке: ${file}`, exact: true });
        await showCopy('/workspace/photos/film.mov').click();
        const nestedCopy = list.getByRole('button', { name: /film.mov.*Копия/ });
        await nestedCopy.waitFor();
        assert.equal(await nestedCopy.getAttribute('aria-pressed'), 'true');
        assert.equal(await nestedCopy.evaluate(element => element === document.activeElement), true);
        assert.equal(await map.getByRole('button', { name: /film.mov.*Копия/ }).getAttribute('aria-pressed'), 'true');
        await showCopy('/workspace/photos/camera.mov').click();
        await page.getByText('В этой папке файла нет в снимке.', { exact: true }).waitFor();
        await showCopy('/workspace/film.mov').click();
        await list.getByRole('button', { name: /photos.*Есть копии/ }).waitFor();
        assert.equal(comparisons.length, 2, 'following a result never starts a new comparison');
        const proposals = page.getByRole('region', { name: 'Предложения агентов' });
        await proposals.getByText(proposal.reason).waitFor();
        const showProposal = file => proposals.getByRole('button', { name: `Показать в списке: ${file}`, exact: true });
        if (process.env.DISK_PROPOSAL_PICTURES) {
          await proposals.evaluate(element => element.scrollIntoView({ block: 'center' }));
          await page.screenshot({ path: path.join(process.env.DISK_PROPOSAL_PICTURES, `${width}-proposals-${theme}.png`) });
        }
        await showProposal(missingProposal.path).click();
        await list.getByText('В этой папке нет предложенного пути в снимке.', { exact: true }).waitFor();
        assert.equal(await list.getByRole('button', { pressed: true }).count(), 0);
        await showProposal(proposal.path).click();
        const proposalRow = list.getByRole('button', { name: /target/ });
        await proposalRow.waitFor();
        assert.equal(await proposalRow.getAttribute('aria-pressed'), 'true');
        assert.equal(await proposalRow.evaluate(element => element === document.activeElement), true);
        assert.equal(await map.getByRole('button', { name: /target/ }).getAttribute('aria-pressed'), 'true');
        assert.equal(await proposals.getByLabel('Решение для target').inputValue(), '');
        assert.deepEqual(writes, [], 'inspecting a proposal makes no decision and never writes');
        assert.equal(comparisons.length, 2, 'inspecting a proposal does not recompute the comparison');
        await showCopy('/workspace/film.mov').click();
        await list.getByRole('button', { name: /photos.*Есть копии/ }).waitFor();
        const markCopies = copies.getByRole('button', { name: 'Отметить копии к удалению' });
        assert.equal(await markCopies.count(), 1, 'a possible backup does not get the bulk action');
        assert.equal(await markCopies.isDisabled(), true, 'the owner must choose which copy to keep');
        await copies.getByLabel('Какой файл оставить').selectOption('/workspace/film.mov');
        await markCopies.click();
        const copyDecisions = page.getByRole('region', { name: 'Решения по очистке' });
        await copyDecisions.getByText('Отмечено: 2').waitFor();
        const keepCopy = copyDecisions.getByLabel('Решение для film.mov').nth(0);
        const removeCopy = copyDecisions.getByLabel('Решение для film.mov').nth(1);
        assert.equal(await keepCopy.inputValue(), 'keep');
        assert.equal(await keepCopy.isDisabled(), true);
        assert.equal(await removeCopy.inputValue(), 'remove');
        assert.deepEqual(writes, [], 'marking copies never writes');
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        await list.getByRole('button', { name: /photos/ }).press('ArrowLeft');
        await row.waitFor();
        await row.click();
        assert.equal(await page.getByLabel('Решение для workspace', { exact: true })
          .locator('option[value="remove"]').isDisabled(), true, 'a parent cannot remove the kept file');
        await copyDecisions.getByRole('button', { name: 'Отменить отметки копий' }).click();
        await copyDecisions.getByText('Выберите файл или папку', { exact: false }).waitFor();
        assert.equal(await page.getByLabel('Решение для workspace', { exact: true })
          .locator('option[value="remove"]').isDisabled(), false);
        await row.press('ArrowRight');
        await list.getByRole('button', { name: /photos/ }).waitFor();
        await copies.getByRole('button', { name: 'Найти копии' }).click();
        await copies.getByLabel('Какой файл оставить').selectOption('/workspace/film.mov');
        await markCopies.click();
        if (process.env.DISK_PICTURES) {
          await markCopies.evaluate(element => element.scrollIntoView({ block: 'center' }));
          await page.screenshot({ path: path.join(process.env.DISK_PICTURES, `${width}-copies-${theme}.png`) });
        }
        await list.getByRole('button', { name: /photos/ }).press('ArrowLeft');
        await row.waitFor();
        assert.ok(requests.some(r => r[2] === '/workspace'));
        assert.ok(requests.every(r => r[0] === 'GET'));
        const review = page.getByRole('region', { name: 'Предложения агентов' });
        await review.getByText(proposal.reason).waitFor();
        await review.getByText(proposal.advice).waitFor();
        await review.getByLabel('Решение для target').selectOption('keep');
        await list.getByRole('button', { name: /worktrees/ }).click();
        await page.getByLabel('Решение для worktrees', { exact: true }).selectOption('move');
        await list.getByRole('button', { name: /backup.tar/ }).click();
        await page.getByLabel('Решение для backup.tar', { exact: true }).selectOption('remove');
        const decisions = page.getByRole('region', { name: 'Решения по очистке' });
        await decisions.getByText('Отмечено: 5').waitFor();
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        const backupDecision = decisions.getByLabel('Решение для backup.tar', { exact: true });
        await decisions.getByText('Удалить: 25 МиБ по снимку. Без размера: 1.').waitFor();
        await backupDecision.selectOption('keep');
        await decisions.getByText('Удалить: размер неизвестен. Без размера: 1.').waitFor();
        await backupDecision.selectOption('remove');
        await decisions.getByText('Удалить: 25 МиБ по снимку. Без размера: 1.').waitFor();
        await decisions.getByText('Перенести: 20 МиБ по снимку.').waitFor();
        await decisions.getByText('Сколько места освободится, пока неизвестно.').waitFor();
        assert.deepEqual(writes, [], 'selecting an action never writes');
        if (process.env.DISK_PICTURES) {
          await decisions.evaluate(element => {
            element.scrollIntoView({ block: 'start' });
            window.scrollBy(0, -72);
          });
          await page.screenshot({ path: path.join(process.env.DISK_PICTURES, [width, 'review', theme].join('-') + '.png') });
        }
        await decisions.getByRole('button', { name: 'Сохранить решения' }).click();
        await decisions.getByText('Решения сохранены. Файлы не изменились.').waitFor();
        assert.equal(writes.length, 1, 'read back a lost reply instead of sending again');
        assert.deepEqual(receiptReads, [batch.id]);
        await review.getByText('Нет новых предложений.').waitFor();
        await page.reload();
        await review.getByText('Нет новых предложений.').waitFor();
        await decisions.getByText('Последние сохранённые решения').click();
        await decisions.getByText(/Перенести.*не выполнено/).waitFor();
        await decisions.getByText('/workspace/photos/film.mov — Удалить — не выполнено', { exact: true }).waitFor();
        await decisions.getByText('/workspace/film.mov — Оставлено', { exact: true }).waitFor();
        assert.equal(await review.getByText(proposal.reason).count(), 0);
        macAvailable = false;
        await page.getByLabel('Машина', { exact: true }).selectOption('mac-mini');
        await page.getByText('Для этой машины пока нет данных о размерах папок.').waitFor();
        assert.equal(await page.getByRole('button', { name: 'Повторить', exact: true }).count(), 0);
        assert.equal(await list.count(), 0);
        await page.close();
      }
    }
  } finally {
    await browser?.close();
    await server?.close();
    await rm(cacheDir, { recursive: true, force: true });
  }
});

test('disks: pages and old coverage stay honest when a catalog rotates', async () => {
  const cacheDir = await mkdtemp(path.join(tmpdir(), 'disk-page-paging-'));
  let browser, server;
  try {
    server = await (await import('vite')).createServer({
      configFile: 'vite.config.ts', cacheDir, server: { host: '127.0.0.1', port: 0, hmr: false, watch: null },
      plugins: [{
        name: 'disk-paging-fixture', enforce: 'pre',
        resolveId: id => id === 'node:crypto' ? '\0disk-fixture-crypto' : null,
        load: id => id === '\0disk-fixture-crypto'
          ? 'export const createHash = () => { throw new Error("Unexpected server digest in the browser") }'
          : null,
      }],
    });
    await server.listen();
    browser = await chromium.launch({ executablePath: process.env.CHROME });
    const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
    const oldest = { ...measured, hours_ago: 0, oldest_age_seconds: 691200, missing: { mount_boundaries: 1 } };
    const cursor = { started: '1', folder: '/', after_bytes: 1073741824, after_path: '/child-79' };
    const children = Array.from({ length: 80 }, (_, i) => item('/child-' + i, 1, 0, true));
    let rotated = false;
    const calls = [];
    await page.route('**/api/**', route => {
      const req = route.request(), url = new URL(req.url());
      if (url.pathname === '/api/disks/review')
        return route.fulfill({ json: { proposals: [], batches: [], receipt: null } });
      if (url.pathname !== '/api/disks')
        return route.fulfill({ status: 404, json: { error: 'not_in_fixture' } });
      assert.equal(req.method(), 'GET');
      const host = url.searchParams.get('host'), folder = url.searchParams.get('path');
      if (!folder) return route.fulfill({ json: { host, disks: [{ measured: oldest }] } });
      assert.equal(folder, '/');
      const token = url.searchParams.get('cursor');
      calls.push(token);
      if (token) {
        assert.deepEqual(JSON.parse(token), cursor);
        if (rotated) return route.fulfill({ status: 409, json: { error: 'disk_snapshot_changed' } });
        return route.fulfill({ json: { host, measured: oldest, folder: {
          path: '/', gib: 82, other_gib: 81, next_cursor: null, children: [item('/last-file', 1, 0, false)],
        } } });
      }
      return route.fulfill({ json: { host, measured: oldest, folder: rotated
        ? { path: '/', gib: 1, other_gib: 0, children: [item('/fresh', 1, 0, true)] }
        : { path: '/', gib: 82, other_gib: 2, next_cursor: cursor, children },
      } });
    });
    await page.goto(new URL('/disks', server.resolvedUrls.local[0]).href);
    const list = page.getByRole('region', { name: 'Содержимое папки' });
    await list.getByRole('button', { name: 'Загрузить ещё' }).click();
    await list.getByRole('button', { name: /last-file/ }).click();
    assert.equal(await list.locator('li').count(), 81);
    assert.equal(await page.getByRole('button', { name: 'Открыть папку' }).isDisabled(), true);
    await page.getByText('Старейшие данные: 192 ч назад').waitFor();
    await page.getByText('Пропущено границ других файловых систем: 1.').waitFor();
    assert.deepEqual(calls, [null, JSON.stringify(cursor)]);
    await page.reload();
    await list.getByRole('button', { name: 'Загрузить ещё' }).waitFor();
    rotated = true;
    await list.getByRole('button', { name: 'Загрузить ещё' }).click();
    await page.getByText('Снимок изменился. Открыта первая страница нового снимка.').waitFor();
    await list.getByRole('button', { name: /fresh/ }).waitFor();
    assert.equal(await list.locator('li').count(), 1);
    assert.equal(await list.getByRole('button', { name: 'Загрузить ещё' }).count(), 0);
    await page.getByText('Удаление файлов пока недоступно. Отметки не меняют файлы.', { exact: true }).waitFor();
    assert.deepEqual(calls.slice(-3), [null, JSON.stringify(cursor), null]);
  } finally {
    await browser?.close();
    await server?.close();
    await rm(cacheDir, { recursive: true, force: true });
  }
});
