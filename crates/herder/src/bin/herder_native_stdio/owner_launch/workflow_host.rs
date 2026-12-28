use super::*;

pub(crate) struct OwnerNativeReader {
    pub(crate) control: Arc<Control>,
    pub(crate) reopened: Arc<NativeReader>,
}

pub(crate) fn open_workflow_host(
    (database, jobs, legacy_owner): (&std::path::Path, Arc<JobRegistry>, bool),
    identity: ConnectionIdentity,
    (create, deliver): (Arc<dyn ApplicationPort>, Arc<dyn ApplicationPort>),
    create_resolver: Arc<dyn WorkflowCreateResolver>,
    reader: Arc<dyn WorkflowCompletionReader>,
    instance_ref: &str,
    workspace: &std::path::Path,
    native_exec: Option<Arc<herder::workflows::native_exec::NativeExec>>,
) -> std::io::Result<Arc<WorkflowApplication>> {
    let application = WorkflowApplication::open_with_jobs(database, jobs)?
        .with_legacy_jobs(legacy_owner)
        .with_host(WorkflowHost {
            identity,
            create,
            create_resolver: Some(create_resolver),
            deliver,
            mcp: Relay::link(),
            callback: Some(Arc::new(CloudWorkflowCallback)),
            reader,
            instance_ref: instance_ref.to_owned(),
            cwd: workspace.to_string_lossy().into_owned(),
            reads: std::sync::OnceLock::new(),
        });
    Ok(Arc::new(match native_exec {
        Some(native) => application.with_native_exec(native),
        None => application,
    }))
}

pub(crate) fn activate_workflows(application: &Arc<WorkflowApplication>) {
    // Registers the minute autopilot cron only when its flag is on; otherwise nothing is written.
    // A broken settings document is reported here and never stops the owner from starting.
    // Saved copies of the workflow files follow this release; a failure is a line, never a stop.
    for line in application.sync_release_workflows_at_startup() {
        herder::qlog!("{line}");
    }
    for line in application.register_autopilot_discovery_at_startup() {
        herder::qlog!("{line}");
    }
    application.start_tick();
}

pub(crate) struct CodexWorkflowReader {
    pub(crate) messages: Arc<Mutex<CodexReader>>,
    pub(crate) control: Option<Arc<Control>>,
}

impl WorkflowCompletionReader for CodexWorkflowReader {
    fn mutation_finished(&self, native_session_id: &str, request_key: &str) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        let native = control.create.native_control();
        let target = SessionAddress {
            instance: native.instance().clone(),
            native_session_id: native_session_id.to_owned(),
        };
        native.request_finished(&target, &RequestKey(request_key.to_owned()))
    }

    fn completion(
        &self,
        native_session_id: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<herder::workflows::WorkflowCompletion>, String> {
        let observed = self.observe(native_session_id, None, last_message_id);
        match observed.read_error {
            Some(error) => Err(error.summary().into()),
            None => observed.outcome,
        }
    }

    fn observe(
        &self,
        native_session_id: &str,
        turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> herder::workflows::AskObservation {
        use herder::workflows::{AskObservation, codex_ask_observation};

        let Ok(mut reader) = self.messages.try_lock() else {
            return AskObservation::default();
        };
        let result = reader
            .read_workflow_turn(native_session_id, turn_id)
            .map_err(herder::workflows::workflow_read_error);
        match result {
            Ok(thread) => codex_ask_observation(&thread, turn_id, last_message_id),
            Err(error) => AskObservation {
                read_error: Some(error),
                ..AskObservation::default()
            },
        }
    }
}
#[cfg(test)]
mod workflow_reader_tests {
    use super::*;

    #[test]
    fn codex_workflow_read_timeout_is_reported() {
        let home = tempfile::tempdir().unwrap();
        let executable = home.path().join("codex");
        crate::local_owner::test_support::write_executable(&executable, "#!/usr/bin/python3\nimport json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n if r['method'] == 'initialize': print(json.dumps({'id':r['id'],'result':{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}), flush=True)\n else: sys.stdin.read()\n");
        let mut messages = CodexReader::open(
            CodexInstance {
                instance_id: "test".into(),
                executable,
                code_home: home.path().into(),
                cwd: home.path().into(),
                socket_path: None,
            },
            Duration::from_secs(30),
        )
        .unwrap();
        messages.set_test_timeout(Duration::from_millis(300)); let reader = CodexWorkflowReader {
            messages: Arc::new(Mutex::new(messages)),
            control: None,
        };
        assert!(matches!(
            reader.observe("child", Some("turn"), None).read_error,
            Some(WorkflowReadError::Timeout)
        ));
    }
}
