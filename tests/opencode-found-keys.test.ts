import {chmod,mkdir,mkdtemp,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';import {join} from 'node:path';import {afterEach,beforeEach,expect,it,vi} from 'vitest';

// The hook program is a stand-in here: what herder answers is tested in Rust (found_keys_hook).
let root:string;
beforeEach(async()=>{root=await mkdtemp(join(tmpdir(),'opencode-keys-'));vi.stubEnv('AGENT_HERDER_ROOT',root);vi.resetModules();
 vi.spyOn(globalThis,'fetch').mockResolvedValue({ok:true,status:200,json:async()=>({})} as any);});
afterEach(async()=>{vi.unstubAllEnvs();vi.restoreAllMocks();await rm(root,{recursive:true,force:true})});
async function hooks(program?:string){
 if(program){const dir=join(root,'plugins/agent-herder/scripts');await mkdir(dir,{recursive:true});const file=join(dir,'hook.sh');await writeFile(file,`#!/bin/sh\n${program}\n`);await chmod(file,0o755)}
 const plugin=await import('../integrations/opencode/agent-herder-autopilot.js');
 return plugin.default.server({directory:root,$:undefined,client:{}} as any) as any;
}
const answer=(output:object)=>`cat >"$0.in"; printf '%s' '${JSON.stringify({hookSpecificOutput:output})}'`;

it('shows the model what the hook makes of a result and keeps the rest of it',async()=>{
 const h=await hooks(answer({updatedToolOutput:{output:'MARK',metadata:{output:'MARK',exit:3}}}));
 const image={type:'file'};const out:any={title:'t',output:'KEY',metadata:{output:'KEY',exit:3},attachments:[image]};
 await h['tool.execute.after']({sessionID:'s',tool:'bash',args:{}},out);
 expect(out).toEqual({title:'t',output:'MARK',metadata:{output:'MARK',exit:3},attachments:[image]});
});
it('gives a tool the key in place of its mark, and the model its own words back',async()=>{
 const h=await hooks(answer({updatedInput:{command:'echo KEY'}}));const marked='echo <secret:found-api-key-00000000aa>';const out={args:{command:marked}};
 await h['tool.execute.before']({sessionID:'s',tool:'bash',callID:'c'},out);expect(out.args.command).toBe('echo KEY');
 const failed={messages:[{info:{role:'assistant'},parts:[{type:'tool',callID:'c',state:{status:'error',input:{...out.args}}}]}]};
 await h['experimental.chat.messages.transform']({},failed);expect(failed.messages[0].parts[0].state.input.command).toBe(marked);
 await h['tool.execute.after']({sessionID:'s',tool:'bash',callID:'c',args:out.args},{output:''});expect(out.args.command).toBe(marked);
});
it('stops a call that the hook refuses',async()=>{
 const h=await hooks(answer({permissionDecision:'deny',permissionDecisionReason:'read it again'}));
 await expect(h['tool.execute.before']({sessionID:'s',tool:'write'},{args:{filePath:'/a',content:'<secret:found-api-key-00000000aa>'}})).rejects.toThrow('read it again');
});
it('goes on as before without herder',async()=>{
 const h=await hooks();const out={output:'text'};await h['tool.execute.after']({sessionID:'s',tool:'bash',args:{}},out);expect(out.output).toBe('text');
});
