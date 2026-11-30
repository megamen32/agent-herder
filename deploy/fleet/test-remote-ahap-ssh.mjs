import {test} from 'node:test';
import assert from 'node:assert/strict';
import {mkdtempSync,writeFileSync,chmodSync,symlinkSync,rmSync} from 'node:fs';
import os from 'node:os';import path from 'node:path';
import {loadConfig,sshArgs} from './remote-ahap-ssh.mjs';
const good={host:'192.168.2.5',user:'roomhacker',port:22,nodeRef:'server-44',kind:'opencode',remoteNode:'/usr/bin/node',remoteRunner:'/home/roomhacker/a.mjs',remoteHome:'/home/roomhacker',remoteCwd:'/home/roomhacker',remoteRunnerSha256:'a'.repeat(64),opencodeBaseUrl:'http://127.0.0.1:12345/'};
function fixture(fn){const d=mkdtempSync(path.join(os.tmpdir(),'ahap-ssh-'));try{fn(d)}finally{rmSync(d,{recursive:true,force:true})}}
test('private pinned configuration produces batch strict SSH without secret in argv',()=>fixture(d=>{const p=path.join(d,'config');writeFileSync(p,JSON.stringify(good),{mode:0o600});const args=sshArgs(loadConfig(p));assert.ok(args.includes('BatchMode=yes'));assert.ok(args.includes('StrictHostKeyChecking=yes'));assert.ok(args.at(-1).includes(good.remoteRunnerSha256));assert.equal(args.at(-2),'roomhacker@192.168.2.5')}));
test('rejects nonprivate and symlink config',()=>fixture(d=>{const p=path.join(d,'config');writeFileSync(p,JSON.stringify(good),{mode:0o600});chmodSync(p,0o644);assert.throws(()=>loadConfig(p));chmodSync(p,0o600);const s=path.join(d,'symlink');symlinkSync(p,s);assert.throws(()=>loadConfig(s))}));
test('rejects command injection, remote nonloopback and secrets in config',()=>fixture(d=>{const p=path.join(d,'config');for(const patch of [{remoteRunner:'/tmp/x;id'},{host:'x;id'},{opencodeBaseUrl:'http://example.com:3/'},{password:'secret'},{remoteRunnerSha256:'oops'}]){writeFileSync(p,JSON.stringify({...good,...patch}),{mode:0o600});assert.throws(()=>loadConfig(p))}}));

test('normalizes URL before constructing remote shell command',()=>fixture(d=>{const p=path.join(d,'config');writeFileSync(p,JSON.stringify({...good,opencodeBaseUrl:'  http://127.0.0.1:12345/  '}),{mode:0o600});const args=sshArgs(loadConfig(p));assert.ok(args.at(-1).includes('AHAP_OPENCODE_BASE_URL=http://127.0.0.1:12345/ '));assert.ok(!args.at(-1).includes('URL=  '))}));

test('codex socket must be explicit and shell safe',()=>fixture(d=>{const p=path.join(d,'config');const {opencodeBaseUrl,...base}=good;writeFileSync(p,JSON.stringify({...base,kind:'codex',codexSocket:'/run/user/1000/codex.sock'}),{mode:0o600});const a=sshArgs(loadConfig(p));assert.ok(a.at(-1).includes('AHAP_CODEX_SOCKET=/run/user/1000/codex.sock'));writeFileSync(p,JSON.stringify({...base,kind:'codex',codexSocket:'/tmp/x;id'}),{mode:0o600});assert.throws(()=>loadConfig(p))}));

test('optional Codex model is pinned exactly and unsafe models fail closed',()=>fixture(d=>{const p=path.join(d,'config');const {opencodeBaseUrl,...base}=good;const config={...base,kind:'codex',codexSocket:'/run/user/1000/codex.sock'};writeFileSync(p,JSON.stringify(config),{mode:0o600});assert.ok(!sshArgs(loadConfig(p)).at(-1).includes('AHAP_CODEX_MODEL='));writeFileSync(p,JSON.stringify({...config,model:'gpt-6.1-terra'}),{mode:0o600});assert.ok(sshArgs(loadConfig(p)).at(-1).includes(' AHAP_CODEX_MODEL=gpt-6.1-terra '));for(const model of ['gpt-6.1-terra;id','foo bar','',null,'$(id)','-bad']){writeFileSync(p,JSON.stringify({...config,model}),{mode:0o600});assert.throws(()=>loadConfig(p))}writeFileSync(p,JSON.stringify({...good,model:'gpt-6.1-terra'}),{mode:0o600});assert.throws(()=>loadConfig(p))}));

test('Codex allow-list preserves the default and validates every SSH argument', () => fixture(d => {
  const p = path.join(d, 'config');
  const {opencodeBaseUrl, ...common} = good;
  const config = {...common, kind: 'codex', codexSocket: '/run/user/1000/codex.sock', model: 'terra'};
  for (const allowedModels of [['sol'], ['terra', 'sol;false'], ['terra', 'terra'], []]) {
    writeFileSync(p, JSON.stringify({...config, allowedModels}), {mode: 0o600});
    assert.throws(() => loadConfig(p));
  }
  writeFileSync(p, JSON.stringify({...config, allowedModels: ['terra', 'sol', 'astra']}), {mode: 0o600});
  assert.match(sshArgs(loadConfig(p)).at(-1), / AHAP_CODEX_ALLOWED_MODELS=terra,sol,astra /);
}));
