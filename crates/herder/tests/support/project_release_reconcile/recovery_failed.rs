use super::*;

pub(super) struct FailedRecovery {
    pub(super) inner: Recovery,
    pub(super) failure: Value,
    pub(super) effects: Value,
    pub(super) failure_path: PathBuf,
    pub(super) observation_path: PathBuf,
    pub(super) effects_path: PathBuf,
}
impl FailedRecovery {
    pub(super) fn new() -> Self {
        let mut inner = Recovery::new();
        let root = inner.state_path.parent().unwrap().to_path_buf();
        let stamp = inner.evidence["validated_at_unix_ms"].as_u64().unwrap();
        let successor = inner.paired["successor_scheduler_identity"].clone();
        let request = json!({"endpoint":"http://127.0.0.1:18787/api/canonical-runtime-status",
            "challenge":"f".repeat(64),"probe":{"harness":"zcode","native_session_id":"fixture-session"}});
        let plan_path = root.join("reconciliation-plan.json");
        write_private(
            &plan_path,
            &json!({"version":1,
            "kind":"herder-canonical-rollout-reconciliation-plan-v1",
            "job_id":"rollout-fixture","challenge":request["challenge"],
            "successor_scheduler_identity":successor}),
        );
        let failed_plan = root.join("failed-plan.json");
        write_private(&failed_plan, &json!({"version":1,"outcome":"failed"}));
        let request_path = root.join("http-request.json");
        write_private(
            &request_path,
            &json!({"version":1,"kind":"herder-reconciliation-http-request",
            "plan":pin(&plan_path),"request":request,"before":successor,
            "created_at_unix_ms":stamp,"provider_operation_id":null}),
        );
        let body_path = root.join("http-body.json");
        write_private(
            &body_path,
            &json!({"error":"canonical_runtime_unavailable"}),
        );
        let provider = root.join("http-provider.json");
        write_private(
            &provider,
            &json!({"status":"completed","fixture":"raw-provider"}),
        );
        let observation_path = root.join("http-observation.json");
        let observation = json!({"version":1,"kind":"herder-canonical-http-observation",
            "request":request,"request_receipt":pin(&request_path),
            "reconciliation_plan":pin(&plan_path),"before":successor,"after":successor,
            "body":pin(&body_path),"http_body_sha256":digest(&body_path),
            "http_status":503,"http_body_complete":true,
            "response":{"error":"canonical_runtime_unavailable"},
            "started_at_unix_ms":stamp,"observed_at_unix_ms":stamp});
        write_private(&observation_path, &observation);
        let mut failure = observation.clone();
        failure["kind"] = json!("herder-canonical-runtime-failure-v1");
        failure["outcome"] = json!("failed");
        failure["operational_readiness"] = json!(false);
        failure["job_id"] = json!("rollout-fixture");
        failure["authenticated_request"] = json!(true);
        failure["provider_operation_id"] = json!("http-fixture-operation");
        failure["provider_result"] = pin(&provider);
        failure["observation"] = pin(&observation_path);
        let failure_path = root.join("http-failure.json");
        write_private(&failure_path, &failure);
        let install_plan = root.join("install-plan.json");
        let install_recipe = root.join("install-recipe.json");
        let install_receipt = root.join("install-receipt.json");
        let install_driver = root.join("install-driver.json");
        let driver_source = root.join("install-driver.py");
        let install_intent = root.join("install-intent.json");
        let start_intent = root.join("start-intent.json");
        for path in [
            &install_plan,
            &install_recipe,
            &driver_source,
            &install_intent,
            &start_intent,
        ] {
            write_private(path, &json!({"fixture":"pinned-install-provenance"}));
        }
        let old = &inner.state["scheduler_identity"];
        write_private(
            &install_receipt,
            &json!({"version":1,"kind":"canonical-ts-installed",
            "state":"started_pending_paired_readiness","source_commit":old["runtime"]["source_commit"],
            "pid":old["process"]["pid"],"start_ticks":old["process"]["start_ticks"],
            "entry":old["process"]["entry"],"node_binary":old["process"]["node_binary"],
            "plan_sha256":digest(&install_plan)}),
        );
        write_private(
            &install_driver,
            &json!({"returncode":0,"stdout":json!({
            "status":"installed_listener_ready","source_commit":old["runtime"]["source_commit"],
            "pid":old["process"]["pid"],"start_ticks":old["process"]["start_ticks"]}).to_string()}),
        );
        let restart_binding = root.join("restart-binding.json");
        let restart_provider = root.join("restart-provider.json");
        let coordinator_provider = root.join("coordinator-provider.json");
        for path in [&restart_binding, &restart_provider, &coordinator_provider] {
            write_private(path, &json!({"fixture":"terminal-original-provider"}));
        }
        let coordinator_driver = root.join("coordinator-driver.json");
        write_private(
            &coordinator_driver,
            &json!({"phase":"unknown","returncode":1,
            "state":inner.state_path,"state_sha256":digest(&inner.state_path)}),
        );
        let effects = json!({"version":1,"kind":"herder-controlled-rollout-effects-terminal-v1",
            "job_id":"rollout-fixture","complete":true,
            "original_state_snapshot":inner.paired["original_state_snapshot"],
            "install":{"receipt":pin(&install_receipt),"plan":pin(&install_plan),
                "recipe":pin(&install_recipe),"driver":pin(&install_driver),
                "driver_source":pin(&driver_source),"intent":pin(&install_intent),
                "start_intent":pin(&start_intent)},
            "native_restart":{"binding":pin(&restart_binding),"provider_result":pin(&restart_provider)},
            "coordinator":{"provider_result":pin(&coordinator_provider),
                "driver":pin(&coordinator_driver),"provider_operation_id":"coordinator-fixture-operation"},
            "repair":null});
        let effects_path = root.join("effect-completion.json");
        write_private(&effects_path, &effects);
        inner.request["action"] = json!("reconcile_failed");
        inner.evidence["outcome"] = json!("failed");
        inner.paired["kind"] = json!("herder-paired-rollout-failed-reconciliation-v1");
        inner.paired["outcome"] = json!("failed");
        inner.paired["operational_readiness"] = json!(false);
        inner
            .paired
            .as_object_mut()
            .unwrap()
            .remove("scheduler_consumer");
        inner.paired["scheduler_failure"] = pin(&failure_path);
        inner.paired["effect_completion"] = pin(&effects_path);
        inner.paired["plan"] = pin(&plan_path);
        inner.paired["failed_plan"] = pin(&failed_plan);
        inner.save_paired();
        Self {
            inner,
            failure,
            effects,
            failure_path,
            observation_path,
            effects_path,
        }
    }
    pub(super) fn save_failure(&mut self) {
        let mut observation: Value =
            serde_json::from_slice(&fs::read(&self.observation_path).unwrap()).unwrap();
        for key in [
            "request",
            "before",
            "after",
            "body",
            "response",
            "http_status",
            "http_body_complete",
            "http_body_sha256",
            "started_at_unix_ms",
            "observed_at_unix_ms",
            "request_receipt",
            "reconciliation_plan",
        ] {
            observation[key] = self.failure[key].clone();
        }
        write_private(&self.observation_path, &observation);
        self.failure["observation"] = pin(&self.observation_path);
        write_private(&self.failure_path, &self.failure);
        self.inner.paired["scheduler_failure"] = pin(&self.failure_path);
        self.inner.save_paired();
    }
    pub(super) fn save_effects(&mut self) {
        write_private(&self.effects_path, &self.effects);
        self.inner.paired["effect_completion"] = pin(&self.effects_path);
        self.inner.save_paired();
    }
    pub(super) fn repair_paths(&self) -> (PathBuf, PathBuf) {
        let intent: Value =
            serde_json::from_slice(&fs::read(&self.inner.intent_path).unwrap()).unwrap();
        let directory = self.inner.intent_path.parent().unwrap();
        let guard = intent["guard_id"].as_str().unwrap();
        (
            directory.join(format!("{guard}.ts-repair.intent.json")),
            directory.join(format!("{guard}.ts-repair.receipt.json")),
        )
    }
    pub(super) fn add_terminal_repair(&mut self) {
        let root = self.inner.state_path.parent().unwrap();
        let (intent_path, receipt_path) = self.repair_paths();
        let guard: Value =
            serde_json::from_slice(&fs::read(&self.inner.intent_path).unwrap()).unwrap();
        let repair_plan = root.join("repair-plan.json");
        write_private(&repair_plan, &json!({"fixture":"immutable-repair-plan"}));
        let evidence_path = root.join("repair-evidence.json");
        write_private(
            &evidence_path,
            &json!({"version":1,"kind":"herder-project-release-ts-repair-v1",
            "job_id":"rollout-fixture","guard_intent":self.inner.evidence["guard_intent"],
            "binding_sha256":self.inner.evidence["binding_sha256"],"state":pin(&self.inner.state_path),
            "repair_plan":pin(&repair_plan)}),
        );
        let started = instant_ms();
        let intent = json!({"version":1,"kind":"herder-project-release-ts-repair-intent-v1",
            "repair_id":format!("{}:ts-repair",guard["guard_id"].as_str().unwrap()),
            "request_key":"one-repair-fixture","job_id":"rollout-fixture","guard":guard,
            "evidence":pin(&evidence_path),"repair_plan":pin(&repair_plan),
            "operator":pin(&self.inner.f.executable),"old_process":self.inner.evidence["coordinator"],
            "started_at_unix_ms":started});
        write_private(&intent_path, &intent);
        let receipt = json!({"version":1,"kind":"herder-project-release-ts-repair-receipt-v1",
            "repair_id":intent["repair_id"],"request_key":intent["request_key"],
            "job_id":"rollout-fixture","evidence":intent["evidence"],"intent":pin(&intent_path),
            "operator":intent["operator"],"old_process":intent["old_process"],
            "started_at_unix_ms":started,"finished_at_unix_ms":started,
            "systemctl":{"spawned":true,"exit_code":0,"signal":null,"timed_out":false,
                "stdout_sha256":"a".repeat(64),"stderr_sha256":"b".repeat(64),
                "stdout_bytes":0,"stderr_bytes":0,"error_code":null}});
        write_private(&receipt_path, &receipt);
        let observation_path = root.join("repair-observation.json");
        write_private(
            &observation_path,
            &json!({"version":1,
            "kind":"herder-canonical-ts-repair-observation-v1","job_id":"rollout-fixture",
            "original_outcome":"unknown","binding_resolved":false,"requires_reconciliation":true,
            "operational_readiness":false,"native_receipt":pin(&receipt_path),
            "original_state":self.inner.paired["original_state_snapshot"]}),
        );
        self.effects["repair"] = json!({"intent":pin(&intent_path),
            "receipt":pin(&receipt_path),"observation":pin(&observation_path)});
        self.save_effects();
    }
    pub(super) fn change_repair_receipt(&mut self, pointer: &str, value: Value) {
        let (_, receipt_path) = self.repair_paths();
        let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        *receipt.pointer_mut(pointer).unwrap() = value;
        write_private(&receipt_path, &receipt);
        self.effects["repair"]["receipt"] = pin(&receipt_path);
        let observation_path = PathBuf::from(
            self.effects["repair"]["observation"]["path"]
                .as_str()
                .unwrap(),
        );
        let mut observation: Value =
            serde_json::from_slice(&fs::read(&observation_path).unwrap()).unwrap();
        observation["native_receipt"] = pin(&receipt_path);
        write_private(&observation_path, &observation);
        self.effects["repair"]["observation"] = pin(&observation_path);
        self.save_effects();
    }
}
