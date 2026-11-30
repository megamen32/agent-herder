import type {SessionListSort} from "./web-ui/session-list.js";

export type ChatOptions = {hosts:{hostId:string;label:string}[]; cwds:string[]; projects:string[]; harnesses:string[]};
const sorts:SessionListSort[] = ["created","activity","status","harness","title","cwd"];
const offered = (value:string|null, options:string[]) => value && options.includes(value) ? value : "";

export function chatFilters(params:URLSearchParams, options:ChatOptions) {
  return {
    hostId:offered(params.get("host"),options.hosts.map(h=>h.hostId)),
    cwd:offered(params.get("folder"),options.cwds), project:offered(params.get("project"),options.projects),
    harness:offered(params.get("harness"),options.harnesses), search:params.get("search")?.trim() || "",
    sort:(offered(params.get("sort"),sorts) || "activity") as SessionListSort,
    status:offered(params.get("status"),["working","waiting"]) || "all",
    scope:offered(params.get("scope"),["running","recent","all"]) || "recent",
    showAll:params.get("includeFinished")!=="0"
  };
}
