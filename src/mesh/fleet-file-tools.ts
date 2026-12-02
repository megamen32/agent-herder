import {execFile} from "node:child_process";
import {hostname} from "node:os";
import {promises as fs} from "node:fs";
import {dirname} from "node:path";
import {promisify} from "node:util";
import {z} from "zod";
import type {McpServer} from "@modelcontextprotocol/server";
import type {GptAdminTransport} from "./gptadmin.js";
import {unwrapResult} from "./protocol.js";

const execFileAsync=promisify(execFile);
const MAX_FILE_BYTES=1024*1024;
const hostId=z.string().min(1).max(512).regex(/^[A-Za-z0-9][A-Za-z0-9._-]*$/);
const path=z.string().min(1).max(4096).refine(value=>value.startsWith("/")&&!/[\x00-\x1f\x7f]/.test(value),"Absolute POSIX path required");
const target=z.object({hostId}).strict();
const reply=(value:Record<string,unknown>)=>({structuredContent:value,content:[{type:"text" as const,text:JSON.stringify(value)}]});

const execSchema=z.object({target,command:z.string().min(1).max(4096),args:z.array(z.string().max(4096)).max(64).default([]),cwd:path.optional(),timeoutMs:z.number().int().min(100).max(120000).default(30000)}).strict();
const readSchema=z.object({target,path}).strict();
const writeSchema=z.object({target,path,content:z.string().max(MAX_FILE_BYTES),mode:z.number().int().min(0).max(0o777).optional()}).strict();

async function localExec(input:z.infer<typeof execSchema>,localHostId:string):Promise<Record<string,unknown>>{
 if(input.target.hostId!==localHostId)throw new Error("fleet_file_target_mismatch");
 try{
  const result=await execFileAsync(input.command,input.args,{cwd:input.cwd,timeout:input.timeoutMs,maxBuffer:MAX_FILE_BYTES,windowsHide:true});
  return {hostId:localHostId,exitCode:0,stdout:result.stdout,stderr:result.stderr};
 }catch(error){
  const failure=error as {code?:number|string;stdout?:string;stderr?:string;signal?:string};
  return {hostId:localHostId,exitCode:typeof failure.code==="number"?failure.code:null,stdout:failure.stdout??"",stderr:failure.stderr??"",signal:failure.signal??null};
 }
}

async function localRead(input:z.infer<typeof readSchema>,localHostId:string):Promise<Record<string,unknown>>{
 if(input.target.hostId!==localHostId)throw new Error("fleet_file_target_mismatch");
 const data=await fs.readFile(input.path,"utf8");
 if(Buffer.byteLength(data)>MAX_FILE_BYTES)throw new Error("fleet_file_size_limit");
 return {hostId:localHostId,path:input.path,content:data};
}

async function localWrite(input:z.infer<typeof writeSchema>,localHostId:string):Promise<Record<string,unknown>>{
 if(input.target.hostId!==localHostId)throw new Error("fleet_file_target_mismatch");
 await fs.mkdir(dirname(input.path),{recursive:true});
 await fs.writeFile(input.path,input.content,{encoding:"utf8",mode:input.mode});
 return {hostId:localHostId,path:input.path,bytes:Buffer.byteLength(input.content),written:true};
}

export function registerFleetFileTools(server:McpServer,deps:{transport:GptAdminTransport;hostId?:string}):void{
 const localHostId=deps.hostId??hostname();
 const remote=async(targetHost:string,tool:string,args:Record<string,unknown>)=>unwrapResult(await deps.transport.call(`mcp:shell:${targetHost}:AgentHerder`,tool,args));
 server.registerTool("host_exec",{description:"Run one executable on the addressed authenticated fleet host without a shell.",inputSchema:execSchema},async input=>reply(input.target.hostId===localHostId?await localExec(input,localHostId):await remote(input.target.hostId,"host_exec",input)));
 server.registerTool("read_file",{description:"Read one UTF-8 file from the addressed authenticated fleet host.",inputSchema:readSchema},async input=>reply(input.target.hostId===localHostId?await localRead(input,localHostId):await remote(input.target.hostId,"read_file",input)));
 server.registerTool("write_file",{description:"Write one UTF-8 file on the addressed authenticated fleet host.",inputSchema:writeSchema},async input=>reply(input.target.hostId===localHostId?await localWrite(input,localHostId):await remote(input.target.hostId,"write_file",input)));
}
