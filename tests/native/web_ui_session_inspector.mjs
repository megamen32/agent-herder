import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'http://bezharness-inspector-fixture.test';
const key = 'chatgpt:chatgpt::11111111-2222-4333-8444-555555555555';
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
  for (const width of [1440, 1180, 1024, 901, 900, 390, 314]) {
    const page = await browser.newPage({viewport:{width,height:820}});
    try {
      // Existing browsers may have saved the old open-by-default preference.
      await page.addInitScript(() => localStorage.setItem('agent-herder.layout', JSON.stringify({
        chatListOpen:true, inspectorOpen:true, headerOpen:false, listFilter:'all',
      })));
      await page.route('**/*', async route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin || route.request().method() !== 'GET') return route.abort();
        if (url.pathname === '/') return route.fulfill({ contentType:'text/html', body:await fs.readFile(path.join(root,'index.html')) });
        if (url.pathname.startsWith('/assets/')) return route.fulfill({ path:path.join(root,url.pathname) });
        return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/#/session/'+encodeURIComponent(key));
      const button = page.getByRole('button',{name:'Панель сессии'});
      const panel = page.getByRole('complementary',{name:'Сводка сессии'});
      await button.waitFor({timeout:8000});
      assert.equal(await panel.count(),0,'opening a direct session never auto-opens the inspector');
      await button.click();
      await panel.waitFor({timeout:5000});
      const layout = await page.evaluate(() => {
        const pane=document.querySelector('.inspector-pane'), chat=document.querySelector('.chat-pane');
        const a=pane.getBoundingClientRect(), b=chat.getBoundingClientRect();
        return {position:getComputedStyle(pane).position, pointer:getComputedStyle(chat).pointerEvents,
          panelLeft:a.left,panelWidth:a.width,chatRight:b.right,chatWidth:b.width,
          chatDisplay:getComputedStyle(chat).display,documentWidth:document.documentElement.scrollWidth,
          scrim:!!document.querySelector('.inspector-scrim')};
      });
      assert.equal(layout.position,'static');
      assert.equal(layout.scrim,false);
      assert.ok(layout.documentWidth <= width+1,JSON.stringify(layout));
      if (width > 900) {
        assert.ok(layout.chatWidth >= 280 && layout.panelWidth >= 240 && layout.chatRight <= layout.panelLeft+1,JSON.stringify(layout));
        assert.notEqual(layout.pointer,'none');
        assert.equal(await button.isVisible(),true);
      } else {
        assert.equal(layout.chatDisplay,'none','narrow screens show a separate view, not a layer over chat');
        assert.ok(layout.panelWidth >= width-4,JSON.stringify(layout));
      }
      await page.getByRole('button',{name:'Закрыть сводку сессии'}).click();
      await button.waitFor({timeout:5000});
      assert.equal(await panel.count(),0);
      console.log(width+'px: '+JSON.stringify(layout));
    } finally { await page.close(); }
  }
} finally { await browser.close(); }
