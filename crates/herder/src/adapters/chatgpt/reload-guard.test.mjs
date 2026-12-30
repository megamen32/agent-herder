import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const rust = readFileSync(new URL('./reload.rs', import.meta.url), 'utf8');
const source = rust.match(/const RELOAD_GUARD_JS: &str = r#"([\s\S]*?)"#;/)[1];
const emitted = name => {
  const method = rust.match(new RegExp('fn '+name+'\\(\\) -> String \\{\\s*format!\\(("(?:\\\\.|[^"\\\\])*")\\)\\s*\\}'));
  assert.ok(method, 'the exact Rust page expression exists');
  return JSON.parse(method[1]).replace(/\{\{|\}\}|\{RELOAD_GUARD_JS\}/g, token =>
    token === '{{' ? '{' : token === '}}' ? '}' : source);
};
const {emptyReloadDraft, observeEmptyReloadDraft, reloadPageClear, scheduleGuardedReload} =
  runInNewContext(`(() => { ${source}
    return {emptyReloadDraft, observeEmptyReloadDraft, reloadPageClear, scheduleGuardedReload};
  })()`);

test('pure reload decision accepts only positively observed empty draft', () => {
  const clear = {oneEditor:true, hasForm:true, filesClear:true, previewsClear:true, embeddedClear:true, text:''};
  for (const [change, expected] of [
    [{}, true],
    [{text:'owner draft'}, false],
    [{text:' '}, false],
    [{text:null}, false],
    [{oneEditor:false}, false],
    [{hasForm:false}, false],
    [{filesClear:false}, false],
    [{previewsClear:false}, false],
    [{embeddedClear:false}, false],
    [{filesClear:undefined}, false],
  ]) assert.equal(emptyReloadDraft({...clear, ...change}), expected, JSON.stringify(change));
});

// Synthetic DOM observation, no I/O. Each selector matches only the provider surface
// or the owner file input. A transcript's older attachment is deliberately unrelated.
function fixture(state = {}) {
  const form = {querySelector: selector => {
    assert.match(selector, /data-file-id/);
    return state.preview ? {} : null;
  }};
  const editor = {
    closest: selector => {
      assert.equal(selector, 'form');
      return state.noForm ? null : form;
    },
    getAttribute: name => name === 'aria-disabled' && state.disabled ? 'true' : null,
    querySelector: selector => {
      assert.match(selector, /img,video,audio/);
      return state.embedded ? {} : null;
    },
    get value() { return state.textarea ? state.text ?? '' : undefined; },
    cloneNode: () => {
      let removedWidget = !state.widget;
      return {
        childNodes: state.structure ?? [],
        get textContent() { return removedWidget ? state.text ?? '' : 'provider suggestion'; },
        querySelectorAll: selector => {
          assert.match(selector, /ProseMirror-widget/);
          return state.widget ? [{remove: () => {removedWidget = true;}}] : [];
        },
        querySelector: selector => {
          assert.equal(selector, '[contenteditable="false"]');
          return state.nonEditable ? {} : null;
        },
      };
    },
  };
  return {
    defaultView: {getComputedStyle: button => ({visibility: state.stop === 'css-hidden' ? 'hidden' : 'visible'})},
    querySelectorAll: selector => {
    if (state.unreadable) throw Error('unknown document');
    if (selector === 'input[type="file"]') return state.files ?? [{files:[]}];
    if (selector === 'button') return state.stop ? [{
      hidden: state.stop === 'hidden' || state.stop === 'overridden-hidden',
      getAttribute: name => state.stop === 'bare-label' ? (name === 'aria-label' ? 'Stop' : null) : name === 'data-testid' ? 'stop-button' : null,
      ...(state.stop === 'unknown-layout' ? {} : {getClientRects: () => state.stop === 'hidden' ? [] : [{}]}),
    }] : [];
    assert.match(selector, /#prompt-textarea/);
    return Array(state.editors ?? 1).fill(editor);
  }};
}

test('exact composer observes selected files, upload previews, text and ambiguous DOM', () => {
  for (const [state, expected] of [
    [{}, true],
    [{widget:true}, true],
    [{textarea:true}, true],
    [{text:'ordinary draft'}, false],
    [{textarea:true,text:'ordinary textarea draft'}, false],
    [{text:' '}, false],
    [{files:[{files:[{}]}]}, false],
    [{files:[{files:[]},{files:[{}]}]}, false],
    [{preview:true}, false],
    [{embedded:true}, false],
    [{nonEditable:true}, false],
    [{editors:0}, false],
    [{editors:2}, false],
    [{noForm:true}, false],
    [{disabled:true}, false],
    [{files:[{files:null}]}, false],
    [{files:[{}]}, false],
    [{unreadable:true}, false],
  ]) assert.equal(observeEmptyReloadDraft(fixture(state)), expected, JSON.stringify(state));
});

test('the whole page is not clear with an active or malformed stream or stop control', () => {
  for (const [state, streams, expected] of [
    [{}, undefined, true],
    [{stop:'bare-label'}, 0, false],
    [{}, null, true],
    [{}, 0, true],
    [{}, 1, false],
    [{}, '0', false],
    [{}, NaN, false],
    [{stop:true}, 0, false],
    [{preview:true}, 0, false],
  ]) assert.equal(reloadPageClear(fixture(state), streams), expected, JSON.stringify([state,streams]));
});

test('late owner input or a newly active stream stops the actual scheduled reload', () => {
  for (const [late, lateStreams, expectedLoads] of [
    [{}, 0, 1],
    [{text:'owner typed after probe'}, 0, 0],
    [{files:[{files:[{}]}]}, 0, 0],
    [{preview:true}, 0, 0],
    [{structure:[paragraph(br()),paragraph(br())]}, 0, 0],
    [{structure:[paragraph(element('SPAN'))]}, 0, 0],
    [{editors:0}, 0, 0],
    [{}, 1, 0],
    [{stop:true}, 0, 0],
  ]) {
    const state = {};
    const doc = fixture(state);
    let streams = 0, loads = 0;
    const timers = [];
    const defer = (callback, delay) => {assert.equal(delay, 0); timers.push(callback);};
    assert.equal(scheduleGuardedReload(() => reloadPageClear(doc, streams), defer, () => loads++), true);
    assert.equal(loads, 0);
    assert.equal(timers.length, 1);
    Object.assign(state, late);
    streams = lateStreams;
    timers[0]();
    assert.equal(loads, expectedLoads, JSON.stringify([late,lateStreams]));
  }
  // A draft that exists at the first check is not even scheduled.
  assert.equal(scheduleGuardedReload(() => reloadPageClear(fixture({preview:true}), 0),
    () => assert.fail('draft cannot schedule a reload'), () => assert.fail('draft cannot reload')), false);
});

const element = (tagName, ...childNodes) => ({tagName, childNodes, nodeType:1});
const br = () => element('BR');
const paragraph = (...children) => element('P', ...children);

test('empty textContent alone cannot authorize destroying structural owner input', () => {
  const cases = [
    [[], true],
    [[br()], true],
    [[paragraph()], true],
    [[paragraph(br())], true],
    [[paragraph(br(), br())], false],
    [[paragraph(br()), paragraph(br())], false],
    [[br(), br()], false],
    [[element('DIV')], false],
    [[paragraph(element('SPAN'))], false],
  ];
  for (const [structure, expected] of cases) {
    const doc = fixture({structure});
    assert.equal(observeEmptyReloadDraft(doc), expected, JSON.stringify(structure));
    let loads = 0;
    const timers = [];
    const scheduled = scheduleGuardedReload(() => reloadPageClear(doc,0), cb=>timers.push(cb), () => loads++);
    assert.equal(scheduled, expected, JSON.stringify(structure));
    timers.forEach(run => run());
    assert.equal(loads, expected ? 1 : 0, JSON.stringify(structure));
  }
});

test('exact composed Rust reload expressions preserve structural markup and late changes', () => {
  for (const structure of [[paragraph(br()),paragraph(br())],[paragraph(element('SPAN'))]]) {
    let loads=0;
    const timers=[];
    const context={document:fixture({structure}),__bezbrowserChatgptNetworkStreams:0,
      setTimeout: f=>timers.push(f),location:{reload:()=>loads++}};
    assert.equal(runInNewContext(emitted('page_clear_js'),context),false);
    assert.equal(runInNewContext(emitted('reload_js'),context),false);
    assert.equal(timers.length,0);
    assert.equal(loads,0);
  }
  const state={structure:[paragraph(br())]}, timers=[];
  let loads=0;
  const context={document:fixture(state),__bezbrowserChatgptNetworkStreams:0,
    setTimeout: f=>timers.push(f),location:{reload:()=>loads++}};
  assert.equal(runInNewContext(emitted('reload_js'),context),true);
  state.structure=[paragraph(br()),paragraph(br())];
  timers[0]();
  assert.equal(loads,0);
  state.structure=[paragraph(br())];
  assert.equal(runInNewContext(emitted('reload_js'),context),true);
  timers[1]();
  assert.equal(loads,1);
});

test('actual emitted reload permits the idle repeat fixture hidden Stop, but not an active or uncertain Stop', () => {
  // browser_adapter_fixture.mjs renderPage/installPage: one empty contenteditable,
  // empty file picker, Stop remains in the form with hidden=true while no input runs.
  const state={structure:[], files:[{files:[]}], stop:'hidden'};
  const timers=[];
  let loads=0;
  const context={document:fixture(state),__bezbrowserChatgptNetworkStreams:0,
    setTimeout:f=>timers.push(f),location:{reload:()=>loads++}};
  assert.equal(runInNewContext(emitted('page_clear_js'),context),true);
  assert.equal(runInNewContext(emitted('reload_js'),context),true);
  timers[0]();
  assert.equal(loads,1);
  // A hidden attribute overridden by layout is not a safe observation.
  for (const stop of [true,'overridden-hidden','unknown-layout']) {
    state.stop=stop;
    assert.equal(runInNewContext(emitted('page_clear_js'),context),false);
    assert.equal(runInNewContext(emitted('reload_js'),context),false);
  }
  state.stop='css-hidden';
  assert.equal(runInNewContext(emitted('reload_js'),context),true);
  state.stop=true;
  timers[1]();
  assert.equal(loads,1,'a newly visible Stop cancels the scheduled effect');
});

test('a chat back from the archive is loaded again only without a box, a stream or another chat', () => {
  for (const [path, box, streams, expected] of [
    ['/c/a', null, 0, 1],
    ['/c/b', null, 0, 0],
    ['/c/a', {}, 0, 0],
    ['/c/a', null, 1, 0],
  ]) {
    let loads=0;
    const context={document:{querySelector:()=>box},__bezbrowserChatgptNetworkStreams:streams,
      setTimeout:f=>f(),location:{pathname:path,reload:()=>loads++}};
    runInNewContext(emitted('boxless_reload_js'),context)('a');
    assert.equal(loads,expected,`${path} ${streams}`);
  }
});
