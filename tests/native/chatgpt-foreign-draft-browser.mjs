// Manual acceptance: node tests/native/chatgpt-foreign-draft-browser.mjs
// Uses only an ephemeral Chrome profile and an about:blank test tab.
import assert from 'node:assert/strict';
import {readFile, mkdtemp, rm} from 'node:fs/promises';
import {spawn} from 'node:child_process';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {once} from 'node:events';
const profile = await mkdtemp(join(tmpdir(), 'herder-foreign-draft-'));
const chrome = spawn(process.env.CHROME ?? 'google-chrome', ['--headless=new','--disable-gpu',
  '--disable-background-networking','--disable-component-update','--no-first-run',
  '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost','--remote-debugging-port=0',
  '--user-data-dir='+profile,'about:blank'], {stdio:'ignore'});
const sleep = ms => new Promise(resolve=>setTimeout(resolve,ms));
let socket;
try {
  let port;
  for (let i=0;i<100 && !port;i++) {
    if (chrome.exitCode !== null) throw Error('Chrome exited: '+chrome.exitCode);
    try {port=(await readFile(join(profile,'DevToolsActivePort'),'utf8')).split('\n')[0]} catch {}
    if (!port) await sleep(100);
  }
  assert.ok(port,'isolated Chrome debug port');
  const tabs = await (await fetch('http://127.0.0.1:'+port+'/json/list')).json();
  const tab = tabs.find(t=>t.type==='page' && t.url==='about:blank');
  assert.ok(tab,'test tab');
  socket = new WebSocket(tab.webSocketDebuggerUrl);
  await once(socket,'open');
  let sequence = 0;
  const call = (method,params={}) => new Promise((resolve,reject)=>{
    const id=++sequence;
    const listen = event => {const msg=JSON.parse(event.data);if(msg.id!==id)return;
      socket.removeEventListener('message',listen); if(msg.error)reject(Error(msg.error.message));else resolve(msg.result);};
    socket.addEventListener('message',listen);socket.send(JSON.stringify({id,method,params}));
  });
  const evalInTab = async expression => {
    const response=await call('Runtime.evaluate',{expression,awaitPromise:true,returnByValue:true,userGesture:true});
    if(response.exceptionDetails)throw Error(response.exceptionDetails.exception?.description ?? 'fixture exception');
    return response.result.value;
  };
  const path = '../../crates/herder/src/adapters/chatgpt/';
  const files=await Promise.all(['composer-text.js','composer.js','foreign-draft.js'].map(f=>readFile(new URL(path+f,import.meta.url),'utf8')));
  const result=await evalInTab(`(async () => {
    ${files.join('\n')}
    document.body.innerHTML='<form><div id="prompt" contenteditable="true" style="white-space:pre-wrap;min-height:40px"></div></form>';
    const editor=document.querySelector('#prompt');
    const deps={exact:id=>id===null,surface:()=>({editor,busy:false}),sameAccount:async()=>true};
    const invoke=(action,text,prior)=>useForeignDraft({action,text,prior,scope:'test-only'},deps);
    const same=(observed,expected)=>{if(observed!==expected)throw Error(JSON.stringify({observed,expected,html:editor.innerHTML}));};
    const saved='Кавычки «ёж» — …\\nвторая строка';
    // Populate through the actual browser editing API, like the composer.
    editor.focus();
    const {command,value}=useChatGptComposer.insertCommand(saved);
    document.execCommand(command,false,value);
    const capture=await invoke('capture');
    same(capture.status,'save');same(capture.text,saved);
    same((await invoke('clear',saved)).status,'cleared');
    same((await invoke('restore',saved)).status,'restored');
    same((await invoke('capture')).text,saved);
    same((await invoke('clear','different')).status,'proceed_with_warning');
    same((await invoke('capture')).text,saved);
    const attachment=document.createElement('div');attachment.dataset.fileId='fixture';editor.parentElement.append(attachment);
    same((await invoke('capture')).status,'ask');
    same((await invoke('clear',saved)).status,'proceed_with_warning');
    attachment.remove();
    same((await invoke('capture')).text,saved);
    same((await invoke('clear',saved)).status,'cleared');
    // Confirmed discard is bound to the same captured DOM and scope.
    same((await invoke('restore',saved)).status,'restored');
    const chip=document.createElement('div');chip.dataset.fileId='approved';
    const remove=document.createElement('button');remove.type='button';remove.setAttribute('aria-label','Remove file');
    remove.onclick=()=>chip.remove();chip.append(remove);editor.parentElement.append(chip);
    same((await invoke('capture',null,'approval-1')).status,'ask');
    same((await invoke('discard','attachments','wrong-approval')).status,'proceed_with_warning');
    same((await invoke('capture',null,'approval-2')).status,'ask');
    editor.append('new owner edit');
    same((await invoke('discard','attachments','approval-2')).status,'proceed_with_warning');
    same(chip.isConnected,true);
    same((await invoke('capture',null,'approval-3')).status,'ask');
    same((await invoke('discard','attachments','approval-3')).status,'cleared');
    same(chip.isConnected,false);
    // Unsupported markup is an ask; confirmation permits discarding the
    // exact snapshot, not sending the original owner content.
    editor.innerHTML='<strong>partial text</strong>';
    same((await invoke('capture',null,'approval-4')).status,'ask');
    same((await invoke('discard','unreadable','approval-4')).status,'cleared');
    same((await invoke('restore',saved)).status,'restored');
    same((await invoke('capture',null,'late-clear')).status,'save');
    let unblock;
    const delayed=new Promise(resolve=>unblock=resolve);
    const old=useForeignDraft({action:'clear',text:saved,prior:'late-clear',scope:'test-only'},
      {...deps,sameAccount:()=>delayed});
    same((await invoke('restore',saved)).status,'restored');
    unblock(true);
    same((await old).status,'proceed_with_warning');
    same((await invoke('capture')).text,saved);
    same((await invoke('clear',saved)).status,'cleared');
    const complex='  пробелы  & < > 😀\\n\\nследующая строка  ';
    same((await invoke('restore',complex)).status,'restored');
    same((await invoke('capture')).text,complex);
    return {capture:true,clear:true,restore:true,concurrentEditGuard:true,attachmentGuard:true};
  })()`);
  assert.deepEqual(result,{capture:true,clear:true,restore:true,concurrentEditGuard:true,attachmentGuard:true});
  console.log('PASS: isolated Chrome test tab; capture, clear, byte-exact restore, changed draft and attachment guards, approved discard and delayed-clear fence. No Send.');
} finally {
  socket?.close();
  if(chrome.exitCode===null){chrome.kill();await once(chrome,'exit');}
  await rm(profile,{recursive:true,force:true,maxRetries:8,retryDelay:100});
}
