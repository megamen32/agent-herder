import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';

const [composer, source] = await Promise.all(['composer.js','foreign-draft.js']
  .map(file => readFile(new URL(file, import.meta.url), 'utf8')));
const {foreignDraftPlan, readableForeignDraft} = vm.runInNewContext(
  composer + '\n' + source + '\n;({foreignDraftPlan,readableForeignDraft})', {TextEncoder, TextDecoder});

test('foreign draft decisions are fail closed', () => {
  const base = {available:true, clean:true, settled:true, readable:true, text:'ёж\n—',
    action:'capture', saved:'ёж\n—', prior:'our prompt'};
  for (const [name, facts, expected] of [
    ['safe capture', {}, 'save'], ['empty capture', {text:''}, 'empty'],
    ['unavailable', {available:false}, 'refuse'], ['busy', {settled:false}, 'refuse'],
    ['attachments', {clean:false}, 'attachments'], ['partial read', {readable:false}, 'refuse'],
    ['clear exact copy', {action:'clear'}, 'clear'],
    ['concurrent edit', {action:'clear',text:'changed'}, 'refuse'],
    ['no clear empty', {action:'clear',text:'',saved:''}, 'refuse'],
    ['already restored', {action:'restore'}, 'already'],
    ['restore empty', {action:'restore',text:''}, 'insert'],
    ['replace own known prompt', {action:'restore',text:'our prompt'}, 'replace'],
    ['do not overwrite new foreign draft', {action:'restore',text:'newer'}, 'refuse'],
    ['do not replace without prior', {action:'restore',text:'our prompt',prior:null}, 'refuse'],
    ['attachment after save', {action:'restore',clean:false}, 'attachments'],
  ]) assert.equal(foreignDraftPlan({...base,...facts}), expected, name);
});

const text = value => ({nodeType:3,textContent:value});
const br = {tagName:'BR',textContent:'',children:[],childNodes:[]};
const p = (...nodes) => ({tagName:'P',children:nodes.filter(n=>n.nodeType!==3),childNodes:nodes,
  textContent:nodes.map(n=>n.textContent).join('')});
const editor = (nodes, innerText) => ({childNodes:nodes,innerText,
  textContent:nodes.map(n=>n.textContent).join('')});
test('read only fully representable plain drafts', () => {
  for (const [name, el, expected] of [
    ['textarea', {value:'ёж\n— …'}, 'ёж\n— …'],
    ['one text node', editor([text('hello')],'hello'), 'hello'],
    ['paragraphs with blank line', editor([p(text('a')),p(br),p(text('b'))],'a\n\n\nb'), 'a\n\nb'],
    ['empty placeholder BR', editor([br],'\n'), ''],
    ['empty ProseMirror paragraph', editor([p(br)],'\n'), ''],
    ['line break', editor([text('a'),br,text('b')],'a\nb'), 'a\nb'],
    ['unreadable markup', editor([{tagName:'IMG',textContent:''}],'') , null],
    ['text differs from rendered draft', editor([text('a')],'b'), null],
    ['unsupported NUL', editor([text('a\0b')],'a\0b'), null],
    ['carriage return', {value:'a\rb'}, null],
    ['textarea malformed utf16', {value:'\ud800'}, null],
    ['malformed utf16', editor([text('\ud800')],'\ud800'), null],
  ]) assert.equal(readableForeignDraft(el),expected,name);
});
