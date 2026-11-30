import {createHash, timingSafeEqual} from "node:crypto";
import {AsyncLocalStorage} from "node:async_hooks";
import {open} from "node:fs/promises";
import {homedir, hostname, userInfo} from "node:os";
import {join} from "node:path";
import type {IncomingMessage, ServerResponse} from "node:http";
import {RustCoreClient} from "../mesh/rust-core-client.js";
import {FleetCabinetService} from "../mesh/fleet-service.js";
import {createFleetApiHandler} from "../mesh/fleet-api.js";
import {verifyFleetOwnerCookie} from "./fleet-owner-auth.js";
import {FleetDirectTransport} from "../mesh/fleet-direct-transport.js";
import {FleetOwnerHttpTransport} from "../mesh/fleet-owner-http-transport.js";
import {FleetGptAdminTransport} from "../mesh/fleet-gptadmin-transport.js";
import {FleetFileDiskCache} from "../mesh/fleet-disk-cache.js";
import {unwrapResult} from "../mesh/protocol.js";
import type {FleetHostDefinition} from "../mesh/fleet-contract.js";
import {getDefaultMcpClientTokenStore} from "../mcp/client-token-store.js";
import {getDefaultMcpOAuthTokenStore, MCP_OAUTH_OWNER_SCOPE} from "../mcp/oauth-token-store.js";
import {MCP_OAUTH_AS_METADATA_PATH, MCP_OAUTH_ISSUER, MCP_OAUTH_PRM_PATH, MCP_OAUTH_REGISTER_PATH, MCP_OAUTH_RESOURCE, MCP_OAUTH_REVOKE_PATH, MCP_OAUTH_TOKEN_PATH} from "../mcp/oauth-constants.js";

export const fleetHosts: readonly FleetHostDefinition[] = [
  {hostId: "roomhacker-server-100", label: "Сервер 100", nativeUser: "roomhacker", uiUrl: "https://agent.bezrabotnyi.com"},
  {hostId: "server-44", label: "Сервер 44", nativeUser: "roomhacker", uiUrl: "https://agent44.bezrabotnyi.com"},
  {hostId: "roomhacker-server-88", label: "Сервер 88", nativeUser: "roomhacker", uiUrl: "https://agent88.bezrabotnyi.com"},
  {hostId: "mac-mini-2012.lan", label: "Mac Mini", nativeUser: "roomhacker", uiUrl: "https://agent-mac-mini.bezrabotnyi.com"},
  {hostId: "MacBook-Pro-User.local", label: "Mac M1", nativeUser: "user", uiUrl: "https://agent-mac-m1.bezrabotnyi.com"},
];

type Binding = {endpoint: string; headers: Record<string, string>; generation: string};
type Active = Binding & {service: FleetCabinetService};
/** Bounded numeric env knob: a missing or invalid value keeps the default, an explicit one is clamped. */
function boundedEnvNumber(name: string, fallback: number, minimum: number, maximum: number): number {
  const raw = process.env[name]?.trim();
  if (raw === undefined || raw === "") return fallback;
  const value = Number(raw);
  return Number.isFinite(value) ? Math.min(maximum, Math.max(minimum, value)) : fallback;
}
/** Explicit deployment seam. Disabled default preserves the approved caller/journal. */
export function configuredFleetRustCore(socket: string | undefined = process.env.AGENT_HERDER_MESH_CORE_SOCKET, localHost: string = hostname()) {
  return socket ? new RustCoreClient(socket, localHost) : undefined;
}
const matches = (left: string, right: string) => {
  const a = Buffer.from(left), b = Buffer.from(right);
  return a.length === b.length && timingSafeEqual(a, b);
};

/** Existing native consumer credentials stay on the owner host, never in a browser or another node. */
export function createConfiguredFleetApiHandler(options: {
  catalog?:()=>ReturnType<import("../session-supervisor.js").SessionSupervisor["listSessionsFast"]>;
  clientConfigPath?: string;
  userId?: string;
  stateRoot?: string;
  /** Exact approved existing caller; changing credentials requires effective-profile verification. */
  approvedCredentialGeneration?: string;
} = {}) {
  const userId = options.userId ?? userInfo().username;
  const rustCore = configuredFleetRustCore();
  const configPath = options.clientConfigPath ?? join(homedir(), ".zcode", "cli", "config.json");
  const stateRoot = options.stateRoot ?? join(homedir(), ".local", "state", "agent-herder", "fleet");
  const approvedGeneration = options.approvedCredentialGeneration ?? process.env.AGENT_HERDER_FLEET_CREDENTIAL_PIN;
  const directServices=new Map<string,FleetCabinetService>();
  // Durable display cache of the cabinet: an opening browser answers from the
  // last known machines/sessions instantly while the background loop keeps
  // the snapshot and the first inventory pages fresh on disk and in memory.
  const fleetDiskCache = new FleetFileDiskCache(join(stateRoot, "disk-cache"));
  // Five minutes, not seconds: the warm loop only covers the "nobody is
  // looking" case (the browser's own 30-60s polls revalidate on demand, and
  // the disk cache answers any first open instantly). A tighter loop proved
  // too chatty on the already-loaded owner box: every cycle spawns SSH
  // bridges to each fleet peer.
  const fleetWarmIntervalMs = boundedEnvNumber("AGENT_HERDER_FLEET_WARM_INTERVAL_MS", 300_000, 0, 3_600_000);
  const fleetStaleServeMs = boundedEnvNumber("AGENT_HERDER_FLEET_STALE_SERVE_MS", 1_800_000, 0, 86_400_000);
  const browserCacheDeps = {
    diskCache: fleetDiskCache,
    ...(fleetWarmIntervalMs > 0 ? {warmIntervalMs: fleetWarmIntervalMs} : {}),
    ...(fleetStaleServeMs > 0 ? {staleServeMs: fleetStaleServeMs} : {}),
  };
  // Verified owner requests retain their own immutable credential generation.
  // Keep the same profile journal/service across rotation; never share a mutable cookie.
  const publicOwnerContext=new AsyncLocalStorage<Readonly<{cookie:string;credentialGeneration:string}>>();
  const direct=(principal:string,realm:string)=>{
    const key=realm+':'+principal;let service=directServices.get(key);
    if(!service){if(directServices.size>=2)throw new Error('fleet_direct_scope_limit');service=new FleetCabinetService({rustCore,hosts:fleetHosts,scope:{profileId:key,userId:principal},journalPath:realm==='ssh-native-owner'?join(stateRoot,'direct-owner-create.json'):join(stateRoot,'direct-'+createHash('sha256').update(key).digest('hex')+'-create.json'),transportFactory:()=>realm==='haos-sso-owner'?new FleetOwnerHttpTransport({ownerContext:()=>publicOwnerContext.getStore()}):new FleetDirectTransport(),...browserCacheDeps});directServices.set(key,service);}
    return service;
  };
  let active: Active | undefined;
  let connecting: Promise<Active> | undefined;

  const readBinding = async (): Promise<Binding> => {
    const file = await open(configPath, "r");
    const buffer = Buffer.alloc(262145);
    let length = 0;
    try {
      if (!(await file.stat()).isFile()) throw new Error("fleet_config_invalid");
      while (length < buffer.length) {
        const {bytesRead} = await file.read(buffer, length, buffer.length - length, length);
        if (!bytesRead) break;
        length += bytesRead;
      }
    } finally { await file.close(); }
    if (length > 262144) throw new Error("fleet_config_limit");
    const text = buffer.subarray(0, length).toString("utf8");
    const entry = JSON.parse(text)?.mcp?.servers?.gptadmin;
    if (!entry || entry.enabled === false || typeof entry.url !== "string") throw new Error("fleet_consumer_unavailable");
    const url = new URL(entry.url);
    if (url.protocol !== "https:" || !url.hostname.endsWith(".gptadmin.bezrabotnyi.com") || url.username || url.password || url.hash || url.search) throw new Error("fleet_consumer_origin_invalid");
    const headers: Record<string, string> = {};
    for (const [key, value] of Object.entries(entry.headers ?? {})) {
      if (typeof value !== "string" || value.length > 8192 || /[\r\n]/.test(value)) throw new Error("fleet_consumer_headers_invalid");
      headers[key] = value;
    }
    if (!Object.keys(headers).some(key => key.toLowerCase() === "authorization")) throw new Error("fleet_consumer_auth_missing");
    const generation = createHash("sha256").update(JSON.stringify([url.href, headers])).digest("hex");
    // whoami currently proves the caller/mode, not an effective policy-profile ID.
    // Keep this delivery on the approved existing caller; never reinterpret its journal for another credential.
    if (!approvedGeneration || !matches(generation, approvedGeneration)) throw new Error("fleet_credential_approval_required");
    return {endpoint: url.href, headers, generation};
  };

  const bind = async (binding: Binding): Promise<Active> => {
    if (active?.generation === binding.generation) return active;
    if (connecting) await connecting;
    if (active?.generation === binding.generation) return active;
    // Headers are frozen for this credential generation; a rotated credential gets new MCP sessions.
    connecting = (async () => {
      // This first bind includes initialize, initialized and the Hub schema before identity verification.
      const transport = new FleetGptAdminTransport({endpoint: binding.endpoint, headersProvider: () => ({...binding.headers}), readDeadlineMs: 10_000});
      await transport.schema("hub");
      const identity = unwrapResult(await transport.call("hub", "access_clients", {action: "whoami"}));
      if (identity.client_id !== "zcode" || identity.access_mode !== "full") throw new Error("fleet_client_identity_mismatch");
      const profileId = `${new URL(binding.endpoint).origin}/client:${identity.client_id}`;
      // Journal identity survives credential rotation so UNKNOWN intents cannot be replayed.
      const journalKey = createHash("sha256").update(JSON.stringify([profileId, userId])).digest("hex");
      const service = new FleetCabinetService({rustCore,
        hosts: fleetHosts, scope: {profileId, userId}, credentialGeneration: binding.generation,
        journalPath: join(stateRoot, `create-${journalKey}.json`),
        // Hub-routed mesh reads answer after the peer herder's own snapshot
        // work (measured ~9s on a busy daemon), so they keep discovery headroom
        // instead of the 10s interactive read deadline.
        transportFactory: () => new FleetGptAdminTransport({endpoint: binding.endpoint, headersProvider: () => ({...binding.headers}), readDeadlineMs: 20_000}),
        // The Hub lane keeps the durable display cache but no background warm
        // loop: its traffic relays through the central Hub and stays on demand.
        diskCache: fleetDiskCache,
      });
      return active = {...binding, service};
    })().finally(() => { connecting = undefined; });
    return connecting;
  };

  return async (request: IncomingMessage, response: ServerResponse): Promise<boolean> => {
    const path = new URL(request.url ?? "/", "http://localhost").pathname;
    if (!path.startsWith("/api/fleet/")) return false;
    const reject = (status: number, error: string) => {
      response.writeHead(status, {"Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store"});
      response.end(JSON.stringify({error}));
      return true;
    };
    try {
      // Owner's local/SSH-forwarded cabinet is independent of the central Hub and SSO.
      // Public vhosts and authenticated Hub consumers retain their existing authority.
      if (isDirectOwnerRequest(request)) {
        const localUser=userInfo().username;
        if (localUser!==userId) return reject(403,"Локальный владелец не совпадает");
        return createFleetApiHandler(direct(localUser,'ssh-native-owner'),hostname(),options.catalog)(request,response);
      }
      // Public cabinets reuse the verified cookie over the maintained TLS peer routes.
      // They need no extra SSH key, central100 relay, or caller-supplied identity header.
      if(isManagedPublicHost(request)&&!request.headers.authorization&&(hostname()!=='roomhacker-server-100'||request.method==='GET'||path==='/api/fleet/control')){
        if(userId!==userInfo().username)return reject(403,"Для этого владельца нет профиля флота");
        if(!await verifiedPublicOwner(request))return reject(401,"Войдите в кабинет владельца флота");
        if(!validPublicOrigin(request))return reject(403,"Создание доступно из своего кабинета");
        if(path==='/api/fleet/access'){if(request.method!=='GET')return reject(405,"Проверка доступа принимает только чтение");response.writeHead(204,{'Cache-Control':'no-store'});response.end();return true;}
        const cookie=request.headers.cookie!;
        const context=Object.freeze({cookie,credentialGeneration:createHash('sha256').update(cookie).digest('hex')});
        let service:FleetCabinetService;
        if(hostname()==='roomhacker-server-100'){
          // Reads and exact session controls use owner TLS in the existing browser partition.
          // Creates still use the existing Hub binding/journal below; this service has no journal.
          const binding=await readBinding();
          const profileId=`${new URL(binding.endpoint).origin}/client:zcode`;
          const key=`haos-sso-owner:configured-read:${profileId}:${userId}`;
          const cached=directServices.get(key);
          if(cached)service=cached;
          else{
            if(directServices.size>=2)throw new Error('fleet_direct_scope_limit');
            // The public vhost strips SSO cookies on /mcp, so the owner TLS
            // route can only serve peers. The local machine answers through the
            // same in-process bridge the loopback owner uses; remote machines
            // keep the cookie-faithful owner HTTP transport.
            service=new FleetCabinetService({rustCore,hosts:fleetHosts,scope:{profileId,userId},transportFactory:(context)=>context.hostId===hostname()?new FleetDirectTransport():new FleetOwnerHttpTransport({ownerContext:()=>publicOwnerContext.getStore()}),...browserCacheDeps});
            directServices.set(key,service);
          }
        }else service=direct('roomhacker','haos-sso-owner');
        return publicOwnerContext.run(context,()=>createFleetApiHandler(service,hostname(),options.catalog)(request,response));
      }
      const binding = await readBinding();
      const configuredBearer = Object.entries(binding.headers).find(([key]) => key.toLowerCase() === "authorization")![1];
      const bearer = request.headers.authorization;
      const nativeAuthenticated = typeof bearer === "string" && matches(bearer, configuredBearer);
      if (!nativeAuthenticated) {
        const cookie = request.headers.cookie;
        if (!cookie || cookie.length > 16384) return reject(401, "Войдите в кабинет");
        const check = await fetch("http://127.0.0.1:18991/check", {headers: {Cookie: cookie}, redirect: "error", signal: AbortSignal.timeout(3000)});
        const valid = check.status === 204 && check.headers.get("X-GPTAdmin-User") === userId;
        await check.body?.cancel();
        if (!valid) return reject(403, "Для этого пользователя нет подключённого профиля флота");
        if (request.method === "POST") {
          let origin: URL;
          try { origin = new URL(request.headers.origin ?? ""); } catch { return reject(403, "Создание сессии доступно из своего кабинета"); }
          if (origin.protocol !== "https:" || origin.host.toLowerCase() !== request.headers.host?.toLowerCase()) return reject(403, "Создание сессии доступно из своего кабинета");
        }
      }
      // Managed remote cabinets use the same verified owner gate before exposing local sessions.
      // auth_request receives only a status; no upstream credential or profile data is returned.
      if (path === "/api/fleet/access") {
        if (request.method !== "GET") return reject(405, "Проверка доступа принимает только чтение");
        response.writeHead(204, {"Cache-Control": "no-store"});
        response.end();
        return true;
      }
      const connection = await bind(binding);
      const host = (request.headers.host ?? "").split(":")[0]!.toLowerCase();
      const defaultHostId = fleetHosts.find(node => new URL(node.uiUrl!).hostname === host)?.hostId ?? hostname();
      return createFleetApiHandler(connection.service, defaultHostId)(request, response);
    } catch (error) {
      const message = error instanceof Error ? error.message : "";
      const code = /^(fleet|gptadmin)_[a-z0-9_]+$/.test(message) ? message : "fleet_connection_failed";
      console.error(`[agent-herder] Fleet request unavailable: ${code}`);
      return reject(503, "Подключение флота пока недоступно. Повторите чтение позже.");
    }
  };
}

/** Existing loopback listener reached by owner SSH; never interprets a public Host or Hub credential as local owner. */
export function isDirectOwnerRequest(request:IncomingMessage):boolean{
 if(request.headers.authorization||request.headers.cookie)return false;
 if(!['127.0.0.1','::1','::ffff:127.0.0.1'].includes(request.socket.remoteAddress??''))return false;
 let host:URL;try{host=new URL('http://'+request.headers.host);}catch{return false;}
 if(!['127.0.0.1','localhost','[::1]'].includes(host.hostname))return false;
 if(request.method==='POST'){
  try{const origin=new URL(request.headers.origin??'');if(origin.protocol!=='http:'||origin.host!==host.host)return false;}catch{return false;}
 }
 return true;
}

const publicOwnerChecks=new WeakMap<IncomingMessage,Promise<boolean>>();
export function isManagedFleetNode():boolean{return fleetHosts.some(h=>h.hostId===hostname()&&h.nativeUser===userInfo().username);}
export function isManagedPublicHost(request:IncomingMessage):boolean{
 const definition=fleetHosts.find(h=>h.hostId===hostname());
 if(!definition?.uiUrl||definition.nativeUser!==userInfo().username)return false;
 try{return new URL('http://'+request.headers.host).hostname===new URL(definition.uiUrl).hostname;}catch{return false;}
}
const validPublicOrigin=(request:IncomingMessage)=>{
 if(request.method!=='POST')return true;
 try{const origin=new URL(request.headers.origin??'');return origin.protocol==='https:'&&origin.host===request.headers.host;}catch{return false;}
};
function verifiedPublicOwner(request:IncomingMessage):Promise<boolean>{
 let check=publicOwnerChecks.get(request);
 if(!check){
  const cookie=request.headers.cookie;
  check=(async()=>{
   if(typeof cookie!=='string'||Buffer.byteLength(cookie)>16384||/[\r\n]/.test(cookie)||request.headers.authorization)return false;
   // The server100 public vhost uses this existing signed SSO authority.
   // Verify its exact owner identity, not a caller-supplied identity header.
   if(hostname()==='roomhacker-server-100'){
    try{
     const result=await fetch('http://127.0.0.1:18991/check',{headers:{Cookie:cookie},redirect:'error',signal:AbortSignal.timeout(3000)});
     const valid=result.status===204&&result.headers.get('X-GPTAdmin-User')===userInfo().username;
     await result.body?.cancel();
     if(valid)return true;
    }catch{/* Existing HAOS owner authority remains available below. */}
   }
   return verifyFleetOwnerCookie(cookie);
  })();
  publicOwnerChecks.set(request,check);
 }
 return check;
}
/** Owner proof shared by the MCP connection settings API. */
export async function isMcpConnectionOwnerRequest(request:IncomingMessage):Promise<boolean>{
 if(isDirectOwnerRequest(request))return true;
 return isManagedPublicHost(request)&&validPublicOrigin(request)&&await verifiedPublicOwner(request);
}
/** The public URL is selected only from the configured fleet inventory for this host. */
export function managedMcpConnectionUrl():string|undefined{
 const configured=fleetHosts.find(host=>host.hostId===hostname()&&host.nativeUser===userInfo().username)?.uiUrl;
 if(!configured)return undefined;
 return `${configured.replace(/\/+$/,'')}/mcp`;
}
/** Public LAN/recovery ingress reuses the signed owner cookie. Loopback native MCP/SSH authority stays local. */
export function createManagedFleetHttpGuard(mcpToken?:string){
 return async(request:IncomingMessage,response:ServerResponse):Promise<boolean>=>{
  const local=['127.0.0.1','::1','::ffff:127.0.0.1'].includes(request.socket.remoteAddress??'');
  if(local&&(hostname()==='roomhacker-server-100'||!isManagedPublicHost(request)))return false;
  const path=new URL(request.url??'/', 'http://localhost').pathname;
  if(isManagedPublicHost(request)&&((request.method==='GET'&&(path===MCP_OAUTH_PRM_PATH||path===MCP_OAUTH_AS_METADATA_PATH))
    ||(request.method==='POST'&&(path===MCP_OAUTH_REGISTER_PATH||path===MCP_OAUTH_TOKEN_PATH||path===MCP_OAUTH_REVOKE_PATH))))return false;
  // These exact routes retain their existing downstream credential checks.
  if(typeof request.headers.authorization==='string'&&path.startsWith('/api/fleet/'))return false;
  if(path==='/mcp'){
   const authorization=request.headers.authorization;
   const bearer=typeof authorization==='string'?authorization.match(/^Bearer\s+(\S+)$/i)?.[1]:undefined;
   if(bearer){
    if(mcpToken&&authorization&&matches(authorization,'Bearer '+mcpToken))return false;
    if(await getDefaultMcpClientTokenStore().verifyToken(bearer))return false;
    if(await getDefaultMcpOAuthTokenStore().verifyAccessToken(bearer,{issuer:MCP_OAUTH_ISSUER,audience:MCP_OAUTH_RESOURCE,requiredScope:MCP_OAUTH_OWNER_SCOPE}))return false;
   }
   // Let the MCP resource server issue the RFC 9728 WWW-Authenticate challenge.
   return false;
  }
  const own=isManagedPublicHost(request)&&await verifiedPublicOwner(request);
  const status=!own?401:!validPublicOrigin(request)?403:0;
  if(!status)return false;
  response.writeHead(status,{'Content-Type':'application/json; charset=utf-8','Cache-Control':'no-store'});response.end(JSON.stringify({error:status===401?'Войдите в кабинет владельца флота':'Действие доступно из своего кабинета'}));return true;
 };
}
