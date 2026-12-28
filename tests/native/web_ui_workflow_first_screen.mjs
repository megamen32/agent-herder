// Run from the repository root with BUILD_DIR, PLAYWRIGHT_MODULE and HERDER_FIXTURE_CHROMIUM.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'http://bezharness-fixture.test';
const name = 'lengthy-workflow';
const source = Array.from({length: 65}, (_, i) => 'phase("Stage '+i+'");').join('\n');
const definition = { name, source, revision: 1, updated_at_ms: 1000 };
const otherName = 'second-workflow';
const otherSource = 'phase("Second workflow");';
const other = { ...definition, name: otherName, source: otherSource };
const nodes = Array.from({length: 65}, (_, i) => ({ id: 'phase-'+i, kind:'phase', label:'Stage '+i }));
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
  for (const [width, height] of [[1363,936], [1024,768], [390,844], [314,731]]) {
    const page = await browser.newPage({viewport:{width,height}});
    try {
      await page.route('**/*', async route => {
        const url = new URL(route.request().url()), pathname = url.pathname;
        if (url.origin !== origin || route.request().method() !== 'GET') return route.abort();
        if (pathname === '/') return route.fulfill({ contentType:'text/html', body:await fs.readFile(path.join(root,'index.html')) });
        if (pathname.startsWith('/assets/')) return route.fulfill({ path:path.join(root,pathname) });
        const json = pathname === '/api/workflows' ? {workflows:[definition,other]}
          : pathname === '/api/workflows/'+name ? {workflow:definition}
          : pathname === '/api/workflows/'+name+'/graph' ? {graph:{revision:1,nodes}}
          : pathname === '/api/workflows/'+otherName ? {workflow:other}
          : pathname === '/api/workflows/'+otherName+'/graph' ? {graph:{revision:1,nodes:nodes.slice(0,1)}}
          : pathname === '/api/workflow-runs' ? {runs:[]}
          : pathname === '/api/workflow-automations' ? {automations:[]}
          : pathname === '/api/fleet/chats' || pathname === '/api/sessions' ? {sessions:[],applied:{},total:0}
          : {hosts:[],machines:[],sessions:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]};
        return route.fulfill({json});
      });
      await page.goto(origin+'/?page=workflows');
      assert.equal(await page.locator('textarea').count(),0);
      await page.getByRole('button',{name:'Сценарии'}).click();
      await page.getByRole('button',{name:'lengthy workflow'}).click();
      await page.locator('.wf-technical > summary').click();
      await page.locator('.workflow-diagram-scroll').evaluate(el=>el.scrollIntoView({block:'start'}));
      const code=page.getByRole('textbox',{name:'Код workflow на TypeScript'});
      await page.locator('.workflow-flow').first().waitFor({timeout:8000});
      assert.equal(await code.inputValue(),source);
      const rect=await page.evaluate(()=>{
        const svg=document.querySelector('.workflow-flow');
        const textarea=document.querySelector('.workflow-code-field textarea');
        const viewport=document.querySelector('.workflow-diagram-scroll');
        return {graphTop:svg.getBoundingClientRect().top,codeTop:textarea.getBoundingClientRect().top,
          fullGraphHeight:svg.getBoundingClientRect().height,
          graphHeight:viewport?.clientHeight, wholeWidth:document.documentElement.scrollWidth };
      });
      assert.ok(rect.graphTop<height/2 && rect.codeTop+60<height, JSON.stringify(rect));
      assert.ok(rect.graphHeight>110 && rect.graphHeight<rect.fullGraphHeight, JSON.stringify(rect));
      assert.ok(rect.wholeWidth<=width+1, JSON.stringify(rect));
      await code.fill(source+'\n// unsaved');
      assert.ok((await code.inputValue()).endsWith('// unsaved'));
      if (width === 1363) {
        const picker = page.getByRole('combobox', {name:'Сценарий'});
        let prompted = 0;
        page.once('dialog', async dialog => { prompted++; await dialog.dismiss(); });
        await picker.selectOption(otherName);
        assert.equal(prompted, 1, 'dirty workflow selection must ask before discarding code');
        assert.equal(await picker.inputValue(), name);
        assert.ok((await code.inputValue()).endsWith('// unsaved'));
        page.once('dialog', async dialog => { prompted++; await dialog.accept(); });
        await picker.selectOption(otherName);
        await page.waitForFunction(value => document.querySelector('.workflow-code-field textarea')?.value === value, otherSource);
        assert.equal(prompted, 2);
        await picker.selectOption(name);
        await page.waitForFunction(value => document.querySelector('.workflow-code-field textarea')?.value === value, source);
      }
      console.log(width+'px: diagram at '+Math.round(rect.graphTop)+'px; editable code at '+Math.round(rect.codeTop)+'px; large graph scrolls');
    } finally { await page.close(); }
  }

  {
    const busyOrigin = 'http://bezharness-workflow-busy.test';
    const busyName = 'busy-workflow';
    const busySource = 'phase("Busy workflow");';
    const busyDefinition = { name: busyName, source: busySource, revision: 1, updated_at_ms: 1000 };
    const busyRun = { id: 'busy-run', state: 'running', metadata: { workflow: busyName }, created_at_ms: 1000, updated_at_ms: 2000 };
    const isWorkflowRead = pathname => pathname.startsWith('/api/workflows') || pathname.startsWith('/api/workflow-automations') || pathname.startsWith('/api/workflow-runs');
    const page = await browser.newPage({ viewport: { width: 1363, height: 820 } });
    let workflowReads = 0, activeReads = 0, maxActiveReads = 0, refusedPath, firstRefusalAt, retryRequestedAt, retried = false, releaseRetry;
    const retryGate = new Promise(resolve => { releaseRetry = resolve; });
    try {
      await page.route('**/*', async route => {
        const url = new URL(route.request().url()), pathname = url.pathname, method = route.request().method();
        if (url.origin !== busyOrigin) return route.abort();
        if (method === 'GET' && isWorkflowRead(pathname)) {
          activeReads += 1; maxActiveReads = Math.max(maxActiveReads, activeReads);
          try {
            workflowReads += 1;
            if (workflowReads === 3) {
              refusedPath = pathname; firstRefusalAt = Date.now();
              return await route.fulfill({ status: 409, json: { error: 'node_busy', admissionUnknown: false } });
            }
            if (refusedPath && pathname === refusedPath && !retried) {
              retried = true; retryRequestedAt = Date.now();
              await retryGate;
            }
          } finally { activeReads -= 1; }
        }
        if (method !== 'GET') return route.abort();
        if (pathname === '/') return route.fulfill({ contentType: 'text/html', body: await fs.readFile(path.join(root, 'index.html')) });
        if (pathname.startsWith('/assets/')) return route.fulfill({ path: path.join(root, pathname) });
        const json = pathname === '/api/workflows' ? { workflows: [busyDefinition] }
          : pathname === '/api/workflow-automations' ? { automations: [] }
          : pathname === '/api/workflow-runs' ? { runs: [busyRun] }
          : pathname === '/api/workflows/' + busyName ? { workflow: busyDefinition }
          : pathname === '/api/workflows/' + busyName + '/graph' ? { graph: { revision: 1, nodes: [] } }
          : pathname === '/api/workflow-runs/' + busyRun.id + '/graph' ? { graph: { nodes: [] } }
          : pathname === '/api/workflows/' + busyName + '/state' ? { state: [] }
          : { sessions: [], applied: {}, total: 0, hosts: [], machines: [], jobs: [], items: [], choices: [], requests: [], projects: [], overview: [], adapters: [] };
        return route.fulfill({ json });
      });
      await page.goto(busyOrigin + '/?page=workflows');
      await page.getByRole('button',{name:'Сценарии'}).click();
      await page.getByRole('button',{name:'busy workflow'}).click();
      await page.locator('.wf-technical > summary').click();
      const code = page.getByRole('textbox', { name: 'Код workflow на TypeScript' });
      await code.waitFor({ timeout: 4000 });
      await page.waitForFunction(value => document.querySelector('textarea[aria-label="Код workflow на TypeScript"]')?.value === value, busySource, { timeout: 4000 });
      assert.equal(await code.inputValue(), busySource, 'the arrived definition is shown while the refused list read is still waiting to retry');

      await page.getByRole('button', { name: /^Запуски$/ }).click();
      const loading = page.getByText('Список ещё загружается', { exact: true });
      await loading.waitFor({ timeout: 2000 });
      let body = await page.locator('body').innerText();
      assert.ok(!body.includes('node_busy'), 'raw node_busy must never appear on screen');
      assert.equal(await page.getByText("busy workflow", { exact: true }).count(), 0, 'missing runs data must not be shown before it arrives');

      releaseRetry();
      await loading.waitFor({ state: 'hidden', timeout: 4000 });
      await page.getByText("busy workflow", { exact: true }).first().waitFor({ timeout: 4000 });
      body = await page.locator('body').innerText();
      assert.ok(!body.includes('node_busy'));

      assert.equal(refusedPath, '/api/workflow-runs');
      assert.ok(retried, 'the refused read is retried');
      const delay = retryRequestedAt - firstRefusalAt;
      assert.ok(delay >= 450 && delay < 2500, 'the first retry waits about 0.5 seconds, got ' + delay);
      assert.ok(maxActiveReads <= 2, 'at most two read requests run at once, saw ' + maxActiveReads);
      console.log('workflow first screen busy retry: delay=' + delay + 'ms maxConcurrent=' + maxActiveReads);
    } finally { releaseRetry(); await page.close(); }
  }
} finally { await browser.close(); }
