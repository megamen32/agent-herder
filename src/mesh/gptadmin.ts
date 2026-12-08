import {meshDiscoveryTimeoutMs} from "./discovery-timeout.js";
import {createHash} from "node:crypto";
import {hostname} from "node:os";
import {CoordinationDeliveryBudget} from "../coordination-delivery-budget.js";
import {normalizeHostId} from "../coordination-notes.js";
import {addressKey,isBrowserMeshHarness,parseNativeReceipt,unwrapResult,type MeshAddress,type MeshSession,type NativeReceipt} from "./protocol.js";
import {inventoryHarnesses} from "./inventory.js";
import type {FleetSessionControl,FleetSessionResponse} from './fleet-session-control.js';
import {checkDeliveryModel,deliveryRefusalText,type ProjectModelPolicyStateProvider} from "../project-model-delivery-gate.js";
import {coordinationNotes} from "../coordination-notes.js";
import {compactAutomaticMessage} from "../long-messages.js";
import {MINIMAX_CODE_HARNESS} from "./native-minimax-code.js";
import {CanonicalHerderError,type CanonicalAutomationClient,type CanonicalSessionRef} from "../canonical-herder.js";
import {canonicalBrowserModelRefusal,readCanonicalBrowserReceipt} from "./canonical-browser-delivery.js";
import {FleetAttachmentFrameTooLarge,hasMeshMessage,type MeshInlineAttachment} from "./delivery-schema.js";
import type {MeshDeliveryLedger} from "./delivery-ledger.js";

/** Supplied by the authenticated consumer; mesh does not mint tokens or bypass profiles. */
export interface GptAdminTransport {
  discover():Promise<unknown>;
  /** One bounded page from the existing native node metadata observer. */
  readSessionPage?(target:string,cursor?:string,limit?:number):Promise<unknown>;
  /** Optional owner-direct read; no session mutation or token mint. */
  readSession?(target:string,harness:string,sessionId:string):Promise<unknown>;
  /** Exact owner HTTP {hostId, details}, including history or its unavailability. */
  readSessionDetails?(target:string,harness:string,sessionId:string):Promise<unknown>;
  requestSession?(target:string,harness:string,sessionId:string,control:FleetSessionControl):Promise<FleetSessionResponse>;
  schema(target:string):Promise<unknown>;
  call(target:string,tool:string,args:Record<string,unknown>,idempotencyKey?:string):Promise<unknown>;
}
export interface MeshDelivery {target:MeshAddress;sender:MeshAddress;inputId:string;message:string;attachments?:MeshInlineAttachment[]}
export interface MeshHostReceipt {hostId:string;target?:string;state:"available"|"unavailable";reason?:string;complete?:boolean;harnesses?:unknown[]}
export interface MeshDiscovery {sessions:MeshSession[];hosts:MeshHostReceipt[];complete:boolean;limited:boolean}
type DeliveryReceipt=NativeReceipt & {reason?:string};
type Route={target:string;tool:"deliver_envelope"|"send_message"|"mesh_deliver";nativeIds:Set<string>;projects:Map<string,string|null>;browserBinding?:CanonicalSessionRef;browserInlineAttachments?:boolean};
export function canonicalMeshHostId(value:string):string{
  const raw=value.trim(),lower=raw.toLowerCase();
  if(lower==="localhost"||lower==="127.0.0.1"||lower==="::1"||lower==="[::1]"
    ||lower==="remote-ssh-discovered:104.bezrabotnyi.com"||lower==="104.bezrabotnyi.com"
    ||lower==="remote-ssh-discovered:44.bezrabotnyi.com"||lower==="44.bezrabotnyi.com"
    ||lower==="remote-ssh-discovered:88.bezrabotnyi.com"||lower==="88.bezrabotnyi.com"
    ||lower===hostname().toLowerCase()) return normalizeHostId(raw,hostname());
  return raw;
}
const shortReason=(value:string)=>value.slice(0,192).replace(/[\x00-\x1f\x7f]/g,"").slice(0,96);
const display=(value:unknown,limit:number,fallback="")=>typeof value==="string"?value.slice(0,limit*2).replace(/[\x00-\x1f\x7f]/g,"").slice(0,limit):fallback;
export function projectPeerSession(raw:unknown,hostId:string):MeshSession|null{
  if(!raw||typeof raw!=="object")return null;
  const s=raw as Record<string,unknown>,a=s.address as Record<string,unknown>|undefined,p=s.project as Record<string,unknown>|undefined;
  if(!a||!p||a.hostId!==hostId||typeof a.harness!=="string"||a.harness.length>64||!inventoryHarnesses.includes(a.harness)||typeof a.nativeSessionId!=="string")return null;
  const address={hostId,harness:a.harness,nativeSessionId:a.nativeSessionId};
  try{addressKey(address);}catch{return null;}
  // Paths and identity are evidence, not display text: reject, never truncate.
  for(const cwd of [p.launchCwd,p.currentCwd])if(cwd!==null&&(typeof cwd!=="string"||!cwd||cwd.length>4096||/[\x00-\x1f\x7f]/.test(cwd)||!(/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(cwd))))return null;
  if(p.hostId!==undefined&&(typeof p.hostId!=="string"||!p.hostId||p.hostId.length>512||/[\x00-\x1f\x7f]/.test(p.hostId)))return null;
  if(p.expiresAt!==undefined&&(typeof p.expiresAt!=="string"||!Number.isFinite(Date.parse(p.expiresAt))))return null;
  const model=display(s.model,128);
  return {address,project:{launchCwd:p.launchCwd as string|null,currentCwd:p.currentCwd as string|null,source:display(p.source,64,"unverified")||"unverified",...(typeof p.hostId==="string"?{hostId:p.hostId}:{}),...(typeof p.expiresAt==="string"?{expiresAt:p.expiresAt}:{})},status:display(s.status,32,"unknown")||"unknown",title:display(s.title,160),lastActivity:display(s.lastActivity,64),...(typeof s.createdAt === "string" && s.createdAt.length <= 64 && Number.isFinite(Date.parse(s.createdAt)) ? {createdAt:s.createdAt} : {}),...(model?{model}:{})};
}
function compactHarnesses(rows:unknown[]):{rows:unknown[];partial:boolean}{
  const result:unknown[]=[];const seen=new Set<string>();let partial=rows.length>32;
  for(const row of rows.slice(0,32)){
    if(!row||typeof row!=="object"){partial=true;continue;}
    const h=row as Record<string,unknown>;
    if(typeof h.harness!=="string"||!inventoryHarnesses.includes(h.harness)||seen.has(h.harness)){partial=true;continue;}
    seen.add(h.harness);
    const discovery=typeof h.discovery==="string"&&["available","unavailable","not_observed"].includes(h.discovery)?h.discovery:"not_observed";
    const delivery=typeof h.delivery==="string"&&["available","unsupported","unverified"].includes(h.delivery)?h.delivery:"unverified";
    if(discovery!==h.discovery||delivery!==h.delivery)partial=true;
    result.push({harness:h.harness,discovery,delivery,...(typeof h.reason==="string"?{reason:shortReason(h.reason)}:{})});
  }
  return {rows:result,partial};
}

export class GptAdminMesh {
  private routes=new Map<string,Route>();
  private readonly budget=new CoordinationDeliveryBudget();
  private readonly inputs=new Map<string,{digest:string;result:Promise<DeliveryReceipt>}>();
  constructor(private readonly hub:GptAdminTransport,private readonly deadlineMs=meshDiscoveryTimeoutMs()+10000,private readonly deliveryPolicy?:ProjectModelPolicyStateProvider,
    private readonly browserOwner?:{client:CanonicalAutomationClient;ledger:MeshDeliveryLedger}){}
  private async bounded<T>(read:Promise<T>,timeoutMs=this.deadlineMs):Promise<T>{
    let timer:ReturnType<typeof setTimeout>|undefined;
    try {return await Promise.race([read,new Promise<never>((_,reject)=>{timer=setTimeout(()=>reject(new Error("mesh_read_deadline")),Math.max(1,timeoutMs));})]);}
    finally {if(timer)clearTimeout(timer);}
  }
  async discover(limit=12):Promise<MeshDiscovery>{
    if(!Number.isInteger(limit)||limit<1||limit>12)throw new Error("Mesh discovery limit must be 1..12");
    const deadline=Date.now()+this.deadlineMs+10000;
    const read=<T>(operation:()=>Promise<T>)=>{const remaining=deadline-Date.now();if(remaining<=0)throw new Error("mesh_read_deadline");return this.bounded(operation(),Math.min(this.deadlineMs,remaining));};
    const discovery=unwrapResult(await read(()=>this.hub.discover()));
    if(!Array.isArray(discovery.servers))throw new Error("GPTAdmin discovery has no target list");
    const servers=discovery.servers as Array<{server_id:string;kind:string;name?:string;status:string}>;
    const shells=servers.filter(s=>s.kind==="virtual_shell"&&s.server_id.startsWith("shell:"));
    const candidates=servers.filter(s=>s.kind==="child_mcp"&&/^mcp:shell:/.test(s.server_id)&&/herder|harness.?mesh/i.test(`${s.name||""} ${s.server_id}`));
    const selected=new Map<string,typeof candidates[number]>();
    for(const s of candidates){const host=s.server_id.slice(10,s.server_id.lastIndexOf(":"));const prior=selected.get(host);if(!prior||/mesh/i.test(s.server_id))selected.set(host,s);}
    const hosts:MeshHostReceipt[]=shells.map(s=>({hostId:s.server_id.slice(6),state:"unavailable",reason:s.status!=="online"?"host_offline":"mesh_child_not_registered"}));
    const sessions:MeshSession[]=[];let peerLimited=false;
    const freshRoutes=new Map<string,Route>();
    const peers=[...selected.entries()].slice(0,12);
    // Fixed maximum twelve peers share one whole-discovery deadline. A slow
    // peer cannot defer the local result into a later batch beyond client timeout.
    await Promise.all(peers.map(async([hostId,peer])=>{
      let receipt:MeshHostReceipt={hostId,target:peer.server_id,state:"unavailable",reason:"child_offline"};
      try{
        if(!["online","configured"].includes(peer.status))throw new Error("child_offline");
        const schema=unwrapResult(await read(()=>this.hub.schema(peer.server_id)));
        const tools=Array.isArray(schema.tools)?schema.tools as Array<{name:string}>:[];
        if(!tools.some(t=>t.name==="mesh_snapshot"))throw new Error("mesh_snapshot_capability_missing");
        const snapshot=unwrapResult(await read(()=>this.hub.call(peer.server_id,"mesh_snapshot",{limit})));
        if(snapshot.hostId!==hostId)throw new Error("native_host_identity_mismatch");
        if(!Array.isArray(snapshot.sessions)||!Array.isArray(snapshot.harnesses))throw new Error("invalid_mesh_snapshot");
        const truncated=snapshot.sessions.length>limit||snapshot.limited===true;
        if(truncated)peerLimited=true;
        const nativeIds=new Set<string>();
        const projects=new Map<string,string|null>();
        const projected:MeshSession[]=[];let invalidSession=false;
        for(const raw of snapshot.sessions.slice(0,limit)){
          const s=projectPeerSession(raw,hostId);
          if(!s){invalidSession=true;continue;}
          const key=addressKey(s.address);nativeIds.add(key);projected.push(s);
          // The work place of the peer session, as far as it is confirmed.
          projects.set(key,s.project.currentCwd??s.project.launchCwd??null);
        }
        sessions.push(...projected);
        const deliveryTool=tools.some(t=>t.name==="deliver_envelope")?"deliver_envelope":tools.some(t=>t.name==="send_message")?"send_message":tools.some(t=>t.name==="mesh_deliver")?"mesh_deliver":undefined;
        if(deliveryTool)freshRoutes.set(hostId,{target:peer.server_id,tool:deliveryTool,nativeIds,projects});
        const capabilities=compactHarnesses(snapshot.harnesses);
        receipt={hostId,target:peer.server_id,state:"available",complete:snapshot.complete===true&&!invalidSession&&!capabilities.partial&&!truncated,harnesses:capabilities.rows,...(invalidSession?{reason:"invalid_peer_session"}:capabilities.partial?{reason:"peer_capabilities_incomplete"}:{})};
      }catch(error){receipt.reason=error instanceof Error?shortReason(error.message):"mesh_read_failed";}
      const idx=hosts.findIndex(h=>h.hostId===hostId);if(idx>=0)hosts[idx]=receipt;else hosts.push(receipt);
    }));
    this.routes=freshRoutes;
    const limited=selected.size>12;
    const outputLimited=limited||peerLimited||sessions.length>limit;
    return {sessions:sessions.sort((a,b)=>addressKey(a.address).localeCompare(addressKey(b.address))).slice(0,limit),hosts:hosts.sort((a,b)=>a.hostId.localeCompare(b.hostId)),complete:!outputLimited&&hosts.every(h=>h.state==="available"&&h.complete),limited:outputLimited};
  }
  async deliver(request:MeshDelivery):Promise<DeliveryReceipt>{
    request={...request,
      target:{...request.target,hostId:canonicalMeshHostId(request.target.hostId)},
      sender:{...request.sender,hostId:canonicalMeshHostId(request.sender.hostId)},
    };
    const targetKey=addressKey(request.target);
    addressKey(request.sender);
    if(!request.inputId||request.inputId.length>256||!hasMeshMessage(request.target.harness,request.message,request.attachments))throw new Error("A stable inputId and bounded delta are required");
    const owner=isBrowserMeshHarness(request.target.harness)?this.browserOwner:undefined;
    const send=()=>this.deliverOnce(request,targetKey,owner?.client);
    return owner&&request.target.hostId!==hostname()?owner.ledger.once(request,send):send();
  }
  private async deliverOnce(request:MeshDelivery,targetKey:string,browserOwner?:CanonicalAutomationClient):Promise<DeliveryReceipt>{
    const key=targetKey+":"+request.inputId;
    const digest=createHash("sha256").update(JSON.stringify(request)).digest("hex");
    const previous=this.inputs.get(key);
    if(previous)return previous.digest===digest?previous.result:{state:"not_attempted",inputId:request.inputId,retryable:false,reason:"input_id_conflict"};
    if(this.inputs.size>=4096)return {state:"not_attempted",inputId:request.inputId,retryable:true,reason:"mesh_input_capacity"};
    const browser=isBrowserMeshHarness(request.target.harness);
    const hasFiles=Boolean(request.attachments?.length);
    if(hasFiles&&!browser)return {state:"not_attempted",inputId:request.inputId,retryable:false,reason:"attachments_unsupported"};
    // Legacy discovery cannot establish a Rust-owned browser session.
    let route=browserOwner||hasFiles?undefined:this.routes.get(request.target.hostId);
    if(route&&!route.nativeIds.has(targetKey)){
      // A host-level discovery receipt is never enough to write to an
      // unlisted native session. Re-read that exact address when the hub can;
      // otherwise leave the intent unattempted instead of guessing.
      if(this.hub.readSession){
        try{route=await this.resolveExactRoute(request.target);}catch(error){return {state:"not_attempted",inputId:request.inputId,retryable:true,reason:error instanceof Error?shortReason(error.message):"mesh_route_unavailable"};}
      }else{
        return {state:"not_attempted",inputId:request.inputId,retryable:true,reason:"native_session_not_verified"};
      }
    }
    // A known exact address needs owner identity, schema and its own current
    // session read, not a historical snapshot of every session on every host.
    if(!route&&(browserOwner||this.hub.readSession)){
      try{route=await this.resolveExactRoute(request.target,browserOwner);}
      catch(error){
        if(browserOwner&&error instanceof CanonicalHerderError){
          return {state:error.effect==="unknown"?"unknown":"not_attempted",inputId:request.inputId,retryable:false,
            reason:/^[a-z][a-z0-9_]{0,95}$/.test(error.code)?error.code:"canonical_owner_unavailable"};
        }
        return {state:"not_attempted",inputId:request.inputId,retryable:true,reason:error instanceof Error?shortReason(error.message):"mesh_route_unavailable"};
      }
    }else if(!route){try{await this.discover(12);route=this.routes.get(request.target.hostId);}catch{/* unavailable remains explicit */}}
    if(!route)return {state:"not_attempted",inputId:request.inputId,retryable:true,reason:"mesh_route_unavailable"};
    if(hasFiles&&(route.tool!=="deliver_envelope"||!route.browserInlineAttachments)){
      return {state:"not_attempted",inputId:request.inputId,retryable:false,reason:"attachments_unsupported"};
    }
    if(browser&&(!route.nativeIds.has(targetKey)||route.tool==="send_message")){
      return {state:"not_attempted",inputId:request.inputId,retryable:false,reason:"browser_owner_envelope_unverified"};
    }
    // A native session of another machine never passed through the tool gate
    // of herder, so the delivery guards the model the session would run on.
    const refusal=browserOwner?await canonicalBrowserModelRefusal(request,this.deliveryPolicy):await this.checkDeliveryModel(request,route);
    if(refusal)return refusal;
    const result=this.budget.run({target:addressKey(request.target),sender:addressKey(request.sender),inputId:request.inputId,message:hasFiles?digest:request.message},async()=>{
      try{
        // One call only: a timeout or lost admission response is UNKNOWN, never replayed.
        const message=await this.prepareMessage(request,route);
        const wireArgs=route.tool==="deliver_envelope"
          ? {...request,message}
          : route.tool==="send_message"
          ? {sessionId:request.target.nativeSessionId,harness:request.target.harness,hostId:request.target.hostId,inputId:request.inputId,message,mode:"queue",meshSender:request.sender}
          : {...request,message};
        const raw=await this.bounded(this.hub.call(route.target,route.tool,wireArgs,createHash("sha256").update(key).digest("hex")));
        if(route.tool==="send_message"){
          const receipt=parseNativeReceipt(raw,request.inputId);
          return JSON.stringify(receipt);
        }
        const reply=unwrapResult(raw);
        if(reply.inputId!==request.inputId||!["queued","admitted","not_attempted","unknown"].includes(String(reply.state)))return JSON.stringify({state:"unknown",inputId:request.inputId,retryable:false});
        if(browser&&(reply.state==="admitted"||reply.state==="queued")){
          if(reply.state==="admitted"&&typeof reply.nativeReceiptId==="string"&&reply.nativeReceiptId.trim()){
            if(browserOwner&&route.browserBinding){
              const proof=await this.bounded(readCanonicalBrowserReceipt(browserOwner,route.browserBinding,request));
              if(proof?.state!=="admitted"||proof.nativeReceiptId!==reply.nativeReceiptId)return JSON.stringify({state:"unknown",inputId:request.inputId,retryable:false});
              return JSON.stringify(proof);
            }
            return JSON.stringify({state:"admitted",inputId:request.inputId,nativeReceiptId:reply.nativeReceiptId,retryable:false});
          }
          return JSON.stringify({state:"unknown",inputId:request.inputId,retryable:false});
        }
        if(reply.state==="admitted"&&typeof reply.turnId!=="string")return JSON.stringify({state:"unknown",inputId:request.inputId,retryable:false});
        if(reply.state==="queued"&&typeof reply.jobId!=="string")return JSON.stringify({state:"unknown",inputId:request.inputId,retryable:false});
        return JSON.stringify({state:reply.state,...(reply.state==="not_attempted"&&reply.retryable===true?{delivery:"not_attempted"}:{}),inputId:request.inputId,...(typeof reply.jobId==="string"?{jobId:reply.jobId}:{}),...(typeof reply.turnId==="string"?{turnId:reply.turnId}:{}),retryable:reply.state==="not_attempted"&&reply.retryable===true,...(typeof reply.reason==="string"?{reason:reply.reason}:{}),...(typeof reply.retryAfterMs==="number"?{retryAfterMs:reply.retryAfterMs}:{})});
      }catch(error){
        return JSON.stringify(error instanceof FleetAttachmentFrameTooLarge
          ? {state:"not_attempted",inputId:request.inputId,retryable:false,reason:error.message}
          : {state:"unknown",inputId:request.inputId,retryable:false});
      }
    }).then(text=>{const r=JSON.parse(text);return r.state?r:{state:"not_attempted",inputId:request.inputId,retryable:true,reason:r.delivery};});
    this.inputs.set(key,{digest,result});
    const receipt=await result;
    if(receipt.state==="not_attempted"&&receipt.retryable)this.inputs.delete(key);
    return receipt;
  }
  private async resolveExactRoute(address:MeshAddress,browserOwner?:CanonicalAutomationClient):Promise<Route|undefined>{
    const discovery=unwrapResult(await this.bounded(this.hub.discover()));
    if(!Array.isArray(discovery.servers))throw new Error("mesh_route_registry_unavailable");
    const prefix=`mcp:shell:${address.hostId}:`;
    const peers=(discovery.servers as Array<{server_id:string;kind:string;status:string}>).filter(p=>p.kind==="child_mcp"&&p.server_id.startsWith(prefix)&&/herder|harness.?mesh/i.test(p.server_id)&&["online","configured"].includes(p.status));
    if(peers.length!==1)throw new Error("mesh_route_owner_ambiguous");
    const target=peers[0].server_id,schema=unwrapResult(await this.bounded(this.hub.schema(target)));
    const tools=Array.isArray(schema.tools)?schema.tools as Array<{name:string}>:[];
    const deliveryTool=tools.some(t=>t.name==="deliver_envelope")?"deliver_envelope":tools.some(t=>t.name==="send_message")?"send_message":tools.some(t=>t.name==="mesh_deliver")?"mesh_deliver":undefined;
    if(!deliveryTool||!tools.some(t=>t.name==="fleet_node_info"))throw new Error("mesh_route_capability_missing");
    const owner=unwrapResult(await this.bounded(this.hub.call(target,"fleet_node_info",{})));
    if(owner.hostId!==address.hostId)throw new Error("native_host_identity_mismatch");
    if(browserOwner){
      // Fleet authenticates the receiving machine. Its configured Rust owner
      // proves the exact session, including the node and harness, under ACL.
      const browserBinding=await this.bounded(browserOwner.resolveNative(address.harness,address.nativeSessionId,address.hostId));
      return {target,tool:deliveryTool,nativeIds:new Set([addressKey(address)]),projects:new Map(),browserBinding,browserInlineAttachments:owner.browserInlineAttachments===true};
    }
    const read=unwrapResult(await this.bounded(this.hub.readSession!(target,address.harness,address.nativeSessionId)));
    if(read.hostId!==undefined&&read.hostId!==address.hostId)throw new Error("native_host_identity_mismatch");
    const session=(read.details as {session?:Record<string,unknown>}|undefined)?.session??read.session as Record<string,unknown>|undefined;
    if(!session||session.id!==address.nativeSessionId||session.harness!==address.harness)throw new Error("native_session_identity_mismatch");
    const key=addressKey(address);return {target,tool:deliveryTool,nativeIds:new Set([key]),projects:new Map([[key,typeof session.cwd==="string"?session.cwd:null]]),browserInlineAttachments:owner.browserInlineAttachments===true};
  }
  /**
   * The message of one delivery to another machine.
   *
   * The notes of the hub and the notes of the client machine are different
   * files, so the hub carries its own active notes for the target session in
   * the message. The injection rules are the rules of the local path: the same
   * `<agent-herder-coordination>` block, and only a material change is injected
   * again. The remote side skips its own injection when the block is already
   * there, so the message never carries two coordination blocks.
   *
   * The codex lane keeps its observable behaviour: only the native lane of the
   * MiniMax Code runtime carries the notes of the hub.
   */
  private async prepareMessage(request:MeshDelivery,route:Route):Promise<string>{
   if(request.target.harness!==MINIMAX_CODE_HARNESS)return request.message;
   const declared=await coordinationNotes.activeWorkspaceObservation(request.target.nativeSessionId).catch(()=>undefined);
   const cwd=declared?.cwd??route.projects.get(addressKey(request.target))??null;
   // Without a work place the board of the session is unknown, and there are
   // no notes of the hub that belong to it.
   if(!cwd)return request.message;
   const session={id:request.target.nativeSessionId,harness:request.target.harness,cwd,hostId:request.target.hostId};
   const injected=await coordinationNotes.inject(session,request.message);
   return compactAutomaticMessage(injected,request.message);
  }
  /**
   * The per-project model gate of one delivery to another machine.
   *
   * The project is the work place of the session: the work place declared on
   * this machine first, then the one the peer confirmed. A refusal is not
   * retryable, so the same intent is never delivered again.
   */
  private async checkDeliveryModel(request:MeshDelivery,route:Route):Promise<DeliveryReceipt|null>{
   if(!this.deliveryPolicy)return null;
   const state=await this.deliveryPolicy().catch(()=>({kind:"invalid" as const,error:"the project model policy could not be read"}));
   const declared=await coordinationNotes.activeWorkspaceObservation(request.target.nativeSessionId).catch(()=>undefined);
   const directory=declared?.cwd??route.projects.get(addressKey(request.target))??null;
   try{
    checkDeliveryModel(state,{directory,harness:request.target.harness});
   }catch(error){
    return {state:"not_attempted",inputId:request.inputId,retryable:false,reason:deliveryRefusalText(error)};
   }
   return null;
  }
}
