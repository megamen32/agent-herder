// Unit tests of the fake Dot's pure room state and of the page operation on a stub page: node --test tests/native/fixture_dots.test.mjs
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { once } from "node:events";
import test from "node:test";
import { DOT_OWNER, DOT_ROOM, DOT_TASK, DOT_TBO, DOT_TOPIC, createDots, dotReply, said } from "./fixture_dots.mjs";

test("the Dot id has the pro100 shape: 64 hex, a tilde, 32 hex", () => {
  assert.match(DOT_TBO, /^[0-9a-f]{64}~[0-9a-f]{32}$/);
  assert.match(DOT_ROOM, /^[0-9a-f]{32}$/);
});

test("saying something adds the person's message and the Dot's reply, oldest first", () => {
  const once = said([], "hi", Date.UTC(2026, 11, 20));
  assert.deepEqual(once.map(m => [m.account_user_id === DOT_OWNER, m.content.text]), [[true, "hi"], [false, dotReply("hi")]]);
  assert.ok(once.every(m => m.role === "user" && m.deleted_at === null && m.created_at === "2026-12-20T00:00:00.000Z"));
  const twice = said(once, "again", Date.UTC(2026, 11, 20, 1));
  assert.equal(new Set(twice.map(m => m.id)).size, 4);
  assert.deepEqual(twice.slice(0, 2), once);
});

test("a list the site refused the page is a refusal, not an empty list", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
  const load = () => window.fetch("/backend-api/tbo/" + DOT_TBO + "/activity/topics?limit=25");
  let open = false;
  const summary = {
    getAttribute: name => (name === "aria-label" ? "Summary" : String(open)), hasAttribute: () => true,
    click() { open = !open; if (open) load(); },
  };
  const page = answer => {
    globalThis.window = { fetch: async () => answer };
    globalThis.location = { pathname: "/dots/" + DOT_TBO, href: "https://chatgpt.com/dots/" + DOT_TBO, search: "", hash: "" };
    globalThis.document = { querySelectorAll: selector => (selector === "button[aria-label]" ? [summary] : []) };
    const fail = reason => { throw new Error(reason); };
    return operation({ op: "dotTasks", tbo: DOT_TBO, scope: "s", topic: null }, { fail, visible: () => true });
  };
  const refusal = status => new Response("{}", { status, headers: { "Retry-After": "7" } });
  for (const status of [429, 500]) {
    await assert.rejects(page(refusal(status)), error => error.message === "provider" && error.status === status && error.retryAfter === "7");
  }
  assert.deepEqual((await page(Response.json({ data: [DOT_TASK] }))).tasks.map(task => task.id), [DOT_TOPIC]);
  for (const [body, expected] of [
    [{data:[DOT_TASK],next_cursor:null},true],
    [{data:[],next_cursor:null},true],
    [{data:[DOT_TASK],next_cursor:"more"},false],
    [{data:[DOT_TASK]},false],
    [{data:[DOT_TASK,{}],next_cursor:null},false],
    [{data:null,next_cursor:null},false],
  ]) assert.equal((await page(Response.json(body))).tasksComplete,expected);

  assert.equal(open, false, "the panel is closed again");
});

test("Dot history uses the observed before query and preserves only validation evidence", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
  const anchor = DOT_ROOM + "~message +/=?%&";
  const roomPath = "/backend-api/messaging/rooms/" + DOT_ROOM + "/messages";
  const document = {id: DOT_TBO, messaging_room_id: DOT_ROOM, owner_account_user_id: DOT_OWNER};
  const rows = [
    {id: DOT_ROOM+"~attachment", account_user_id: DOT_OWNER, created_at:"2026-12-20T10:00:00Z", content:{attachments:[{id:"private"}]}},
    {id: DOT_ROOM+"~named", account_user_id: DOT_OWNER, created_at:"2026-12-20T10:00:01Z", content:{text:"caption",attachments:[
      {attachment_id:"private-attachment",type:"file",file_id:"private-id",file:{id:"private-id",file_id:"private-id",status:"ROOM_PUBLISHED",permission_set:{secret:"private-permission"},download_url:"https://fixture.invalid/private-address",mime_type:"text/plain",image_metadata:null,name:"fixture.txt"}},
      {type:"file",file:{name:5,mime_type:"image/png",download_url:"private-url"}}, null
    ]}},
    {id: DOT_ROOM+"~deleted", account_user_id: DOT_OWNER, deleted_at:"2026-12-20T10:01:00Z", content:{text:"must not cross CDP"}},
  ];
  const calls = [];
  const get = async path => {
    calls.push(path);
    if (path === "/backend-api/tbo/" + DOT_TBO) return document;
    return {items:rows,prev_cursor:null,next_cursor:null,room_id:DOT_ROOM};
  };
  const context = {get, sameAccount:async () => true, fail:reason=>{throw Error(reason)}};
  const scope = "fixture-before-history";
  const first = await operation({op:"dotRead",tbo:DOT_TBO,scope,history:true,limit:20}, context);
  assert.deepEqual(calls, ["/backend-api/tbo/"+DOT_TBO, roomPath+"?limit=20"]);
  assert.deepEqual(first.tbo,document);
  assert.deepEqual(first.page.items[0].content,{attachments:[{}]});
  assert.deepEqual(first.page.items[1].content,{text:"caption",attachments:[{file:{name:"fixture.txt",mime_type:"text/plain"}},{file:{mime_type:"image/png"}},null]});
  assert.equal(first.page.items[2].content, undefined);
  assert.ok(!JSON.stringify(first).includes("private-"), "provider identifiers, URLs and permissions must not cross CDP");
  assert.equal(first.page.room_id,DOT_ROOM);
  const older = await operation({op:"dotRead",tbo:DOT_TBO,scope,history:true,limit:20,before:anchor},context);
  assert.equal(calls.at(-1),roomPath+"?before="+encodeURIComponent(anchor)+"&limit=20");
  assert.deepEqual(older.tbo,document);
  const quick = await operation({op:"dotRead",tbo:DOT_TBO,scope,history:false},context);
  assert.deepEqual(quick.page.items[1].content,first.page.items[1].content,"quick read retains the same bounded file metadata");
  await assert.rejects(operation({op:"dotRead",tbo:DOT_TBO,scope:"wrong-document",history:true,limit:20}, {
    ...context,get:async()=>({...document,id:"different"})}), /identity|invalid/);
});


test("a reply slice is bound to the room and full root even without the root row", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("window", "return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))({});
  const root = DOT_ROOM + '~' + 'a'.repeat(32) + '~CalpicoMessage~Sentinel_' + 'b'.repeat(32);
  const opts = {op:'dotRead', scope:'reply-slice', tbo:DOT_TBO, replyRoot:root};
  const context = {sameAccount:async()=>true, fail:reason=>{throw Error(reason)}, get:async path => {
    if (path === '/backend-api/tbo/' + DOT_TBO) return {id:DOT_TBO, messaging_room_id:DOT_ROOM};
    assert.equal(path, `/backend-api/messaging/rooms/${DOT_ROOM}/messages?limit=20&reply_root_message_id=${encodeURIComponent(root)}`);
    return {items:[{id:'unrelated'}, {id:'other',reply_root_message_id:root+'x'}, {id:'answer',reply_root_message_id:root}]};
  }};
  assert.deepEqual((await operation(opts,context)).page.items.map(m=>m.id), ['answer']);
  await assert.rejects(operation({...opts,replyRoot:'another~'+root},context), /identity/);
});

test("the fake HTTP room supplies two ascending pages with null cursor fields", async () => {
  const dots = createDots(true, () => "synthetic-account");
  const server = createServer(async (request,response) => {
    const path = new URL(request.url,"http://127.0.0.1").pathname;
    const json = (body,status=200) => response.writeHead(status,{"content-type":"application/json"}).end(JSON.stringify(body));
    if (!await dots.route(request.method,path,request,json,response)) json({},404);
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  try {
    const origin = "http://127.0.0.1:" + server.address().port;
    const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
    const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
    const opts = {op:"dotRead",tbo:DOT_TBO,scope:"loopback-history",history:true,limit:20};
    const get = async path => {
      const answer=await fetch(origin+path);
      assert.equal(answer.status,200);
      return answer.json();
    };
    const context={get,sameAccount:async()=>true,fail:reason=>{throw Error(reason)}};
    const first=await operation(opts,context);
    assert.equal(first.page.items.length,20);
    assert.equal(first.page.prev_cursor,null);
    assert.equal(first.page.next_cursor,null);
    const before=first.page.items[0].id;
    assert.equal(before,DOT_ROOM+"~m0021");
    const older=await operation({...opts,before},context);
    const ids=[...older.page.items,...first.page.items].slice(-30).map(row=>row.id);
    assert.deepEqual(ids,Array.from({length:30},(_,i)=>DOT_ROOM+"~m"+String(i+11).padStart(4,"0")));
    assert.deepEqual(dots.snapshot().historyReads,[{before:null,limit:20},{before,limit:20}]);
    const empty=await operation({...opts,before:older.page.items[0].id},context);
    assert.deepEqual(empty.page.items,[]);
  } finally { server.closeAllConnections(); await new Promise(resolve=>server.close(resolve)); }
});

test("missing document id permits exactly the requested first room page, not an older read", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
  const doc = {messaging_room_id:DOT_ROOM,owner_account_user_id:DOT_OWNER};
  const calls=[];
  const opts={op:"dotRead",tbo:DOT_TBO,scope:"legacy-id-absent",history:true,limit:20};
  const context={get:async path=>{
    calls.push(path);
    if(path==="/backend-api/tbo/"+DOT_TBO) return doc;
    return {items:[],prev_cursor:null,next_cursor:null};
  },sameAccount:async()=>true,fail:reason=>{throw Error(reason)}};
  assert.deepEqual(JSON.parse(JSON.stringify((await operation(opts,context)).tbo)),doc);
  assert.deepEqual(calls,["/backend-api/tbo/"+DOT_TBO,"/backend-api/messaging/rooms/"+DOT_ROOM+"/messages?limit=20"]);
  await assert.rejects(operation({...opts,before:DOT_ROOM+"~older"},context),/identity|invalid/);
  assert.equal(calls.filter(path=>path.includes("/messages")).length,1);
  await assert.rejects(operation({...opts,scope:"explicit-null"}, {...context,get:async()=>({...doc,id:null})}),/identity|invalid/);
});

test("a mixed Dot upload waits for the image progressbar and accepts the image alt", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
  let chips = [], progress = true, changed, observe;
  const text = {querySelector: selector => selector === "span.truncate" ? {textContent:"file.txt"} : null};
  const image = {querySelector: selector => selector === "img[alt]" ? {alt:"file.png",getAttribute:()=>"file.png"} : null};
  const slot = {get children(){return chips},querySelectorAll:()=>chips,querySelector:selector=>progress && selector.includes("progressbar") ? {} : null};
  const input = {multiple:true,disabled:false,files:[],setAttribute(){},removeAttribute(){},addEventListener:(_,f)=>{changed=f},removeEventListener(){}};
  const old = {document:globalThis.document, location:globalThis.location, MutationObserver:globalThis.MutationObserver};
  try {
    globalThis.location = {pathname:"/dots/"+DOT_TBO,search:"",hash:""};
    globalThis.document = {querySelectorAll:selector=>selector==='input[type="file"]'?[input]:selector==='[data-composer-attachments]'?[slot]:[]};
    globalThis.MutationObserver = class {constructor(f){observe=f} observe(){} disconnect(){}};
    const args = {scope:"mixed-upload-fixture",tbo:DOT_TBO,ticket:"test",names:["file.txt","file.png"]};
    const run = op=>operation({...args,op},{fail:reason=>{throw Error(reason)},visible:()=>true});
    assert.ok(await run("dotPicker"));
    input.files = [{name:"file.txt"},{name:"file.png"}]; changed(); input.files=[];
    chips=[text,image]; observe();
    assert.equal(await run("dotUploadReady"),false,"enabled Send is not proof while image upload is active");
    progress=false; observe();
    assert.equal(await run("dotUploadReady"),true,"image alt identifies the completed chip");
  } finally { Object.assign(globalThis,old); }
});

test("refused Dot upload removes only a uniquely identified own chip in any locale", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const operation = new Function("return " + rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#')))();
  for (const [labels,expected] of [
    [["file.txt","Remove file.txt"],1],
    [["file.txt","Удалить file.txt"],1],
    [["file.txt","Удалить «file.txt»"],1],
    [["file.txt","Удалить file.txt из сообщения"],1],
    [["file.txt","Удалить file.txt","Скачать file.txt"],0],
    [["file.txt","Удалить other.txt"],0],
  ]) {
    let chips=[],changed,observe,clicks=0;
    const chip={querySelector:selector=>selector==="span.truncate"?{textContent:"file.txt"}:null,
      querySelectorAll:()=>labels.map(label=>({getAttribute:()=>label,click:()=>{clicks++;chips=[]}}))};
    const slot={get children(){return chips},querySelectorAll:()=>chips,querySelector:()=>({})};
    const input={multiple:true,disabled:false,files:[],setAttribute(){},removeAttribute(){},addEventListener:(_,f)=>{changed=f},removeEventListener(){}};
    const old={document:globalThis.document,location:globalThis.location,MutationObserver:globalThis.MutationObserver};
    try {
      globalThis.location={pathname:"/dots/"+DOT_TBO,search:"",hash:""};
      globalThis.document={querySelectorAll:selector=>selector==='input[type="file"]'?[input]:selector==='[data-composer-attachments]'?[slot]:[]};
      globalThis.MutationObserver=class{constructor(f){observe=f}observe(){}disconnect(){}};
      const args={scope:"cleanup-"+labels.join("|"),tbo:DOT_TBO,ticket:"test",names:["file.txt"],cleanup:true};
      const run=op=>operation({...args,op},{fail:reason=>{throw Error(reason)},visible:()=>true});
      assert.ok(await run("dotPicker"));
      input.files=[{name:"file.txt"}];changed();input.files=[];chips=[chip];observe();
      assert.equal(await run("dotUploadReady"),false);
      assert.equal(await run("dotUploadRelease"),true);
      assert.equal(clicks,expected,labels.join(" | "));
      assert.equal(chips.length,1-expected,"the refused own upload is cleared only if one remove action is proved");
    } finally {Object.assign(globalThis,old);}
  }
});

test("a cached task opens from its rendered rows without spending the network wait", async () => {
  const rust = await readFile(new URL("../../crates/herder/src/adapters/chatgpt/native/dots_page.rs", import.meta.url), "utf8");
  const source = rust.slice(rust.indexOf('r#"') + 3, rust.lastIndexOf('"#'));
  const path = "/backend-api/tbo/" + DOT_TBO + "/activity/topics";
  const transcript = "/backend-api/messaging/rooms/" + DOT_ROOM + "/activity/topics/" + DOT_TOPIC + "/messages";
  const messages = [{id: DOT_ROOM+"~fixture-task-row", at: 10, speaker: "owner", text: "Read me"}];
  const calls = [];
  let tick = 0, summaryOpen = false, taskOpen = false, listCached = false, threadCached = false;
  let shownRows = [], shownMessages = [];
  const body = {innerText: messages[0].text};
  const article = {
    getAttribute: () => messages[0].id,
    classList: { contains: name => name === "self" },
    querySelector: () => body,
  };
  const dialog = {
    getAttribute: () => DOT_TASK.title,
    querySelector: selector => selector.includes("article.message-row") ? shownMessages[0] : null,
    contains: element => shownMessages.includes(element),
  };
  const response = value => ({ok:true, clone: () => ({json: async () => value})});
  const window = {fetch: async url => {
    calls.push(url);
    if (url === path) return response({data:[DOT_TASK],next_cursor:null});
    assert.equal(url, transcript);
    return response({messages,before:null});
  }};
  const drawTask = () => { shownMessages = [article]; threadCached = true; };
  const row = {
    getAttribute: key => key === "aria-label" ? DOT_TASK.title : DOT_TOPIC,
    scrollIntoView() {},
    click() {
      taskOpen = true; shownMessages = [];
      if (threadCached) drawTask();
      else window.fetch(transcript).then(drawTask);
    },
  };
  // On a cached re-open the panel restores the first section, and the
  // requested task is already available behind Show more, not a pending GET.
  const more = {innerText: "Show more", click() { shownRows = [other, row]; }};
  const panel = {querySelectorAll: () => [more]};
  const other = {parentElement:panel, getAttribute: key => key === "aria-label" ? DOT_TASK.title : "other-topic",
    scrollIntoView() {}, click() { assert.fail("the other task must never be opened"); }};
  const summary = {
    getAttribute: key => key === "aria-label" ? "Summary" : String(summaryOpen),
    hasAttribute: () => true,
    click() {
      summaryOpen = !summaryOpen; shownRows = [];
      if (!summaryOpen) return;
      if (listCached) shownRows = [other];
      else window.fetch(path).then(() => { shownRows = [row]; listCached = true; });
    },
  };
  const close = {getAttribute: () => "Close replies", click() { taskOpen = false; }};
  const document = {
    querySelectorAll(selector) {
      if (selector === "button[aria-label]") return taskOpen ? [summary, close] : [summary];
      if (selector === '[role="dialog"][aria-label]') return taskOpen ? [dialog] : [];
      if (selector === "[data-activity-topic-id]") return shownRows;
      if (selector === "article.message-row[data-message-id]") return taskOpen ? shownMessages : [];
      return [];
    },
  };
  const location = {pathname: "/dots/" + DOT_TBO, href: "https://chatgpt.com/dots/" + DOT_TBO, search:"", hash:""};
  const operation = new Function("window","document","location","performance","setTimeout","return "+source)(
    window, document, location, {now:()=>tick}, (fn,ms)=>{tick+=ms; queueMicrotask(fn);});
  const read = () => operation({op:"dotTasks", tbo:DOT_TBO, scope:"cached-topic", topic:DOT_TOPIC}, {fail:reason=>{throw Error(reason)}, visible:()=>true});
  const first = await read();
  assert.deepEqual(first.task.messages, messages);
  assert.equal(first.tasksComplete,true);
  assert.deepEqual(calls,[path,transcript]);
  const began = tick;
  const second = await read();
  assert.deepEqual(second.task.rows,[{id:messages[0].id,own:true,text:messages[0].text}]);
  assert.equal(second.tasks,null,"rendered rows do not prove a full task inventory");
  assert.equal(second.tasksComplete,false);
  assert.deepEqual(calls,[path,transcript],"the cached site made no second request");
  assert.ok(tick-began<1000, `cached task spent ${tick-began} ms waiting for absent requests`);
  const steps = ["summary","panelCloseBefore","list","row","oldTaskClose","taskOpen","rows","drain","panelClose","taskClose"];
  for (const result of [first,second]) {
    assert.deepEqual(Object.keys(result.timingMs),steps);
    assert.ok(Object.values(result.timingMs).every(ms=>Number.isInteger(ms)&&ms>=0&&ms<=14000));
  }
  assert.equal(summaryOpen,false);
  assert.equal(taskOpen,false);
});
