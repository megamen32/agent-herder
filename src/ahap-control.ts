import { AhapReadError, boundSessionRows, validSessionId } from "./ahap-legacy-read.js";
import type { HarnessAdapter } from "./types/common.js";

export type ControlPort = Partial<Pick<HarnessAdapter, "cancelTurn" | "respondPermission" | "getPermissionState" | "changeModel" | "listActiveSessions">>;
type ControlMethod = "stopTurn" | "respondPermission" | "getPermissionState" | "changeModel" | "listActiveSessions";
type Request = { [K in keyof ControlPort]-?: { method: K; args: Parameters<NonNullable<ControlPort[K]>> } }[keyof ControlPort];
const methods: ControlMethod[] = ["stopTurn", "respondPermission", "getPermissionState", "changeModel", "listActiveSessions"];

export function controlMethods(adapter: ControlPort, capabilities: { cancelTurn?: boolean; modelSwitch?: boolean }): ControlMethod[] {
  return methods.filter(method => method === "stopTurn" ? capabilities.cancelTurn === true && typeof adapter.cancelTurn === "function"
    : method === "changeModel" ? capabilities.modelSwitch === true && typeof adapter.changeModel === "function"
    : typeof adapter[method] === "function");
}

export function controlRequest(method: ControlMethod, params: Record<string, unknown>, allowedModels?: readonly string[]): Request {
  if (method === "listActiveSessions") return { method, args: [] };
  if (method === "respondPermission" && params.sessionId !== undefined) {
    if (params.id !== undefined && params.sessionId !== params.id) throw new AhapReadError(-32602, "conflicting session IDs");
    params = { ...params, id: params.sessionId };
  }
  if (!validSessionId(params.id)) throw new AhapReadError(-32602, "valid session id required");
  if (method === "stopTurn") return { method: "cancelTurn", args: [params.id] };
  if (method === "getPermissionState") return { method, args: [params.id] };
  if (method === "changeModel") {
    if (!validSessionId(params.model)) throw new AhapReadError(-32602, "valid model required");
    if (allowedModels && !allowedModels.includes(params.model)) throw new AhapReadError(-32602, "model conflicts with protected instance route");
    return { method, args: [params.id, params.model] };
  }
  if (!validSessionId(params.permissionId) || (params.response !== "allow" && params.response !== "deny") || (params.remember !== undefined && typeof params.remember !== "boolean")) throw new AhapReadError(-32602, "valid permission response required");
  return { method, args: [params.id, params.permissionId, params.response, params.remember] };
}

export function controlResponse(method: Request["method"], result: unknown): unknown {
  return method === "listActiveSessions" ? boundSessionRows(result) : result ?? null;
}

export function controlMutation(method: string): boolean {
  return method === "stopTurn" || method === "respondPermission" || method === "changeModel";
}

export async function runControl(adapter: ControlPort, request: Request): Promise<unknown> {
  if (!adapter[request.method]) throw new AhapReadError(-32601, "control not supported");
  let result: unknown;
  switch (request.method) {
    case "cancelTurn": result = await adapter.cancelTurn!(...request.args); break;
    case "respondPermission": result = await adapter.respondPermission!(...request.args); break;
    case "getPermissionState": result = await adapter.getPermissionState!(...request.args); break;
    case "changeModel": result = await adapter.changeModel!(...request.args); break;
    case "listActiveSessions": result = await adapter.listActiveSessions!(); break;
  }
  return controlResponse(request.method, result);
}
