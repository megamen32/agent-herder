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
} finally { await browser.close(); }
