import {expect,it} from 'vitest';
import plugin,{askHerder,fillKeys,hideKeys} from '../integrations/opencode/agent-herder-keys.js';

// Herder is a stand-in here: what it answers is tested in Rust (found_keys_hook).
const asked:any[]=[];
const herder=(answer:object)=>async(event:any)=>{asked.push(event);return answer};
const mark='<secret:found-api-key-00000000aa>';

it('gives a tool the key in place of its mark',async()=>{
 const event:any={tool:'shell',input:{command:`echo ${mark}`}};
 await fillKeys(event,herder({updatedInput:{command:'echo KEY'}}) as any);
 expect(event.input).toEqual({command:'echo KEY'});
 expect(asked.pop()).toEqual({hook_event_name:'PreToolUse',tool_name:'shell',tool_input:{command:`echo ${mark}`}});
});
it('does not ask about an input without a mark',async()=>{
 const event:any={tool:'shell',input:{command:'ls'}};
 await fillKeys(event,(async()=>{throw new Error('asked')}) as any);
 expect(event.input).toEqual({command:'ls'});
});
it('names a tool that is not of OpenCode as one of an MCP server',async()=>{
 await fillKeys({tool:'mail_send',input:{text:mark}},herder({}) as any);
 expect(asked.pop().tool_name).toBe('mcp__mail_send');
});
it('stops a call that herder refuses',async()=>{
 await expect(fillKeys({tool:'write',input:{content:mark}},herder({permissionDecision:'deny',permissionDecisionReason:'read it again'}) as any)).rejects.toThrow('read it again');
});
it('hides keys in a result and in the message of a failed tool',async()=>{
 const done:any={tool:'read',status:'completed',result:{content:'KEY'}};
 await hideKeys(done,herder({updatedToolOutput:{content:mark}}) as any);
 expect(done.result).toEqual({content:mark});
 const failed:any={tool:'read',status:'error',error:{message:'KEY'}};
 await hideKeys(failed,herder({updatedToolOutput:{message:mark}}) as any);
 expect(failed.error).toEqual({message:mark});
});
it('keeps pictures and files of a result as they are and does not send them',async()=>{
 const file={type:'file',uri:'data:image/png;base64,KEY',mime:'image/png'};
 const event:any={tool:'read',status:'completed',result:{content:[{type:'text',text:'KEY'},file,{type:'text',text:'end'}]}};
 await hideKeys(event,(async(e:any)=>({updatedToolOutput:JSON.parse(JSON.stringify(e.tool_response).replaceAll('KEY','MARK'))})) as any);
 expect(event.result).toEqual({content:[{type:'text',text:'MARK'},file,{type:'text',text:'end'}]});
});
it('changes nothing without herder or with a broken answer',async()=>{
 for(const script of ['exit 1','echo nonsense','cat >/dev/null; echo null']) expect(await askHerder({},script)).toEqual({});
 const event:any={tool:'read',status:'completed',result:{content:'text'}};
 await hideKeys(event,((e:object)=>askHerder(e,'exit 1')) as any);
 expect(event.result).toEqual({content:'text'});
});
it('hands the event to the program and takes its answer',async()=>{
 expect(await askHerder({a:1},`read line; [ "$line" = '{"a":1}' ] && echo '{"hookSpecificOutput":{"updatedToolOutput":"MARK"}}'`)).toEqual({updatedToolOutput:'MARK'});
});
it('sets both hooks of OpenCode 2',async()=>{
 const names:string[]=[];
 await plugin.setup({tool:{hook:async(name:string)=>{names.push(name)}}} as any);
 expect(names).toEqual(['execute.before','execute.after']);
});
