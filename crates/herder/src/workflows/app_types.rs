use super::*;

pub use crate::application::fleet::relay::{RelayLink, RelayOffReason};

pub struct WorkflowApplication {
    pub(crate) workflows: WorkflowRepository,
    pub(crate) blocks: BlockRepository,
    pub(crate) jobs: Arc<JobRegistry>,
    pub(crate) host: Option<Arc<WorkflowHost>>,
    pub(super) noticeplace_native: Option<Arc<noticeplace_native::Ports>>,
    pub(crate) owns_legacy_jobs: bool,
    pub(crate) inflight: Arc<Mutex<BTreeMap<String, String>>>,
    /// By poll key: when it was polled last and how soon again.
    pub(crate) remote_paces: Arc<Mutex<BTreeMap<String, (u64, RemotePace)>>>,
    pub(crate) aborts: Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>,
    pub(crate) slots: Arc<Mutex<ModelSlots>>,
    #[cfg(test)]
    pub(crate) immediate_test_effect: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    pub(crate) synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    #[cfg(test)]
    pub(crate) immediate_test_write: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    #[cfg(test)]
    pub(crate) immediate_test_before_dispatch: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    #[cfg(test)]
    pub(crate) browser_test_call: Option<Arc<BrowserTestCall>>,
    pub(crate) resource_transport: Option<Arc<dyn WorkflowResourceTransport>>,
    pub(crate) native_exec: Option<Arc<NativeExec>>,
    pub(crate) run_directory: PathBuf,
    /// The owner's state database, which holds the session registry the autopilot role guard reads.
    pub(crate) session_db: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    pub(super) isolated_repair: Option<Arc<coderabbit::OwnerRepair>>,
}

pub(crate) fn normalize_workflow_args(args: Value) -> Value {
    match args {
        Value::String(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .filter(Value::is_object)
            .unwrap_or(Value::String(raw)),
        args => args,
    }
}

pub(crate) fn poll_matches(job: &JobRecord, key: &str, expected: &Value) -> bool {
    if job.state != JobState::Waiting || !questions::pending_matches(job, key, expected) {
        return false;
    }
    let current = &job.result.as_ref().expect("pending poll has result")["dispatch"][key];
    // A page observation names one delivery generation, not every ask using
    // this session. Do not apply a stale native or observational read to it.
    let observed = super::ask_accepted::reconcile::observation_present;
    if observed(expected) || observed(current)
        || expected["revised_brief"].is_string() || current["revised_brief"].is_string()
        || expected["ask_delivery_baseline"].is_object() || current["ask_delivery_baseline"].is_object() {
        return expected["delivery_key"] == current["delivery_key"]
            && expected["observed_delivery"] == current["observed_delivery"]
            && expected["ask_delivery_baseline"] == current["ask_delivery_baseline"];
    }
    true
}

#[test]
fn a_revised_brief_only_accepts_a_poll_from_the_same_delivery() {
    let key = "0:agent.ask";
    let dispatch = |delivery_key: &str| {
        json!({"native_session_id":"n", "session_ref":"s", "delivery_key":delivery_key})
    };
    for (current_revised, expected_revised) in [(true, false), (false, true), (true, true)] {
        let mut current = dispatch("current");
        if current_revised {
            current["revised_brief"] = json!("updated brief");
        }
        let job = JobRecord {
            id: "run".into(),
            kind: "workflow".into(),
            request_key: "request".into(),
            state: JobState::Waiting,
            created_at_ms: 0,
            updated_at_ms: 0,
            owner_session_id: None,
            progress: 0,
            status_message: None,
            metadata: None,
            error: None,
            result: Some(json!({
                "pending":[{"key":key}], "dispatch":{(key):current}, "journal":{}
            })),
        };
        for (delivery_key, matches) in [("current", true), ("old", false)] {
            let mut expected = dispatch(delivery_key);
            if expected_revised {
                expected["revised_brief"] = json!("updated brief");
            }
            assert_eq!(poll_matches(&job, key, &expected), matches, "{expected}");
        }
    }
}

pub(crate) fn child_title(workflow: &str, phase: Option<&str>, prompt: &str) -> String {
    let strip_ids = |text: &str| {
        text.split_whitespace()
            .filter(|word| {
                let word = word.trim_start_matches(|c: char| !c.is_alphanumeric());
                !word.starts_with("job-") && !word.starts_with("run-")
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let tail = phase
        .filter(|phase| !phase.trim().is_empty())
        .map(strip_ids)
        .unwrap_or_else(|| {
            let first = prompt.lines().next().unwrap_or_default();
            if first.contains(": you decide the next step ") && let Some((topic, id)) = super::archive_policy::item(prompt) {
                return strip_ids(&format!("План: {topic}/{id}"));
            }
            strip_ids(first)
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        });
    let tail = if tail.chars().count() > 40 {
        let shortened: String = tail.chars().take(40).collect();
        shortened
            .rsplit_once(' ')
            .map_or(shortened.clone(), |(words, _)| words.to_owned())
    } else {
        tail
    };
    let workflow = strip_ids(workflow);
    let room = 60usize.saturating_sub(tail.chars().count() + 3);
    let head: String = workflow.chars().take(room).collect();
    format!("{} · {}", head.trim_end(), tail.trim()).replace("job-", "")
}

pub(crate) fn workflow_caller_allowed(caller: Option<&str>, owner: Option<&str>) -> bool {
    caller.is_some_and(|principal| owner.is_none_or(|owner| owner == principal))
}

pub(crate) fn workflow_job_access_allowed(
    caller: Option<&str>,
    host_owner: Option<&str>,
    recorded_owner: Option<&str>,
    native_enabled: bool,
    instance_matches: bool,
) -> bool {
    workflow_caller_allowed(caller, host_owner)
        && workflow_caller_allowed(caller, recorded_owner.or(host_owner))
        && (!native_enabled || instance_matches)
}

pub struct WorkflowHost {
    pub identity: ConnectionIdentity,
    pub create: Arc<dyn ApplicationPort>,
    pub create_resolver: Option<Arc<dyn WorkflowCreateResolver>>,
    pub deliver: Arc<dyn ApplicationPort>,
    /// The GPTAdmin relay link: on, or off with the reason the step reports.
    pub mcp: RelayLink,
    pub callback: Option<Arc<dyn WorkflowCallback>>,
    pub reader: Arc<dyn WorkflowCompletionReader>,
    pub instance_ref: String,
    pub cwd: String,
    /// The owner application the sandbox reads herder through; set by `attach_reads`.
    pub reads: OnceLock<Arc<dyn ApplicationPort>>,
}
