import {describe,expect,it} from "vitest";
import {mkdtemp,readFile,rm} from "node:fs/promises";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {McpServer} from "@modelcontextprotocol/sdk/server/mcp.js";
import {registerFleetFileTools} from "../src/mesh/fleet-file-tools.js";

function tools(transport:{call(...args:any[]):Promise<unknown>},hostId="local-host"){
 const server=new McpServer({name:"test",version:"1"});
 registerFleetFileTools(server,{transport:transport as any,hostId});
 return server;
}

describe("fleet file tools",()=>{
 it("executes and reads/writes on the local host",async()=>{
  const root=await mkdtemp(join(tmpdir(),"herder-file-tools-"));
  try{
   const server=tools({call:async()=>{throw new Error("unexpected remote call");}});
   const file=join(root,"nested","value.txt");
   const write=await (server as any)._registeredTools.write_file.handler({target:{hostId:"local-host"},path:file,content:"hello"});
   expect(write.structuredContent).toMatchObject({written:true,bytes:5});
   const read=await (server as any)._registeredTools.read_file.handler({target:{hostId:"local-host"},path:file});
   expect(read.structuredContent.content).toBe("hello");
   const exec=await (server as any)._registeredTools.host_exec.handler({target:{hostId:"local-host"},command:"cat",args:[file]});
   expect(exec.structuredContent).toMatchObject({exitCode:0,stdout:"hello"});
   expect(await readFile(file,"utf8")).toBe("hello");
  }finally{await rm(root,{recursive:true,force:true});}
 });

 it("routes every remote operation through the authenticated transport",async()=>{
  const calls:any[]=[];
  const server=tools({call:async(...args:any[])=>{calls.push(args);return {hostId:"server-44",content:"remote"};}});
  const target={hostId:"server-44"};
  await (server as any)._registeredTools.host_exec.handler({target,command:"node",args:["-v"]});
  await (server as any)._registeredTools.read_file.handler({target,path:"/tmp/a"});
  await (server as any)._registeredTools.write_file.handler({target,path:"/tmp/a",content:"x"});
  expect(calls.map(call=>call.slice(0,3))).toEqual([
   ["mcp:shell:server-44:AgentHerder","host_exec",expect.objectContaining({target,command:"node"})],
   ["mcp:shell:server-44:AgentHerder","read_file",expect.objectContaining({target,path:"/tmp/a"})],
   ["mcp:shell:server-44:AgentHerder","write_file",expect.objectContaining({target,path:"/tmp/a",content:"x"})],
  ]);
 });
});
