//! Agent calls that reach other machines: their nodes, instances and sessions
//! join the listings, and a call that names one of them is carried out there.
//! Calls arriving over meshd do not pass here, so nothing is forwarded twice.
mod goal_session_links;

use herder::{
    application::{fleet::meshd::neighbours::{Neighbour, shared}, session_children::activity_ms, started_by::listing_answer},
    mcp::{catalog::{FLAT, routed_action, routed_tool}, transport::OpenCodeCallerSession},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, GetTaskParams, GetTaskResult, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerConfig, SubscriptionFilter, Tool,
    },
    service::{RequestContext, SubscriptionContext},
};
use serde_json::{Map, Value, json};
use std::{borrow::Cow, sync::Arc};

/// One owner of this machine: its node and its instance.
type Owner = (String, String);

/// Rows of other machines in one unlimited session listing.
const ROWS: usize = 50;

#[derive(Debug, PartialEq)]
enum Plan {
    /// Only this machine answers.
    Local,
    /// The listing of this machine, joined by all others.
    Join(&'static str),
    /// The listing of one other machine, by its index.
    Only(&'static str, usize),
    /// The call belongs to the other machine at this index.
    Forward(usize, &'static str),
}

/// `mine`: the calling session is known, so a listing without a scope is about
/// its own children, as on this machine.
fn plan(name: &str, args: &Map<String, Value>, mine: bool, local: &[Owner], others: &[Neighbour]) -> Plan {
    // A neighbour's switch that stands for a joined tool (`discover_instances
    // kind: "nodes"`) is planned like that tool; it is still sent by its own name.
    let (route, route_args) = herder::mcp::catalog::joined(name, &Value::Object(args.clone()))
        .unwrap_or((name, Value::Object(args.clone())));
    let tool = routed_tool(route);
    let action = routed_action(route, &route_args);
    let text = |field: &str| args.get(field).and_then(Value::as_str);
    let flat = || FLAT.iter().find(|row| row.name == name || (row.tool == tool && row.action == action.as_deref()));
    let owner = if !matches!(tool, "create" | "deliver" | "discover" | "session" | "sessions" | "stop") {
        None
    } else if let Some(instance) = text("instance_ref") {
        if local.iter().any(|view| view.1 == instance) {
            return Plan::Local;
        }
        others.iter().position(|other| other.instances.iter().any(|row| row["instance_ref"] == instance))
    } else {
        let session = text("session_ref");
        session.and_then(|id| others.iter().position(|other| other.sessions.iter().any(|row| row["session_ref"] == id)))
    };
    if let (Some(index), Some(row)) = (owner, flat()) {
        return Plan::Forward(index, row.name);
    }
    let field = match (tool, action.as_deref()) {
        ("discover", Some("nodes")) => "nodes",
        ("discover", Some("instances")) => "instances",
        ("sessions", Some("list")) => "sessions",
        _ => return Plan::Local,
    };
    // Pages, children and projects are questions about this machine's own registry.
    let own = ["cursor", "parent", "project_ref", "instance_ref"].iter().any(|key| args.get(*key).is_some_and(|v| !v.is_null()));
    let node = text("node_ref");
    let scope = text("scope").unwrap_or(if mine && field == "sessions" && node.is_none() { "mine" } else { "all" });
    if own || args.get("archived") == Some(&json!(true)) || scope != "all" {
        return Plan::Local;
    }
    match node {
        None => Plan::Join(field),
        Some(node) if local.iter().any(|view| view.0 == node) => Plan::Local,
        Some(node) => others.iter().position(|other| other.host.as_deref() == Some(node)).map_or(Plan::Local, |index| Plan::Only(field, index)),
    }
}

/// Only the same unbound owner context as the cabinet may request a fleet view.
fn callback_waits_request(name: &str, args: &Map<String, Value>, owner: bool) -> bool {
    owner && name == "session_list" && args.len() == 1
        && args.get("scope").and_then(Value::as_str) == Some("callback_waits")
}

/// The rows one machine adds to a listing. The native record stays behind: it
/// is large, and the session can be read by its reference.
fn rows(field: &str, other: &Neighbour) -> Vec<Value> {
    // A session just created there is known by its reference alone until the next read.
    let sessions = other.sessions.iter().filter(|row| row["id"].is_string()).map(|row| {
        let mut named = row.clone();
        if let Some(fields) = named.as_object_mut() {
            fields.remove("native");
            fields.insert("node_ref".into(), json!(other.host));
            fields.insert("instance_ref".into(), json!(other.instance(row)));
        }
        named
    });
    match field {
        "nodes" => other.host.iter().map(|host| json!({"node_ref":host})).collect(),
        "instances" => other.instances.clone(),
        _ => sessions.collect(),
    }
}

/// What the caller asked to see of a session listing.
#[derive(Default)]
struct Shape {
    limit: Option<usize>,
    status: Option<String>,
}

impl Shape {
    fn of(args: &Map<String, Value>) -> Self {
        Self {
            limit: args.get("limit").and_then(Value::as_u64).map(|limit| limit as usize),
            status: args.get("status").and_then(Value::as_str).map(str::to_owned),
        }
    }
}

fn with_starters(rows: &mut [Value]) {
    for row in rows.iter_mut().filter(|row| row.is_object()) {
        row["startedBy"] = listing_answer(row);
    }
}

fn newest_first(rows: &mut [Value]) {
    rows.sort_by_key(|row| std::cmp::Reverse(activity_ms(&row["lastActivity"])));
}

/// Adds other machines to a listing. A silent one leaves its last known rows
/// and its error under `sources`, and the listing is no longer complete.
/// A machine that has never answered is known by its key only.
fn source(other: &Neighbour) -> Value {
    match (&other.host, other.error) {
        (None, error) => json!({"node_ref":null,"peer":other.key,"ok":false,"error":error.unwrap_or("not_read_yet")}),
        (host, error) => json!({"node_ref":host,"ok":error.is_none(),"error":error}),
    }
}

/// Nothing is known to be missing of this machine. A roster peer that was tried
/// and never answered may run no herder at all: it is named, but it is no gap.
fn whole(field: &str, other: &Neighbour) -> bool {
    match (&other.host, other.error) {
        (None, error) => error.is_some(),
        (_, error) => error.is_none() && !(field == "sessions" && other.partial),
    }
}

fn join(mut page: Value, field: &str, others: &[&Neighbour], shape: &Shape) -> Value {
    let mut added: Vec<_> = others.iter().flat_map(|other| rows(field, other)).collect();
    let sources: Vec<_> = others.iter().map(|other| source(other)).collect();
    page["complete"] = json!(page["complete"] != false && others.iter().all(|other| whole(field, other)));
    let mut all = page[field].as_array().cloned().unwrap_or_default();
    if field == "sessions" {
        added.retain(|row| shape.status.as_deref().is_none_or(|status| row["status"] == status));
        newest_first(&mut added);
        let room = shape.limit.unwrap_or(ROWS);
        let dropped = added.len().saturating_sub(room);
        if let Some(matched) = page["matched"].as_u64() {
            page["matched"] = json!(matched + added.len() as u64);
        }
        added.truncate(room);
        all.extend(added);
        let mut omitted = dropped;
        if let Some(limit) = shape.limit {
            newest_first(&mut all);
            omitted += all.len().saturating_sub(limit);
            all.truncate(limit);
        }
        with_starters(&mut all);
        if omitted > 0 {
            page["omitted"] = json!(page["omitted"].as_u64().unwrap_or(0) + omitted as u64);
            page["omitted_hint"] = json!("pass node_ref and a larger limit to see more of one machine");
        }
    } else {
        all.extend(added);
    }
    page[field] = json!(all);
    match page["sources"].as_array_mut() {
        Some(known) => known.extend(sources),
        None => page["sources"] = json!(sources),
    }
    page
}

/// A callback names a session of this machine, which the other one cannot wake.
fn forwarded(name: &str, args: &Map<String, Value>) -> (Value, bool) {
    let mut args = args.clone();
    args.remove("action");
    let lost = name == "session_create" && args.insert("on_complete".into(), json!("none")).as_ref() != Some(&json!("none"));
    (Value::Object(args), lost)
}

/// A refused create comes back as a payload with its code, like any refusal.
fn refused(name: &str, reply: &Value) -> bool {
    name == "session_create" && reply["code"].is_string()
}

/// The session that this reply made addressable on the other machine.
fn created<'a>(name: &str, reply: &'a Result<Value, &'static str>) -> Option<&'a str> {
    let reply = reply.as_ref().ok().filter(|_| name == "session_create")?;
    reply.pointer("/create/session_ref")?.as_str()
}

fn answer(name: &str, host: Option<&str>, reply: Result<Value, &'static str>, lost_callback: bool) -> CallToolResponse {
    match reply {
        Ok(mut value) => {
            let refused = refused(name, &value);
            if name == "session_list"
                && let Some(rows) = value.get_mut("sessions").and_then(Value::as_array_mut)
            {
                with_starters(rows);
            }
            if let Some(fields) = value.as_object_mut() {
                fields.insert("node_ref".into(), json!(host));
                if lost_callback {
                    fields.insert("callback_warning".into(), json!("no callback comes from another machine; read the session with session_messages"));
                }
            }
            if refused { CallToolResult::structured_error(value) } else { CallToolResult::structured(value) }.into()
        }
        Err(code) => {
            let read = FLAT.iter().any(|row| row.name == name && row.read_only);
            // These are answered before the call leaves this machine.
            let sent = !matches!(code, "meshd_no_herder_service" | "meshd_peer_unknown" | "meshd_unavailable" | "meshd_request_too_large");
            let effect = if read || !sent { "none" } else { "unknown" };
            CallToolResult::structured_error(json!({"code":code,"effect":effect,"node_ref":host})).into()
        }
    }
}

fn fleet_switch_args(name: &str, args: &Map<String, Value>) -> Option<Value> {
    use herder::mcp::catalog::{self, Discover, Request};
    let mut args = Value::Object(args.clone());
    let req = catalog::dispatch(name, args.clone()).ok()?;
    match req.request {
        Request::Discover(Discover::SetExtension { instance_ref: None, change, .. })
            if matches!(change.key(), "enable" | "disable") => {
                args.as_object_mut()?.remove("action");
                Some(args)
            }
        _ => None,
    }
}

/// The MCP handler of this machine with the other machines beside it.
pub(crate) struct Fleet<H> {
    own: Arc<H>,
    owners: Vec<Owner>,
    /// The session that launched this herder, if one did, is its caller.
    launched: bool,
    mail_events: bool,
    questions:Option<crate::panel::human_question_mcp::Questions>,
    extension_fleet: Arc<crate::fleet_api::Fleet>,
}

impl<H> Fleet<H> {
    pub(crate) fn new(own: Arc<H>, primary: (&str, &str), launched: bool, readers: &[crate::preflight::Reader],questions:Option<crate::panel::human_question_mcp::Questions>, extension_fleet: Arc<crate::fleet_api::Fleet>) -> Self {
        let mut owners: Vec<Owner> = readers.iter().map(|(node, id, ..)| (node.clone(), id.clone())).collect();
        owners.push((primary.0.into(), primary.1.into()));
        Self { own, owners, launched, questions, extension_fleet, mail_events: false }
    }

    pub(crate) fn with_mail_events(mut self, enabled: bool) -> Self {
        self.mail_events = enabled;
        self
    }
}

impl<H: ServerHandler> ServerHandler for Fleet<H> {
    async fn list_skills(&self,p:Option<PaginatedRequestParams>,ctx:RequestContext<RoleServer>)->Result<rmcp::model::ListSkillsResult,ErrorData>{self.own.list_skills(p,ctx).await}
    async fn get_skill(&self,p:rmcp::model::GetSkillRequestParams,ctx:RequestContext<RoleServer>)->Result<rmcp::model::GetSkillResult,ErrorData>{self.own.get_skill(p,ctx).await}
    async fn list_prompts(&self,p:Option<PaginatedRequestParams>,ctx:RequestContext<RoleServer>)->Result<rmcp::model::ListPromptsResult,ErrorData>{self.own.list_prompts(p,ctx).await}
    async fn get_prompt(&self,p:rmcp::model::GetPromptRequestParams,ctx:RequestContext<RoleServer>)->Result<rmcp::model::GetPromptResponse,ErrorData>{self.own.get_prompt(p,ctx).await}
    async fn list_resources(&self,p:Option<PaginatedRequestParams>,ctx:RequestContext<RoleServer>)->Result<rmcp::model::ListResourcesResult,ErrorData>{
        let allowed=match &self.questions {Some(q)=>q.authorized(&ctx).await,None=>false};
        let mut result=self.own.list_resources(p,ctx).await?;
        if allowed {result.resources.push(crate::panel::human_question_mcp::Questions::resource());}
        Ok(result)
    }
    async fn read_resource(&self,p:rmcp::model::ReadResourceRequestParams,ctx:RequestContext<RoleServer>)->Result<rmcp::model::ReadResourceResponse,ErrorData>{
        if p.uri==crate::panel::human_question_mcp::URI {
            return match &self.questions {
                Some(q)=>q.read(&ctx).await,
                None=>Err(ErrorData::resource_not_found("unknown resource",None)),
            };
        }
        self.own.read_resource(p,ctx).await
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.own.get_tool(name)
    }
    fn get_info(&self) -> ServerConfig {
        let mut info=self.own.get_info();
        if self.mail_events {
            info.capabilities.extensions.get_or_insert_with(Default::default)
                .insert(crate::mail_event_stream::EXTENSION.into(), Default::default());
        }
        if self.questions.is_some() {
            if let Some(resources)=info.capabilities.resources.as_mut(){resources.subscribe=Some(true);}
        }
        info
    }
    fn accepted_subscription_filter(&self, filter: &SubscriptionFilter) -> Option<SubscriptionFilter> {
        if self.questions.is_some() && crate::panel::human_question_mcp::Questions::accepts(filter) {
            let mut accepted=SubscriptionFilter::builder().resource_subscription(crate::panel::human_question_mcp::URI);
            if filter.tools_list_changed==Some(true) {accepted=accepted.tools_list_changed();}
            Some(accepted.build())
        } else {self.own.accepted_subscription_filter(filter)}
    }
    async fn listen(&self, subscription: SubscriptionContext) -> Result<(), ErrorData> {
        if crate::panel::human_question_mcp::Questions::accepts(subscription.accepted()) {
            if let Some(questions)=&self.questions {return questions.listen(subscription).await;}
        }
        self.own.listen(subscription).await
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.own.supported_protocol_versions()
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.own.list_tools(request, ctx).await
    }
    async fn get_task(&self, request: GetTaskParams, ctx: RequestContext<RoleServer>) -> Result<GetTaskResult, ErrorData> {
        self.own.get_task(request, ctx).await
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name == "goal_list" {
            let result = self.own.call_tool(request, ctx.clone()).await?;
            return Ok(goal_session_links::enrich(self.own.as_ref(), ctx, result).await);
        }
        let args = request.arguments.clone().unwrap_or_default();
        let caller = ctx.extensions.get::<axum::http::request::Parts>().and_then(|parts| parts.extensions.get::<OpenCodeCallerSession>());
        // The HTTP entry gate has already authenticated the owner. A session-bound
        // caller still goes through its ordinary scoped authority, not the cabinet.
        if !self.launched && caller.is_none()
            && let Some(switch) = fleet_switch_args(&request.name, &args)
        {
            let answer = crate::operator::extensions::switch_fleet(&self.extension_fleet, &switch).await;
            return Ok(CallToolResult::structured(answer).into());
        }
        if callback_waits_request(&request.name, &args, !self.launched && caller.is_none()) {
            let page = self.extension_fleet.callback_waits().await;
            return Ok(CallToolResult::structured(page).into());
        }
        let Some(all) = shared() else { return self.own.call_tool(request, ctx).await };
        let others = all.everyone().await;
        let shape = Shape::of(&args);
        match plan(&request.name, &args, self.launched || caller.is_some(), &self.owners, &others) {
            Plan::Local => self.own.call_tool(request, ctx).await,
            Plan::Only(field, index) => {
                let page = json!({"complete":true,"next_cursor":null,"scope":"configured_owner_instances"});
                Ok(CallToolResult::structured(join(page, field, &[&others[index]], &shape)).into())
            }
            Plan::Join(field) => {
                let result = match self.own.call_tool(request, ctx).await? {
                    CallToolResponse::Complete(result) => result,
                    other => return Ok(other),
                };
                if result.is_error == Some(true) {
                    return Ok(result.into());
                }
                let Some(page) = result.structured_content.clone() else { return Ok(result.into()) };
                let others: Vec<_> = others.iter().collect();
                Ok(CallToolResult::structured(join(page, field, &others, &shape)).into())
            }
            Plan::Forward(index, name) => {
                let other = &others[index];
                let (args, lost) = forwarded(name, &args);
                let reply = all.call(&other.key, name, args).await;
                if let Some(session) = created(name, &reply) {
                    all.created(&other.key, session);
                }
                Ok(answer(name, other.host.as_deref(), reply, lost))
            }
        }
    }
}

#[cfg(test)]
mod tests;
