//! Isolated resource fixtures with an injected restart executor. No service calls.
use super::*;
use crate::{
    domain::{
        address::NodeRef,
        resource::{ResourceDescriptor, ResourceKind, ResourceScope},
    },
    ownership::manifest::{
        AuthorityRoute, ResourceMarker, StorageAuthority, StorageId, StorageMarker,
    },
};
use std::{cell::Cell, os::unix::fs::PermissionsExt, process::Command};

fn private(path: &Path, value: &impl Serialize) {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    serde_json::to_writer(&mut f, value).unwrap();
    f.write_all(b"\n").unwrap();
    f.sync_all().unwrap();
}
fn pin(path: &Path) -> FilePin {
    FilePin {
        path: path.into(),
        sha256: hex(&Sha256::digest(fs::read(path).unwrap())),
    }
}
fn identity(pid: u32) -> ProcessIdentity {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    ProcessIdentity {
        pid,
        boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
            .into(),
        start_ticks: fields[19].parse().unwrap(),
    }
}
fn success() -> SystemctlResult {
    SystemctlResult {
        spawned: true,
        exit_code: Some(0),
        signal: None,
        timed_out: false,
        stdout_sha256: hex(&Sha256::digest([])),
        stderr_sha256: hex(&Sha256::digest([])),
        stdout_bytes: 0,
        stderr_bytes: 0,
        error_code: None,
    }
}
struct Fixture {
    root: PathBuf,
    config: PathBuf,
    evidence: PathBuf,
    plan: PathBuf,
    request: Value,
    authority: StorageAuthority,
    resource: ResourceRef,
    binding: Vec<u8>,
    intent: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        Self::with_target(UNIT)
    }
    fn with_target(target_unit: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-ts-repair-fixture-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        create_private_directory(&root).unwrap();
        let project = root.join("project.git");
        let fleet = root.join("fleet");
        create_private_directory(&project).unwrap();
        create_private_directory(&fleet).unwrap();
        let executable = root.join("sealed-bridge");
        private(&executable, &json!("#!/bin/sh\n"));
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let authority = StorageAuthority {
            storage_id: StorageId("repair-storage".into()),
            authority_node: NodeRef("repair-node".into()),
            root: root.join("authority"),
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        };
        let resource = ResourceRef(format!(
            "repair-deployment-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let resource_dir = authority.root.join("resources").join(&resource.0);
        for dir in [
            &authority.root,
            &authority.root.join("resources"),
            &resource_dir,
        ] {
            create_private_directory(dir).unwrap();
        }
        private(
            &authority.root.join("storage.json"),
            &StorageMarker {
                schema: "v1".into(),
                storage_id: authority.storage_id.clone(),
            },
        );
        private(
            &resource_dir.join("resource.json"),
            &ResourceMarker {
                schema: "v1".into(),
                storage_id: authority.storage_id.clone(),
                resource_ref: resource.clone(),
                scope: ResourceScope::Global,
                descriptor: Some(ResourceDescriptor::new(
                    resource.clone(),
                    ResourceScope::Global,
                    ResourceKind::Deployment,
                    "repair-fixture".into(),
                    authority.storage_id.0.clone(),
                    None,
                    1,
                )),
            },
        );
        let process = root.join("process.json");
        private(
            &process,
            &json!({"version":1,"node_ref":"repair-node","worker":executable,
            "execution_root":root.join("executions"),"resources":authority,"administrators":["repair-owner"]}),
        );
        let config = root.join("config.json");
        let runtime_settings = root.join("harness-runtime-settings.json");
        let ledger = root.join("ledger.json");
        private(
            &runtime_settings,
            &json!({"version":1,"releaseOccupancyEnabled":true}),
        );
        private(
            &config,
            &json!({"version":1,"process_config":process,"ledger":ledger,"seal_id":"repair-seal",
            "principal_ref":"repair-owner","runtime_settings_path":runtime_settings,
            "mappings":[{"project":project,"resource_ref":resource,"revision":1,
                "previous_fence":121,"deployment_target":{"fleetDir":fleet,"unit":target_unit}}]}),
        );
        private(
            &ledger,
            &json!({"version":2,"canonical":{"version":1,"config":config,"bridge":executable,
            "seal_id":"repair-seal"},"projects":{}}),
        );
        let owner_process = identity(std::process::id());
        let owner = json!({"hostId":"fixture-host","harness":"fixture","nativeSessionId":"fixture-session",
            "process":{"pid":owner_process.pid,"bootId":owner_process.boot_id,"startTicks":owner_process.start_ticks}});
        let token = "a".repeat(64);
        let mut bridge = Bridge::open_registered(&config, &executable).unwrap();
        let acquired = bridge
            .handle(
                serde_json::from_value(json!({"action":"acquire","project":project,
            "owner":owner,"token":token,"ttlSeconds":300}))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(acquired["lease"]["fence"], 122);
        let proof = json!({"project":project,"owner":owner,"token":token,"fence":122,
            "deploymentTarget":{"fleetDir":fleet,"unit":target_unit}});
        let guarded=bridge.handle(serde_json::from_value(json!({"action":"guard","project":project,
            "owner":owner,"token":token,"fence":122,"deploymentTarget":{"fleetDir":fleet,"unit":target_unit}})).unwrap()).unwrap();
        let guard_id = guarded["guardId"].as_str().unwrap();
        let original_intent = resource_dir
            .join("compat-guards")
            .join(format!("{guard_id}.intent.json"));
        let intent = resource_dir
            .join("compat-guards")
            .join(format!("{guard_id}.ts-repair.intent.json"));
        drop(bridge);
        let binding = fs::read(resource_dir.join("execution-binding.json")).unwrap();
        let mut old = Command::new("/usr/bin/sleep").arg("30").spawn().unwrap();
        let coordinator = identity(old.id());
        old.kill().unwrap();
        old.wait().unwrap();
        let live = identity(std::process::id());
        let node_file = root.join("runtime-node");
        private(&node_file, &json!({"fixture":"node"}));
        let entry = root.join("entry.js");
        private(&entry, &json!({"fixture":"entry"}));
        let current = json!({"process":{"pid":live.pid,"boot_id":live.boot_id,"start_ticks":live.start_ticks.to_string(),
            "entry":entry,"entry_sha256":pin(&entry).sha256,"node_binary":node_file,"node_sha256":pin(&node_file).sha256},
            "runtime":{"source_commit":"d".repeat(40)},"canonical":{"config":"fixture-canonical"},
            "service":{"unit":UNIT}});
        let job = root.join("job");
        create_private_directory(&job).unwrap();
        let selector = root.join("selector.json");
        let launcher = root.join("launcher.py");
        private(&selector, &json!({"fixture":"selector"}));
        private(&launcher, &json!({"fixture":"launcher"}));
        let state = job.join("state.json");
        private(
            &state,
            &json!({"job_id":"rollout-fixture","job_dir":job,"phase":"unknown","coordinator":coordinator,
            "scheduler_identity":current,"release_identity":{"project":project,"owner":owner,"fence":122},
            "deployment_target":{"fleetDir":fleet,"unit":target_unit},"release_state":ledger,
            "selector":selector,"launcher":launcher,"selector_after_sha256":pin(&selector).sha256,
            "launcher_after_sha256":pin(&launcher).sha256}),
        );
        let snapshot = job.join("original-state.json");
        fs::copy(&state, &snapshot).unwrap();
        let original_plan = job.join("original-plan.json");
        private(
            &original_plan,
            &json!({"state":pin(&state),"job_id":"rollout-fixture","original_state_snapshot":pin(&snapshot)}),
        );
        let occupancy = root.join(".selector.json.process-leases-rollout.json");
        private(
            &occupancy,
            &json!({"phase":"active","job_id":"rollout-fixture","job_dir":job,"selector":selector}),
        );
        let plan = job.join("repair-plan.json");
        private(
            &plan,
            &json!({"version":1,"kind":"herder-canonical-ts-repair-plan-v1","operation":"restart_ts",
            "job_id":"rollout-fixture","request_key":"repair-fixture-one","original_plan":pin(&original_plan),
            "old_scheduler_identity":current,"native_runtime":{},
            "selector_sha256":pin(&selector).sha256,"launcher_sha256":pin(&launcher).sha256,
            "systemctl":pin(Path::new(SYSTEMCTL))}),
        );
        let evidence = job.join("repair-evidence.json");
        private(
            &evidence,
            &RepairEvidence {
                version: 1,
                kind: "herder-project-release-ts-repair-v1".into(),
                request_key: "repair-fixture-one".into(),
                job_id: "rollout-fixture".into(),
                job_dir: job,
                state: pin(&state),
                occupancy: pin(&occupancy),
                guard_intent: pin(&original_intent),
                binding_sha256: hex(&Sha256::digest(&binding)),
                sealed_bridge: pin(&executable),
                config_sha256: pin(&config).sha256,
                ledger_sha256: pin(&ledger).sha256,
                process_config_sha256: pin(&process).sha256,
                coordinator,
                validated_at_unix_ms: now_ms().unwrap(),
                repair_plan: pin(&plan),
            },
        );
        let request =
            json!({"version":1,"action":"repair_ts","proof":proof,"evidence":pin(&evidence)});
        Self {
            root,
            config,
            evidence,
            plan,
            request,
            authority,
            resource,
            binding,
            intent,
        }
    }
    fn request(&self) -> ReconcileRequest {
        serde_json::from_value(self.request.clone()).unwrap()
    }
    fn refresh(&mut self) {
        self.request["evidence"] = json!(pin(&self.evidence));
    }
    fn assert_binding(&self) {
        assert_eq!(
            fs::read(
                self.authority
                    .root
                    .join("resources")
                    .join(&self.resource.0)
                    .join("execution-binding.json")
            )
            .unwrap(),
            self.binding
        );
    }
    fn expire(&self) {
        let path = self
            .authority
            .root
            .join("resources")
            .join(&self.resource.0)
            .join("owner.json");
        let mut owner: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        owner["claim"]["expires_at"] = json!("unix-seconds:1");
        private(&path, &owner);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// The operator identity is an injected observation, like the runtime observation
// and restart executor. Pin a real, small fixture file rather than hashing the
// entire debug test executable inside the production evidence-freshness window.
fn repair_fixture(
    config_path: &Path,
    request: ReconcileRequest,
    observe: impl Fn(&Value) -> Result<()>,
    execute: impl FnOnce() -> Result<SystemctlResult>,
) -> Result<Value> {
    let operator_path = config_path.parent().unwrap().join("sealed-bridge");
    super::repair_with(
        config_path,
        request,
        observe,
        || Ok(pin(&operator_path)),
        execute,
    )
}

fn isolated_test() -> bool {
    // Other test threads can fork while this test holds a lock, extending its lifetime.
    const CHILD: &str = "HERDER_HELD_REPAIR_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let test = std::thread::current().name().unwrap().to_owned();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success(), "isolated test failed: {status}");
    true
}

include!("tests/journal_and_replay.rs");
include!("tests/authorization.rs");
include!("tests/restart_failures.rs");
