import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const root=path.resolve(process.env.BUILD_DIR||'dist/web-static');
const origin='https://bezharness-unfinished-fixture.test';
const row={harness:'codex',id:'synthetic-unfinished',title:'Synthetic unfinished',goal:'Synthetic retained task',link:{label:'codex/synthetic-unfinished',url:'#/session/codex%3Asynthetic-unfinished'},state:'blocked',cwd:'/fixture',project:'fixture',movedAtMs:1790000000000,remaining:[],openCount:0,doneCount:0};
const unavailable={harness:'zcode',error:'store_unreadable',lastReadAtMs:null};
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
  const observed=[];
  for(const [label,items,degraded] of [['unread-empty',[],[unavailable]],['healthy-empty',[],[]],['unread-with-row',[row],[unavailable]]]){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    const reads=[],writes=[];
    try {
      await page.route('**/*',async route=>{
        const url=new URL(route.request().url()),method=route.request().method();
        if(url.origin!==origin)return route.abort();
        if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
        if(method!=='GET'){writes.push([method,url.pathname]);return route.abort();}
        if(url.pathname==='/api/unfinished'){reads.push(url.pathname);return route.fulfill({json:{items,degraded,readAtMs:1}});}
        if(url.pathname==='/api/progress'){const asked=url.searchParams.get('tool');return route.fulfill({json:{isError:false,structuredContent:asked==='goal_list'?{tasks:[{topic:'t',id:'synthetic-item',text:'Goal: x',state:'open',size:'S'}],topics:['t']}:{runs:[]}}});}
        return route.abort();
      });
      await page.goto(origin+'/?page=unfinished');
      // The board stands inside the ordinary screen: the navigation stays and the board answers.
      await page.getByRole('navigation',{name:'Основная навигация'}).waitFor();
      await page.frameLocator('iframe[title="Общий список дел"]').getByText('0 дел в работе, 1 в очереди').waitFor();
      assert.deepEqual(reads,[]);
      await page.getByText('Начатые и брошенные сессии').click();
      await page.getByRole('group',{name:'Харнесс'}).waitFor();
      if(items.length){await page.getByText('Synthetic retained task',{exact:true}).waitFor();await page.getByRole('link',{name:'codex/synthetic-unfinished'}).waitFor();await page.getByRole('button',{name:/Codex/}).click();}
      observed.push({label,absolute:await page.getByText('Незаконченной работы не нашлось.',{exact:true}).count(),qualified:await page.getByText('В прочитанных данных незаконченной работы не нашлось.',{exact:true}).count(),degraded:await page.locator('.unfinished-degraded').count(),row:await page.getByRole('link',{name:'codex/synthetic-unfinished'}).count(),reads,writes});
    } finally {await page.close();}
  }
  console.log('unfinished coverage fixture',JSON.stringify(observed));
  assert.deepEqual(observed,[
    {label:'unread-empty',absolute:0,qualified:1,degraded:1,row:0,reads:['/api/unfinished'],writes:[]},
    {label:'healthy-empty',absolute:1,qualified:0,degraded:0,row:0,reads:['/api/unfinished'],writes:[]},
    {label:'unread-with-row',absolute:0,qualified:0,degraded:1,row:1,reads:['/api/unfinished'],writes:[]},
  ]);
} finally {await browser.close();}
