import {chatInventory} from "../web/chat-inventory.js";
import type {SessionSupervisor} from "../session-supervisor.js";
import { taskFields } from "../mcp-tools/definitions.js";
import {hostname} from 'node:os';
import type {IncomingMessage,ServerResponse} from 'node:http';
import {z} from 'zod';
import type {FleetCabinetService} from './fleet-service.js';
import {fleetSessionControlSchema} from './fleet-session-control.js';
const createSchema=z.object({hostId:z.string().min(1).max(512),harness:z.enum(['codex','zcode','opencode']),name:z.string().trim().min(1).max(128),cwd:z.string().min(1).max(4096),model:z.string().min(1).max(128).optional(),...taskFields,serviceTier:z.enum(['normal','fast']).optional(),inputId:z.string().min(1).max(256),project:z.string().trim().min(1).max(512).optional()}).strict();
/** Invoke AFTER the existing HTTP authentication guard. Resolver binds the authenticated profile/user. */
export function createFleetApiHandler(resolve:FleetCabinetService|((request:IncomingMessage)=>FleetCabinetService|Promise<FleetCabinetService>),localHostId=hostname(),catalog?:()=>ReturnType<SessionSupervisor["listSessionsFast"]>){
 return async(request:IncomingMessage,response:ServerResponse):Promise<boolean>=>{
  const url=new URL(request.url??'/', 'http://localhost');
  if(!['/api/fleet/chats','/api/fleet/hosts','/api/fleet/sessions','/api/fleet/search','/api/fleet/create','/api/fleet/session','/api/fleet/inventory','/api/fleet/control','/api/fleet/access'].includes(url.pathname))return false;
  const send=(status:number,value:unknown)=>{response.writeHead(status,{'Content-Type':'application/json; charset=utf-8','Cache-Control':'no-store'});response.end(JSON.stringify(value));};
  // The access check asks whether the owner may use the cabinet at all. It
  // needs no cabinet of its own, so it is answered before one is resolved:
  // the panel asks it over the loopback, and a path the handler does not
  // know is a path that answers 404.
  if(url.pathname==='/api/fleet/access'){
   if(request.method!=='GET'){send(405,{error:'Проверка доступа принимает только чтение'});return true;}
   response.writeHead(204,{'Cache-Control':'no-store'});response.end();return true;
  }
  try{
   const service=typeof resolve==='function'?await resolve(request):resolve;
   if(url.pathname==='/api/fleet/chats' && request.method==='GET' && catalog){
    send(200,await chatInventory(url.searchParams,catalog(),service));return true;
   }
   if(url.pathname==='/api/fleet/search'&&request.method==='GET'){
    const limit=url.searchParams.has('limit')?Number(url.searchParams.get('limit')):20;
    if(!Number.isInteger(limit)||limit<1||limit>100)throw new Error('search_limit_invalid');
    send(200,await service.search({query:url.searchParams.get('query')??'',hostId:url.searchParams.get('hostId')??undefined,harnesses:url.searchParams.getAll('harness'),limit}));return true;
   }
   if(url.pathname==='/api/fleet/control'&&['GET','POST'].includes(request.method??'')){
    const address={hostId:url.searchParams.get('hostId')??'',harness:url.searchParams.get('harness')??'',nativeSessionId:url.searchParams.get('sessionId')??''};
    let value:unknown;
    if(request.method==='GET')value={operation:url.searchParams.get('operation'),
     ...(url.searchParams.has('inputId')?{inputId:url.searchParams.get('inputId')}:{}),
     ...(url.searchParams.has('cursor')?{cursor:url.searchParams.get('cursor')}:{}),
     ...(url.searchParams.has('limit')?{limit:Number(url.searchParams.get('limit'))}:{})};
    else {
     let bytes=0;const chunks:Buffer[]=[];let timer:ReturnType<typeof setTimeout>|undefined;
     value=await Promise.race([(async()=>{for await(const chunk of request){const b=Buffer.from(chunk);bytes+=b.length;if(bytes>1048576)throw new Error('request_too_large');chunks.push(b);}return JSON.parse(Buffer.concat(chunks).toString('utf8'));})(),new Promise<never>((_,reject)=>{timer=setTimeout(()=>reject(new Error('request_body_deadline')),3000);})]).finally(()=>{if(timer)clearTimeout(timer);});
    }
    const parsed=fleetSessionControlSchema.safeParse(value);if(!parsed.success||((request.method==='GET')!==['details','transcript','message-status'].includes(parsed.data.operation))){send(400,{error:'Некорректная команда сессии'});return true;}
    try{const result=await service.requestSession(address,parsed.data);send(result.status,result.body);}catch{send(502,{ok:false,error:'Связь с выбранной сессией не подтверждена.',...(request.method==='POST'?{admissionUnknown:true,nonRetryable:true}:{})});}
    return true;
   }
   if(request.method==='GET'&&url.pathname==='/api/fleet/hosts'){
    const view=await service.snapshot({refresh:url.searchParams.get('refresh')==='1'});send(200,{hosts:view.hosts,complete:view.complete,defaultHostId:localHostId,scopeKey:service.browserScopeKey,sessionReadSupported:service.canReadSession});return true;
   }
   if(request.method==='GET'&&url.pathname==='/api/fleet/inventory'){
    const cursorsText=url.searchParams.get('cursors');if(cursorsText&&cursorsText.length>12000)throw new Error('inventory_cursor_limit');
    const cursors=cursorsText?JSON.parse(cursorsText):undefined;if(cursors&&(typeof cursors!=='object'||Array.isArray(cursors)))throw new Error('inventory_cursor_invalid');
    send(200,await service.inventory({hostId:url.searchParams.get('hostId')??undefined,cursors,limit:url.searchParams.has('limit')?Number(url.searchParams.get('limit')):100}));return true;
   }
   if(request.method==='GET'&&url.pathname==='/api/fleet/sessions'){
    const value=url.searchParams.get('limit');const limit=value===null?12:Number(value);
    const view=await service.snapshot({hostId:url.searchParams.get('hostId')??undefined,limit});send(200,view);return true;
   }
   if(request.method==='GET'&&url.pathname==='/api/fleet/session'){
    send(200,await service.readSession({hostId:url.searchParams.get('hostId')??'',harness:url.searchParams.get('harness')??'',nativeSessionId:url.searchParams.get('sessionId')??''}));return true;
   }
   if(request.method==='POST'&&url.pathname==='/api/fleet/create'){
    const chunks:Buffer[]=[];let bytes=0;let timer:ReturnType<typeof setTimeout>|undefined;
    const body=await Promise.race([(async()=>{for await(const chunk of request){const b=Buffer.from(chunk);bytes+=b.length;if(bytes>8192)throw new Error('request_too_large');chunks.push(b);}return Buffer.concat(chunks).toString('utf8');})(),new Promise<never>((_,reject)=>{timer=setTimeout(()=>reject(new Error('request_body_deadline')),3000);})]).finally(()=>{if(timer)clearTimeout(timer);});
    const parsed=createSchema.safeParse(JSON.parse(body));if(!parsed.success){send(400,{error:'Некорректные параметры создания сессии'});return true;}
    if((parsed.data.serviceTier!==undefined||parsed.data.reasoningEffort!==undefined)&&parsed.data.harness!=='codex'){send(400,{error:'serviceTier поддерживается только для Codex'});return true;}
    const receipt=await service.create(parsed.data);send(receipt.state==='created'?201:receipt.state==='unknown'?202:409,receipt);return true;
   }
   send(405,{error:'Метод не поддерживается'});
  }catch(error){
   const code=error instanceof Error?error.message:'';
   const reason=/^(?:fleet|gptadmin|rust_core)_[a-z0-9_]+$/.test(code)||['native_owner_identity_mismatch','native_snapshot_identity_mismatch'].includes(code)?code:'fleet_request_failed';
   const message=reason==='gptadmin_deadline'||reason==='fleet_read_deadline'
    ?'Узел не ответил вовремя. Последний полученный список сохранён; попробуйте обновить связь.'
    :reason==='native_owner_identity_mismatch'||reason==='native_snapshot_identity_mismatch'||reason==='rust_core_route_unverified'
     ?'Не удалось подтвердить, что ответ получен от выбранной машины.'
     :reason==='fleet_registry_invalid'||reason==='fleet_request_failed'
      ?'Не удалось получить корректный ответ кабинета флота. Проверьте подключение и повторите запрос.'
      :'Запрос к кабинету флота не выполнен. Проверьте состояние подключения и повторите чтение.';
   send(url.pathname==='/api/fleet/hosts'&&request.method==='GET'?502:400,{error:message,reason});
  }
  return true;
 };
}
