#![cfg(target_os = "linux")]

use herder::{
    application::project_release_bridge::token_claim_id,
    domain::{
        address::{Authorization, NodeRef},
        resource::{ResourceClaim, ResourceDescriptor, ResourceKind, ResourceRef, ResourceScope},
    },
    ownership::{
        claim,
        manifest::{AuthorityRoute, ResourceMarker, StorageAuthority, StorageId, StorageMarker},
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
#[path = "support/fixture_root.rs"]
mod fixture_root;
fn binary() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_herder_resource_bridge"))
}
fn write_private(path: &Path, value: &impl Serialize) {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    serde_json::to_writer(&mut file, value).unwrap();
    file.write_all(b"\n").unwrap();
    file.sync_all().unwrap();
}
struct Fixture {
    root: PathBuf,
    executable: PathBuf,
    config: PathBuf,
    ledger: PathBuf,
    process_config: PathBuf,
    runtime_settings: PathBuf,
    projects: [PathBuf; 2],
    fleet: PathBuf,
    authority: StorageAuthority,
    resource: ResourceRef,
}
impl Fixture {
    fn new() -> Self {
        let root = fixture_root::fresh("herder-release-bridge");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let executable = root.join("herder_resource_bridge");
        copy_binary(&executable);
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let projects = [root.join("project-a.git"), root.join("project-b.git")];
        let fleet = root.join("fleet");
        for p in [&projects[0], &projects[1], &fleet] {
            fs::create_dir(p).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let authority = StorageAuthority {
            storage_id: StorageId("bridge-fixture".into()),
            authority_node: NodeRef("node-fixture".into()),
            root: root.join("resources-authority"),
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        };
        let resource = ResourceRef("deployment-fixture".into());
        fs::create_dir_all(authority.root.join("resources").join(&resource.0)).unwrap();
        for p in [
            &authority.root,
            &authority.root.join("resources"),
            &authority.root.join("resources").join(&resource.0),
        ] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        write_private(
            &authority.root.join("storage.json"),
            &StorageMarker {
                schema: authority.schema.clone(),
                storage_id: authority.storage_id.clone(),
            },
        );
        let descriptor = ResourceDescriptor::new(
            resource.clone(),
            ResourceScope::Global,
            ResourceKind::Deployment,
            "fixture-only-deployment".into(),
            authority.storage_id.0.clone(),
            None,
            1,
        );
        write_private(
            &authority
                .root
                .join("resources")
                .join(&resource.0)
                .join("resource.json"),
            &ResourceMarker {
                schema: authority.schema.clone(),
                storage_id: authority.storage_id.clone(),
                resource_ref: resource.clone(),
                scope: ResourceScope::Global,
                descriptor: Some(descriptor),
            },
        );
        let process_config = root.join("process-config.json");
        write_private(
            &process_config,
            &json!({"version":1,"node_ref":"node-fixture","worker":executable,
            "execution_root":root.join("executions"),"resources":authority,"administrators":["bridge-admin"]}),
        );
        let config = root.join("bridge-config.json");
        let runtime_settings = root.join("harness-runtime-settings.json");
        let ledger = root.join("legacy-ledger.json");
        write_private(
            &runtime_settings,
            &json!({"version":1,"releaseOccupancyEnabled":true}),
        );
        let f = Self {
            root,
            executable,
            config,
            ledger,
            process_config,
            runtime_settings,
            projects,
            fleet,
            authority,
            resource,
        };
        f.write_config();
        f.write_ledger();
        f
    }
    fn write_config(&self) {
        write_private(
            &self.config,
            &json!({"version":1,"process_config":self.process_config,"ledger":self.ledger,
            "seal_id":"fixture-seal","principal_ref":"bridge-admin",
            "runtime_settings_path":self.runtime_settings,"mappings":[
                {"project":self.projects[0],"resource_ref":self.resource,"revision":1,"previous_fence":7,
                 "deployment_target":{"fleetDir":self.fleet,"unit":"fixture.service"}},
                {"project":self.projects[1],"resource_ref":self.resource,"revision":1,"previous_fence":41,
                 "deployment_target":{"fleetDir":self.fleet,"unit":"fixture.service"}}
            ]}),
        );
    }
    fn write_ledger(&self) {
        write_private(
            &self.ledger,
            &json!({"version":2,"canonical":{"version":1,"config":self.config,
            "bridge":self.executable.canonicalize().unwrap(),"seal_id":"fixture-seal"},"projects":{}}),
        );
    }
    fn owner() -> Value {
        let process = herder::process::capture_process(std::process::id(), "node-fixture").unwrap();
        json!({"hostId":"fixture-host","harness":"fixture-harness","nativeSessionId":"fixture-session",
            "process":{"pid":process.pid,"bootId":process.boot_id,"startTicks":process.start_ticks}})
    }
    fn request(&self, action: &str, project: usize) -> Value {
        json!({"action":action,"project":self.projects[project]})
    }
    fn acquire_request(&self, project: usize, token: &str) -> Value {
        let mut r = self.request("acquire", project);
        r["owner"] = Self::owner();
        r["token"] = json!(token);
        r["ttlSeconds"] = json!(300);
        r
    }
    fn proof_request(&self, action: &str, project: usize, token: &str, fence: u64) -> Value {
        let mut r = self.request(action, project);
        r["owner"] = Self::owner();
        r["token"] = json!(token);
        r["fence"] = json!(fence);
        r
    }
    fn call(&self, request: Value) -> Value {
        call(&self.executable, &self.config, request)
    }
    fn resource_dir(&self) -> PathBuf {
        self.authority.root.join("resources").join(&self.resource.0)
    }
    fn force_expired(&self) {
        let path = self.resource_dir().join("owner.json");
        let mut owner: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        owner["claim"]["expires_at"] = json!("unix-seconds:1");
        write_private(&path, &owner);
    }
    fn set_occupancy_enabled(&self, enabled: bool) {
        write_private(
            &self.runtime_settings,
            &json!({"version":1,"releaseOccupancyEnabled":enabled}),
        );
    }
    fn set_runtime_settings(&self, value: Value) {
        write_private(&self.runtime_settings, &value);
    }
    fn guard(&self, token: &str, fence: u64) -> GuardProcess {
        let mut p = GuardProcess::start(&self.executable, &self.config);
        let result = p.send(self.proof_request("guard", 0, token, fence));
        assert_eq!(result["ok"], true, "guard failed: {result}");
        assert_eq!(result["result"]["guarded"], true);
        p
    }
}

#[test]
fn disabled_runtime_occupancy_bypasses_guard_without_writing_binding() {
    let f = Fixture::new();
    let token = "a".repeat(64);
    let acquired = f.call(f.acquire_request(0, &token));
    assert_eq!(acquired["ok"], true);
    let fence = acquired["result"]["lease"]["fence"].as_u64().unwrap();
    f.set_occupancy_enabled(false);

    let mut guard = GuardProcess::start(&f.executable, &f.config);
    let admitted = guard.send(f.proof_request("guard", 0, &token, fence));
    assert_eq!(admitted["ok"], true, "disabled guard failed: {admitted}");
    assert_eq!(admitted["result"]["guarded"], true);
    assert_eq!(admitted["result"]["bypassed"], true);
    assert!(!f.resource_dir().join("execution-binding.json").exists());
    assert_eq!(
        guard.send(json!({"action":"check"}))["result"]["bypassed"],
        true
    );
    assert_eq!(
        guard.send(json!({"action":"finished"}))["result"]["finished"],
        true
    );
}

#[test]
fn legacy_runtime_settings_cannot_enable_release_occupancy() {
    let f = Fixture::new();
    f.set_runtime_settings(json!({"version":2,"releaseOccupancyEnabled":true}));
    let result = f.call(f.acquire_request(0, &"a".repeat(64)));
    assert_eq!(result["ok"], true);
    assert_eq!(result["result"]["disabled"], true);
    assert_eq!(result["result"]["lease"], Value::Null);
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

include!("project_release_bridge/ownership_and_fencing.rs");
include!("project_release_bridge/guard_expiry.rs");
include!("project_release_bridge/acquisition_identity.rs");

#[path = "support/project_release_reconcile/mod.rs"]
mod reconciliation;

#[path = "support/project_release_process.rs"]
mod process;
#[path = "support/project_release_stderr.rs"]
mod stderr;
#[path = "support/project_release_targets.rs"]
mod targets;
use process::{GuardProcess, call, copy_binary};

#[test]
fn corrupt_claim_store_returns_advisory_result() {
    let f = Fixture::new();
    fs::write(f.resource_dir().join("owner.json"), b"broken").unwrap();
    let response = f.call(f.acquire_request(0, &"f".repeat(64)));
    assert_eq!(response["result"]["lease"], "unavailable_proceeding");
}

#[test]
fn rollout_waiter_keeps_its_position_across_bridge_processes() {
    let f = Fixture::new();
    let first_token = "6".repeat(64);
    let first = f.call(f.acquire_request(0, &first_token));
    let mut second = f.acquire_request(0, &"7".repeat(64));
    second["owner"]["nativeSessionId"] = json!("waiting-session");
    let queued = f.call(second.clone());
    assert_eq!(queued["result"]["status"], "queued");
    assert_eq!(queued["result"]["ahead"], 1);
    assert_eq!(
        f.call(second.clone())["result"]["queue_id"],
        queued["result"]["queue_id"]
    );
    let released = f.call(f.proof_request(
        "release",
        0,
        &first_token,
        first["result"]["lease"]["fence"].as_u64().unwrap(),
    ));
    assert_eq!(released["result"]["released"], true);
    assert_eq!(
        f.call(f.request("status", 0))["result"]["holder"]["session_id"],
        "waiting-session"
    );
    assert_eq!(f.call(second)["result"]["acquired"], true);
}
