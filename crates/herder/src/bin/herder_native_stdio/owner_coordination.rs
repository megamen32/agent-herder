//! Coordination actions for an already authenticated owner transport.

use herder::{
    application::{
        coordination::{
            Error, Store, channel_store::ChannelStore, coordinator::Source, mailbox, mail_border,
            mailbox_home, notes::Actor, refusal::Refusal,
        },
        fleet::meshd::{MeshdClient, MeshdFailure},
    },
    auth::identity::{Caller, ConnectionIdentity},
    mcp::{
        catalog::{
            COORDINATION_TOOLS as TOOLS, DeliveryPeer, Request, coordination_is_read as is_read,
        },
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use herder::application::scoped_stop::wait_automation::DependencyRegistry;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

pub struct OwnerCoordination {
    jobs: Option<Arc<herder::application::automation_jobs::JobRegistry>>,
    registry: Arc<DependencyRegistry>,
    store: Option<Store>,
    channels: Option<ChannelStore>,
    local_host: String,
    project: Option<(PathBuf, Option<PathBuf>)>,
    home: Option<MailHome>,
}

/// Mail kept by the herder at a roster key (`AGENT_HERDER_MAIL_HOME`), reached over meshd.
struct MailHome {
    peer: String,
    client: Option<MeshdClient>,
}

impl MailHome {
    /// Every mailbox call goes to the mail home; a failed one is never answered from local files.
    /// The caller's session belongs to this machine and means nothing there, so none is named.
    async fn call(&self, name: &str, args: Value) -> CallToolResult {
        let answer = match &self.client {
            Some(client) => client.call(&self.peer, name, &args).await,
            None => Err(MeshdFailure::Unavailable),
        };
        match answer {
            Ok(value) => match mailbox_home::open(value) {
                Ok(answer) => CallToolResult::structured(answer),
                Err(error) => CallToolResult::structured_error(error),
            },
            Err(cause) => CallToolResult::structured_error(mailbox_home::failure(name, cause)),
        }
    }
}

/// A refusal that says what was wrong with the call, so the next one succeeds.
fn refused(code: &'static str) -> CallToolResult {
    CallToolResult::structured_error(Refusal::from(code).json())
}

impl OwnerCoordination {
    /// The channel store serves the mailbox even where the legacy SQLite
    /// coordination database is not configured.
    pub fn with_channels(mut self, channels: Option<ChannelStore>) -> Self {
        self.channels = channels;
        self
    }

    /// Reads files, also those of other harnesses, so it runs off the server's own thread.
    async fn mailbox(&self, identity: &ConnectionIdentity, name: &str, mut args: Value) -> Option<CallToolResult> {
        let Caller::Principal(principal) = identity.caller() else {
            return Some(refused("unauthorized"));
        };
        if let Some(home) = &self.home {
            return Some(home.call(name, args).await);
        }
        let channels = self.channels.clone()?;
        // Mailbox ids are self-chosen addresses, so no session binding.
        let via = format!("mcp:{}", principal.id.0);
        let session = identity.declared_session().map(str::to_owned);
        let mark = identity.caller_mark().map(str::to_owned);
        let name = name.to_owned();
        let registry = self.registry.clone();
        let host = self.local_host.clone();
        let jobs = self.jobs.clone();
        let identity = identity.clone();
        let answer = tokio::task::spawn_blocking(move || {
            let mut context = mailbox::Context::now(via).map_err(|_| "coordination_unavailable")?;
            context.session = session;
            context.mark = mark;
            // A project that bans accounts or models holds what its agent sends to a member on a banned
            // or unknown account or model: its own letters, and herder's letters about an item it changes.
            // A border that cannot be asked stops no mail: the log says so.
            let border = mail_border::ask(&channels, &name, &mut args, &context).unwrap_or_else(|error| {
                herder::qlog!("mail border could not be asked, the call goes on: {error}");
                None
            });
            if let Some(border) = border.as_ref().filter(|border| border.none()) {
                return Ok(border.warning());
            }
            let resolve = |session: &str| registry.recorded_work_session(&identity, session);
            let mut result = mailbox::call_with_work_sessions(&channels, &name, args, &context, jobs.as_deref(), &resolve)?;
            if let Some(border) = border {
                border.merge(&mut result);
            }
            if name == "goal_list" {
                for item in result["start"].as_array().into_iter().flatten() {
                    let local = item["route"].as_array().into_iter().flatten()
                        .filter_map(|place| place["instance"].as_str())
                        .any(|instance| registry.lists_local_projects(&host, instance));
                    if local && let (Some(folder), Some(topic)) = (item["folder"].as_str(), item["topic"].as_str())
                        && let Err(error) = herder::adapters::openchamber_project::ensure(folder, topic, context.now_ms)
                    {
                        herder::qlog!("OpenChamber project registration failed: {}", error);
                    }
                }
            }
            Ok::<_, Refusal>(result)
        });
        Some(match answer.await {
            Ok(Ok(value)) => CallToolResult::structured(value),
            Ok(Err(refusal)) => CallToolResult::structured_error(refusal.json()),
            // The call broke midway: its line may already be in the file.
            Err(_) => CallToolResult::structured_error(
                json!({"code":"coordination_unavailable","effect":"unknown","message":"The call broke midway, so its line may already be in the file: read the topic before writing again."}),
            ),
        })
    }

    pub fn with_project(mut self, root: PathBuf, release_bridge: Option<PathBuf>) -> Self {
        self.project = Some((root, release_bridge));
        self
    }

    pub fn call(
        &self,
        identity: &ConnectionIdentity,
        verified_session: Option<&str>,
        name: &str,
        mut args: Value,
        authorize_source: impl Fn(&Source) -> bool,
    ) -> Option<CallToolResult> {
        if !TOOLS.contains(&name) {
            return None;
        }
        let Caller::Principal(principal) = identity.caller() else {
            return Some(refused("unauthorized"));
        };
        let Some(store) = self.store.as_ref() else {
            return None;
        };
        let name = if name == "coordination_note" {
            let action = args.as_object_mut().and_then(|args| args.remove("action"));
            match action.as_ref().and_then(Value::as_str) {
                Some("create") => "coordination_note_create",
                Some("list") => "coordination_note_list",
                Some("get") => "coordination_note_get",
                Some("update") => "coordination_note_update",
                Some("delete") => "coordination_note_delete",
                _ => {
                    return Some(CallToolResult::structured_error(
                        Refusal {
                            code: "invalid_arguments",
                            message: "coordination_note needs action: create, list, get, update or delete.".into(),
                        }
                        .json(),
                    ));
                }
            }
        } else {
            name
        };
        if verified_session.is_none()
            && !is_read(name, &args)
            && (name.starts_with("coordination_") || name == "message_reaction")
        {
            return Some(refused("self_binding_required"));
        }
        let actor = Actor {
            principal: &principal.id.0,
            session: verified_session,
            local_host: &self.local_host,
        };
        let advisory_read = is_read(name, &args);
        let result = match name {
            "worker" => store.worker(args),
            "message_reaction" => store.reaction(args, verified_session.unwrap_or(&principal.id.0)),
            "human_messages" => store.human_messages(args, authorize_source),
            "project_digest" => store.digest(args),
            "project_integration" => match self.project.as_ref() {
                Some((root, bridge)) => {
                    herder::application::coordination::coordinator::project_integration(
                        args,
                        root,
                        bridge.as_deref(),
                        None,
                    )
                }
                None => Err(Error("workspace_grant_required")),
            },
            _ => store.note_call(name, args, &actor),
        };
        Some(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(Error("coordination_unavailable")) if advisory_read => {
                let mut value = json!({"partial":true,"code":"coordination_unavailable"});
                match name {
                    "coordination_note_list" => value["notes"] = json!([]),
                    "worker" => value["workers"] = json!([]),
                    "message_reaction" => value["reactions"] = json!([]),
                    _ => {}
                }
                CallToolResult::structured(value)
            }
            Err(Error(code)) => {
                CallToolResult::structured_error(Refusal::from(code).json())
            }
        })
    }
}

/// Mount on trusted owner profiles only. The database path comes from the
/// launch environment, never from an MCP request.
pub(super) fn mount(
    inner: Arc<dyn ApplicationPort>,
    jobs: Option<Arc<herder::application::automation_jobs::JobRegistry>>,
    registry: Arc<DependencyRegistry>,
    host: &str,
    caller: Option<&DeliveryPeer>,
) -> Arc<dyn ApplicationPort> {
    let database = std::env::var_os("AGENT_HERDER_COORDINATION_DB")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let channels = ChannelStore::from_env();
    let home = std::env::var(mailbox_home::VARIABLE).ok();
    let home = mailbox_home::home(home.as_deref()).unwrap_or_else(|_| {
        herder::qlog!("{}", mailbox_home::INVALID_WARNING);
        None
    });
    let home = home.map(|peer| MailHome {
        peer,
        client: MeshdClient::from_env(),
    });
    if database.is_none() && channels.is_none() && home.is_none() {
        return inner;
    }
    let mut coordinator = OwnerCoordination {
        jobs,
        registry,
        store: database.map(Store::new),
        channels: None,
        local_host: host.into(),
        project: None,
        home,
    }
    .with_channels(channels);
    if let Some(root) = std::env::var_os("AGENT_HERDER_COORDINATION_PROJECT_ROOT")
        .and_then(|root| PathBuf::from(root).canonicalize().ok())
    {
        coordinator = coordinator.with_project(
            root,
            std::env::var_os("AGENT_HERDER_COORDINATION_BRIDGE_CONFIG").map(PathBuf::from),
        );
    }
    Arc::new(Mounted {
        inner,
        coordinator,
        caller: caller.cloned(),
    })
}

#[path = "owner_coordination/wait_resources.rs"]
mod wait_resources;

struct Mounted {
    inner: Arc<dyn ApplicationPort>,
    coordinator: OwnerCoordination,
    caller: Option<DeliveryPeer>,
}

impl ApplicationPort for Mounted {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: Request,
    ) -> ApplicationFuture<'a> {
        if let Request::Coordination { name, arguments } = request {
            Box::pin(async move {
                if mailbox::TOOLS.contains(&name) {
                    let mut arguments = arguments;
                    let wait_resources = if name == "goal_list" {
                        match arguments.as_object_mut().and_then(|a| a.remove("waitResources")) {
                            None => false,
                            Some(Value::Bool(value)) => value,
                            Some(_) => return Some(refused("invalid_arguments")),
                        }
                    } else { false };
                    let want_resources = wait_resources
                        && ["start","hand","watch","results"].iter().all(|key| arguments[*key].is_null() || arguments[*key] == false);
                    let mut answer = self.coordinator.mailbox(identity, name, arguments).await?;
                    if want_resources && answer.is_error != Some(true) {
                        // The same authenticated identity and existing resource
                        // policy still decide access; failed/refused reads
                        // never become an empty complete queue snapshot.
                        let source = self.inner.call(identity, Request::Resource(herder::mcp::catalog::Resource::Status { resource_ref: None })).await;
                        let (rows, complete) = wait_resources::project(source);
                        if let Some(value) = answer.structured_content.as_mut().filter(|v| v.is_object()) {
                            value["waitResources"] = json!(rows);
                            value["waitResourcesComplete"] = json!(complete);
                            value["waitResourcesScope"] = json!("authorized_resource_overview");
                            if let Some(value) = answer.structured_content.take() {
                                return Some(CallToolResult::structured(value));
                            }
                        }
                    }
                    return Some(answer);
                }
                self.coordinator.call(
                    identity,
                    self.caller
                        .as_ref()
                        .map(|peer| peer.native_session_id.as_str()),
                    name,
                    arguments,
                    |source| {
                        self.caller.as_ref().is_some_and(|peer| {
                            source.harness == peer.harness
                                && source.session_id == peer.native_session_id
                        })
                    },
                )
            })
        } else {
            self.inner.call(identity, request)
        }
    }
}

#[cfg(test)]
#[path = "owner_coordination_mail_border_tests.rs"]
mod mail_border_tests;
#[cfg(test)]
#[path = "owner_coordination_tests.rs"]
mod tests;
