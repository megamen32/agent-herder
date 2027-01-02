//! Herder's workflow transport and scheduler startup. Session adapters supply
//! ports; the workflow store and compatibility job routing live here.
pub mod ahap;

use super::{
    native_exec, native_exec::NativeExec, CloudWorkflowCallback, WorkflowApplication,
    WorkflowCompletionReader, WorkflowCreateResolver, WorkflowHost,
};
use crate::{
    application::{
        automation_jobs::{listed, JobRegistry},
        fleet::relay::Relay,
    },
    auth::identity::ConnectionIdentity,
    domain::address::InstanceRef,
    mcp::{
        catalog::Request,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct WorkflowStore {
    database: PathBuf,
    application: WorkflowApplication,
}

pub struct WorkflowPorts {
    pub create: Arc<dyn ApplicationPort>,
    pub create_resolver: Arc<dyn WorkflowCreateResolver>,
    pub deliver: Arc<dyn ApplicationPort>,
    pub reader: Arc<dyn WorkflowCompletionReader>,
}

/// Preserve pre-cutover process records and the existing owner of untagged
/// workflow runs. These are storage compatibility choices, not capabilities.
pub struct LegacyJobs {
    pub resume_untagged: bool,
    pub include_owner_registry: bool,
}

impl WorkflowStore {
    pub fn open(database: &Path) -> io::Result<Self> {
        Ok(Self {
            database: database.to_owned(),
            application: WorkflowApplication::open(database)?,
        })
    }

    pub fn open_with_jobs(database: &Path, jobs: Arc<JobRegistry>) -> io::Result<Self> {
        Ok(Self {
            database: database.to_owned(),
            application: WorkflowApplication::open_with_jobs(database, jobs)?,
        })
    }

    /// Waits and coordination read the very same run registry as the tick.
    pub fn jobs(&self) -> Arc<JobRegistry> {
        self.application.jobs.clone()
    }

    pub fn bind(
        self,
        identity: ConnectionIdentity,
        instance: &InstanceRef,
        cwd: &Path,
        ports: WorkflowPorts,
        legacy: LegacyJobs,
        native_exec: Option<Arc<NativeExec>>,
    ) -> WorkflowRuntime {
        let principal = native_exec::principal(&identity).map(str::to_owned);
        let owner_jobs = principal
            .as_ref()
            .filter(|_| legacy.include_owner_registry)
            .map(|p| {
                JobRegistry::owner_path(&self.database, p, &instance.node.0, &instance.instance_id)
            });
        let app = self
            .application
            .with_legacy_jobs(legacy.resume_untagged)
            .with_host(WorkflowHost {
                identity,
                create: ports.create,
                create_resolver: Some(ports.create_resolver),
                deliver: ports.deliver,
                mcp: Relay::link(),
                callback: Some(Arc::new(CloudWorkflowCallback)),
                reader: ports.reader,
                instance_ref: instance.instance_id.clone(),
                cwd: cwd.to_string_lossy().into_owned(),
                reads: Default::default(),
            });
        WorkflowRuntime {
            application: Arc::new(match native_exec {
                Some(executor) => app.with_native_exec(executor),
                None => app,
            }),
            jobs: JobPort::Bound {
                principal,
                owner_jobs,
            },
            sync_at_startup: true,
        }
    }

    /// Keep the workflow store mounted when the session adapter cannot start.
    /// A personal cabinet can still schedule local workflows. An offline fleet
    /// seat supplies no host and cannot claim its neighbours' cron or legacy jobs.
    pub fn bind_unavailable(
        self,
        cabinet: Option<WorkflowHost>,
        resume_untagged: bool,
        native_exec: Option<Arc<NativeExec>>,
    ) -> WorkflowRuntime {
        let owns_legacy_jobs = unavailable_owns_legacy_jobs(cabinet.is_some(), resume_untagged);
        let app = self.application.with_legacy_jobs(owns_legacy_jobs);
        let app = match cabinet {
            Some(host) => app.with_host(host),
            None => app,
        };
        WorkflowRuntime {
            application: Arc::new(match native_exec {
                Some(executor) => app.with_native_exec(executor),
                None => app,
            }),
            jobs: JobPort::WorkflowOnly,
            sync_at_startup: false,
        }
    }
}

fn unavailable_owns_legacy_jobs(has_cabinet: bool, resume_untagged: bool) -> bool {
    has_cabinet && resume_untagged
}

pub struct WorkflowRuntime {
    application: Arc<WorkflowApplication>,
    jobs: JobPort,
    sync_at_startup: bool,
}

enum JobPort {
    // The application itself checks the caller and each stored job.
    WorkflowOnly,
    Bound {
        principal: Option<String>,
        owner_jobs: Option<PathBuf>,
    },
}

impl WorkflowRuntime {
    /// Mount over the complete session application, including coordination.
    /// The caller can defer activation until a prepared binding is published.
    pub fn mount(
        self,
        inner: Arc<dyn ApplicationPort>,
    ) -> (Arc<dyn ApplicationPort>, impl FnOnce() + Send + Sync) {
        let application = self.application.clone();
        let sync_at_startup = self.sync_at_startup;
        let port: Arc<dyn ApplicationPort> = Arc::new(WorkflowPort {
            inner,
            runtime: self,
        });
        let reads = port.clone();
        let activate = move || {
            application.attach_reads(reads);
            if sync_at_startup {
                // These startup operations report failures without stopping Herder.
                for line in application.sync_release_workflows_at_startup() {
                    crate::qlog!("{line}");
                }
                for line in application.register_autopilot_discovery_at_startup() {
                    crate::qlog!("{line}");
                }
            }
            application.start_tick();
        };
        (port, activate)
    }

    async fn call_jobs(
        &self,
        identity: &ConnectionIdentity,
        request: Request,
    ) -> Option<CallToolResult> {
        let JobPort::Bound {
            principal,
            owner_jobs,
        } = &self.jobs
        else {
            return self.application.call_jobs(identity, request).await;
        };
        if principal
            .as_deref()
            .is_none_or(|owner| native_exec::principal(identity) != Some(owner))
        {
            return Some(WorkflowApplication::error("unauthorized"));
        }
        let Some(path) = owner_jobs else {
            return self.application.call_jobs(identity, request).await;
        };
        let limit = match &request {
            Request::JobList(input) => Some(listed(input.limit)),
            _ => None,
        };
        let workflow = self
            .application
            .call_jobs(identity, request.clone())
            .await?;
        if !use_legacy_jobs(limit.is_some(), &workflow) {
            return Some(workflow);
        }
        let Ok(owner_jobs) = JobRegistry::open(path) else {
            return Some(WorkflowApplication::error("job_store_unavailable"));
        };
        let owner = owner_jobs.call(identity, request).await?;
        match (
            limit,
            owner.is_error,
            &owner.structured_content,
            &workflow.structured_content,
        ) {
            (Some(limit), error, Some(owner), Some(workflows)) if error != Some(true) => {
                let jobs = combined_job_list(&owner["jobs"], &workflows["jobs"], limit);
                Some(CallToolResult::structured(json!({"jobs": jobs})))
            }
            _ => Some(owner),
        }
    }
}

struct WorkflowPort {
    inner: Arc<dyn ApplicationPort>,
    runtime: WorkflowRuntime,
}

impl ApplicationPort for WorkflowPort {
    fn instance_harness(&self, instance_ref: &str) -> Option<String> {
        self.inner.instance_harness(instance_ref)
    }

    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: Request,
    ) -> ApplicationFuture<'a> {
        match route(&request) {
            Route::Workflow => self.runtime.application.call(identity, request),
            Route::Jobs => Box::pin(self.runtime.call_jobs(identity, request)),
            Route::Session => self.inner.call(identity, request),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
    Workflow,
    Jobs,
    Session,
}

fn route(request: &Request) -> Route {
    match request {
        Request::Workflow(_) | Request::Block(_) => Route::Workflow,
        Request::JobList(_) | Request::JobGet(_) | Request::JobCancel(_) => Route::Jobs,
        _ => Route::Session,
    }
}

fn use_legacy_jobs(list: bool, result: &CallToolResult) -> bool {
    if list {
        result.is_error != Some(true)
    } else {
        // Only a miss permits fallback: denial, corruption, and an actual
        // workflow receipt remain authoritative.
        result
            .structured_content
            .as_ref()
            .is_some_and(|value| value["code"] == "job_not_found")
    }
}

fn combined_job_list(owner: &Value, workflows: &Value, limit: usize) -> Value {
    let mut records = std::collections::BTreeMap::new();
    for record in [owner, workflows]
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
    {
        if let Some(id) = record["id"].as_str() {
            records.insert(id, record.clone());
        }
    }
    let mut records: Vec<_> = records.into_values().collect();
    records.sort_by_key(|record| std::cmp::Reverse(record["created_at_ms"].as_u64().unwrap_or(0)));
    records.truncate(limit);
    json!(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::catalog::dispatch;

    #[test]
    fn splits_workflow_and_compatibility_jobs_from_owner_calls() {
        for (tool, args, expected) in [
            ("workflow", json!({"action":"list"}), Route::Workflow),
            ("workflow_block", json!({"action":"list"}), Route::Workflow),
            ("job_list", json!({}), Route::Jobs),
            ("job_get", json!({"jobId":"job-1"}), Route::Jobs),
            ("job_cancel", json!({"jobId":"job-1"}), Route::Jobs),
            (
                "wait",
                json!({"action":"await","target":{"kind":"workflow_run","run_id":"job-1"}}),
                Route::Session,
            ),
        ] {
            let request = dispatch(tool, args).unwrap().request;
            assert_eq!(route(&request), expected, "{tool}");
        }
    }

    #[test]
    fn unavailable_legacy_jobs_require_a_cabinet_and_resume_permission() {
        for (has_cabinet, resume_untagged, expected) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            assert_eq!(
                unavailable_owns_legacy_jobs(has_cabinet, resume_untagged),
                expected,
                "has_cabinet={has_cabinet}, resume_untagged={resume_untagged}"
            );
        }
    }

    #[tokio::test]
    async fn unavailable_fleet_mount_reads_saved_work_without_taking_over() {
        use crate::auth::identity::{Caller, PrincipalId, VerifiedPrincipal};
        use crate::mcp::catalog::WorkflowTrigger;

        struct NoSessionAdapter;
        impl ApplicationPort for NoSessionAdapter {
            fn call<'a>(
                &'a self,
                _: &'a ConnectionIdentity,
                _: Request,
            ) -> ApplicationFuture<'a> {
                Box::pin(async { panic!("workflow request escaped to the session adapter") })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let store = WorkflowStore::open(&db).unwrap();
        let source = "export default async function main() { return 'saved'; }";
        store
            .application
            .workflows
            .save_source_with_triggers(
                "saved",
                source,
                None,
                Some(vec![WorkflowTrigger {
                    cron: Some("0 0 * * *".into()),
                    webhook: None,
                    resource: None,
                }]),
                None,
            )
            .unwrap();
        let schedules = store.application.workflows.list_automations(None).unwrap();
        let due = schedules[0].next_fire_at_ms.unwrap();
        let (job, _) = store
            .jobs()
            .admit(
                "workflow",
                "saved:fixture",
                None,
                Some(json!({"source": source, "owner_principal": "owner"})),
                |_| false,
            )
            .unwrap();
        drop(store);

        let runtime = WorkflowStore::open(&db)
            .unwrap()
            .bind_unavailable(None, true, None);
        assert!(!runtime.application.owns_job(&job));
        runtime.application.tick_cron_automations_at(due);
        assert_eq!(
            runtime.application.workflows.list_automations(None).unwrap(),
            schedules
        );
        let (port, _) = runtime.mount(Arc::new(NoSessionAdapter));
        let identity = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("owner".into()),
            }),
            None,
        );
        for (tool, args, pointer, expected) in [
            ("workflow_get", json!({"name":"saved"}), "/workflow/name", "saved"),
            ("job_list", json!({}), "/jobs/0/id", job.id.as_str()),
        ] {
            let request = dispatch(tool, args).unwrap().request;
            let response = port.call(&identity, request).await.unwrap();
            let body = response.structured_content.unwrap();
            assert_eq!(body.pointer(pointer).and_then(Value::as_str), Some(expected));
        }
    }

    #[test]
    fn only_a_miss_allows_a_lookup_in_the_old_owner_registry() {
        for (response, lookup, list) in [
            (WorkflowApplication::error("job_not_found"), true, false),
            (WorkflowApplication::error("unauthorized"), false, false),
            (
                WorkflowApplication::error("job_store_unavailable"),
                false,
                false,
            ),
            (CallToolResult::structured(json!({"jobs": []})), false, true),
        ] {
            assert_eq!(use_legacy_jobs(false, &response), lookup);
            assert_eq!(use_legacy_jobs(true, &response), list);
        }
    }

    #[test]
    fn native_job_alias_merge_preserves_both_registries_and_applies_one_limit() {
        let owner = json!([{"id":"legacy","created_at_ms":1},{"id":"shared","created_at_ms":2}]);
        let workflow = json!([{"id":"native","created_at_ms":3},{"id":"shared","created_at_ms":2,"workflow":true}]);
        let all = combined_job_list(&owner, &workflow, 100);
        assert_eq!(all.as_array().unwrap().len(), 3);
        assert_eq!(all[0]["id"], "native");
        assert_eq!(all[1]["workflow"], true);
        assert_eq!(combined_job_list(&owner, &workflow, 1), json!([all[0]]));
        assert_eq!(combined_job_list(&owner, &workflow, 0), json!([]));
    }
}
