// Manual browser acceptance: node tests/native/progress-waits-browser.mjs
// Actual progress styles and map drawing, synthetic data only, isolated profile.
import assert from "node:assert/strict";
import { readFile, mkdtemp, rm } from "node:fs/promises";
import { spawn } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";

const root = new URL("../../crates/herder/src/mcp/transport/", import.meta.url);
const [progress, waits] = await Promise.all(["progress.html","waits.html"].map(name => readFile(new URL(name,root),"utf8")));
const styleOf = html => html.match(/<style>([\s\S]*?)<\/style>/)[1];
const pureOf = html => html.split("/* pure:start")[1].split("/* pure:end */")[0].replace(/^[^\n]*\n/,"");
const picking = line => progress.split("\n").find(s => s.startsWith(line));
const drawWaits = waits.split("/* pure:end */")[1].split("</script>")[0];
const profile = await mkdtemp(join(tmpdir(),"herder-wait-map-fixture-"));
const chrome = spawn(process.env.CHROME ?? "google-chrome", ["--headless=new","--disable-gpu",
  "--disable-background-networking","--disable-component-update","--no-first-run",
  "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost","--remote-debugging-port=0",
  "--user-data-dir="+profile,"about:blank"], {stdio:"ignore"});
const sleep = ms => new Promise(resolve => setTimeout(resolve,ms));
let socket;
try {
  let port;
  for (let i=0;i<100 && !port;i++) {
    if (chrome.exitCode !== null) throw Error("Chrome exited: "+chrome.exitCode);
    try {port=(await readFile(join(profile,"DevToolsActivePort"),"utf8")).split("\n")[0]} catch {}
    if (!port) await sleep(100);
  }
  assert.ok(port,"isolated Chrome debug port");
  const tabs = await (await fetch("http://127.0.0.1:"+port+"/json/list")).json();
  const tab = tabs.find(t => t.type === "page" && t.url === "about:blank");
  assert.ok(tab,"test tab");
  socket = new WebSocket(tab.webSocketDebuggerUrl);
  await once(socket,"open");
  let sequence = 0;
  const call = (method,params={}) => new Promise((resolve,reject) => {
    const id = ++sequence;
    const listen = event => {
      const msg = JSON.parse(event.data);
      if (msg.id !== id) return;
      socket.removeEventListener("message",listen);
      if (msg.error) reject(Error(msg.error.message)); else resolve(msg.result);
    };
    socket.addEventListener("message",listen); socket.send(JSON.stringify({id,method,params}));
  });
  const evaluate = async expression => {
    const result = await call("Runtime.evaluate",{expression,awaitPromise:true,returnByValue:true,userGesture:true});
    if (result.exceptionDetails) throw Error(result.exceptionDetails.exception?.description ?? "fixture exception");
    return result.result.value;
  };
  await evaluate(`(() => {
    ${pureOf(progress)}
    ${pureOf(waits)}
    ${drawWaits}
    ${picking("const $ = ")}
    ${picking("const el = ")}
    ${picking("const mark = ")}
    const opened = new Set(), project = "", hidden = new Set();
    const got = {tasks:[{id:"pr",topic:"synthetic",title:"Standalone PR wait",state:"open",
       standing:"pull",pullWait:{url:"https://github.com/o/r/pull/42",stage:"merge"}}],merges:[],callbacksComplete:true,resourcesComplete:true,
      callbacks:[{session_ref:"opaque:owner",label:{project:"test-project",title:"Resource owner"},
        callback_wait_graph:{scope:"authorized_child_instance",complete:true,edges:[{waiter:"opaque:callback-waiter",target:"opaque:owner",queued:1,in_flight:0}]}}],
      externalWaits:[{waiter:"opaque:external-owner",kind:"timer",target_ref:"opaque:external",due_unix_ms:Date.now()-60000,waiter_label:{title:"Scheduled chat"},payload:"private canary"},
        {waiter:"opaque:external-owner",kind:"workflow_run",target_ref:"opaque:external",waiter_label:{title:"Scheduled chat"}},
        {waiter:"opaque:external-owner",kind:"process",target_ref:"opaque:external-run",status:"ended",waiter_label:{title:"Scheduled chat"}}],
      resources:[{resource:"synthetic resource with long queue",holder:"opaque:owner",queue:Array.from({length:60},(_,i)=>"opaque:resource-"+i),unavailable:false}],
      questions:Array.from({length:32},(_,i)=>({topic:"synthetic",seq:i+1,from:"asking-member",to:["holding-member"],question:"Synthetic question "+i+" "+("long word ".repeat(9)),at:"2026-01-02T00:00:00Z"}))
    };
    const mode=()=>{}, fresh=()=>{};
    document.documentElement.innerHTML='<head><meta name="viewport" content="width=device-width,initial-scale=1"></head><body><main><h1 id="head"></h1><div id="board"></div></main></body>';
    const style=document.createElement("style"); style.textContent=${JSON.stringify(styleOf(progress)+styleOf(waits))}; document.head.append(style);
    const render=()=>drawMap(el("div"),{work:[]});
    const frame=()=>new Promise(resolve=>setTimeout(()=>requestAnimationFrame(()=>requestAnimationFrame(resolve)),50));
    const geometry=()=>{
      const viewport=document.querySelector(".map"), inner=viewport.firstElementChild, root=inner.getBoundingClientRect();
      const cards=[...inner.querySelectorAll(".wait")], rects=cards.map(c=>c.getBoundingClientRect());
      const overlap=rects.some((a,i)=>rects.slice(i+1).some(b=>Math.abs(a.x-b.x)<1 && Math.min(a.bottom,b.bottom)-Math.max(a.top,b.top)>1));
      return {viewport:innerWidth,globalWidth:document.documentElement.scrollWidth,mapWidth:viewport.clientWidth,scrollWidth:viewport.scrollWidth,
        clipped:rects.some(r=>r.bottom>root.bottom+1),overlap,minTap:Math.min(...cards.map(c=>c.firstElementChild.getBoundingClientRect().height)),
        color:getComputedStyle(cards[0]).backgroundColor};
    };
    window.fixture={render,frame,geometry,filtered(){hidden.add("open");render();const text=document.querySelector("#board").textContent;const result={owner:text.includes("Resource owner"),timer:text.includes("Таймер"),process:text.includes("Процесс")};hidden.clear();render();return result;},choose(name){const b=[...document.querySelectorAll(".wait-chains button")].find(b=>b.textContent.includes(name)); b.click();return b.getAttribute("aria-pressed")},
      many(){const card=document.querySelector(".wait.many");const face=card.firstElementChild,dots=face.querySelectorAll(".dots .mark").length;face.click();const details=card.querySelector(".told>details");return {dots,fold:!!details,open:!!details?.open,expanded:face.getAttribute("aria-expanded")}},
      question(){const card=[...document.querySelectorAll(".map .wait")].find(c=>c.firstElementChild.textContent.includes("asking-member"));card.firstElementChild.click();const details=card.querySelector("details");details.querySelector("summary").focus();return {open:details.open,expanded:card.firstElementChild.getAttribute("aria-expanded")}},
      externalState(){const text=document.querySelector(".map").textContent;return {timer:[...document.querySelectorAll(".map .wait.k-stuck")].some(c=>c.textContent.includes("Таймер")&&c.textContent.includes("Срок истёк")),workflow:text.includes("Выполнение workflow"),process:[...document.querySelectorAll(".map .wait.k-stuck")].some(c=>c.textContent.includes("Процесс")&&c.textContent.includes("процесс завершён")),waiter:text.includes("Scheduled chat"),raw:text.includes("opaque:external")||text.includes("private canary"),...geometry()}},
      questionState(){const details=document.querySelector(".map .wait.open details");return {open:!!details?.open,focused:document.activeElement===details?.querySelector("summary"),...geometry()}}
    };
    return true;
  })()`);
  const reports=[];
  assert.ok(await evaluate(`fixture.render(); [...document.querySelectorAll(".asks .wait.k-pull")].some(
    card => card.textContent.includes("Standalone PR wait") && card.textContent.includes("ждёт слияния PR"))`));
  for (const width of [1280,390]) for (const theme of ["light","dark"]) {
    await call("Emulation.setDeviceMetricsOverride",{width,height:900,deviceScaleFactor:1,mobile:false});
    const initial=await evaluate(`(async()=>{document.documentElement.dataset.theme=${JSON.stringify(theme)};fixture.render();await fixture.frame();return fixture.geometry()})()`);
    assert.equal(initial.viewport,width);
    assert.ok(initial.globalWidth<=width+1,`horizontal page overflow: ${JSON.stringify(initial)}`);
    assert.ok(!initial.clipped && !initial.overlap,`initial layout: ${JSON.stringify(initial)}`);
    if (width===390) assert.ok(initial.scrollWidth>initial.mapWidth && initial.minTap>=44,`mobile map/tap: ${JSON.stringify(initial)}`);
    const external=await evaluate(`(async()=>{fixture.choose("Процесс");await fixture.frame();return fixture.externalState()})()`);
    assert.ok(external.timer && external.workflow && external.process && external.waiter && !external.raw && !external.clipped && !external.overlap,`typed external map: ${JSON.stringify(external)}`);
    const many=await evaluate(`fixture.choose("Resource owner");fixture.many()`);
    assert.ok(many.dots<=12 && many.fold && !many.open && many.expanded==="true",`long grouped queue not folded: ${JSON.stringify(many)}`);
    const question=await evaluate(`fixture.choose("holding-member");fixture.question()`);
    assert.deepEqual(question,{open:false,expanded:"true"});
    await call("Input.dispatchKeyEvent",{type:"keyDown",key:" ",code:"Space",text:" ",unmodifiedText:" ",windowsVirtualKeyCode:32,nativeVirtualKeyCode:32});
    await call("Input.dispatchKeyEvent",{type:"keyUp",key:" ",code:"Space",windowsVirtualKeyCode:32,nativeVirtualKeyCode:32});
    const expanded=await evaluate("(async()=>{await fixture.frame();return fixture.questionState()})()");
    assert.ok(expanded.open && expanded.focused && !expanded.clipped && !expanded.overlap,`expanded details geometry/focus: ${JSON.stringify(expanded)}`);
    const refreshed=await evaluate("(async()=>{fixture.render();await fixture.frame();return fixture.questionState()})()");
    assert.ok(refreshed.open && refreshed.focused && !refreshed.clipped && !refreshed.overlap,`refresh lost fold/focus: ${JSON.stringify(refreshed)}`);
    reports.push({width,theme,color:initial.color,queueDots:many.dots,expanded:true,refreshFocus:true,scroll:initial.scrollWidth>initial.mapWidth});
    // A keyboard close must shrink the map too, then reset between fixtures.
    await call("Input.dispatchKeyEvent",{type:"keyDown",key:" ",code:"Space",text:" ",unmodifiedText:" ",windowsVirtualKeyCode:32,nativeVirtualKeyCode:32});
    await call("Input.dispatchKeyEvent",{type:"keyUp",key:" ",code:"Space",windowsVirtualKeyCode:32,nativeVirtualKeyCode:32});
    const closed=await evaluate("(async()=>{await fixture.frame();return fixture.questionState()})()");
    assert.ok(!closed.open && closed.focused && !closed.clipped && !closed.overlap, `closing details: ${JSON.stringify(closed)}`);
    const filtered=await evaluate("fixture.filtered()");
    assert.deepEqual(filtered,{owner:false,timer:true,process:true}, "the filter must retain stalled synthetic waits and hide ordinary open sessions");
    await evaluate('fixture.choose("Resource owner")');
  }
  assert.notEqual(reports[0].color,reports[1].color,"actual theme colors differ");
  console.log(JSON.stringify(reports,null,2));
} finally {
  socket?.close(); chrome.kill();
  if (chrome.exitCode === null) await once(chrome,"exit").catch(()=>{});
  await rm(profile,{recursive:true,force:true,maxRetries:5,retryDelay:100});
}
