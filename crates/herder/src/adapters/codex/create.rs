//! Native create port for one explicitly selected Codex instance.
//!
//! Codex `thread/start` has no request-key or idempotency field. The request
//! key is therefore bound only to this invocation; if its native response is
//! uncertain, this adapter returns `Unknown` and never repeats the operation.

use std::{path::PathBuf, sync::Arc, time::Duration};

use crate::{
    application::target::{NativeCreateControl, NativeCreateOutcome},
    domain::{
        adapter::SubmitError,
        address::{InstanceRef, SessionAddress},
    },
};

use super::{connection::CodexInstance, control::CodexControl};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreateRefusal {
    InvalidRequestKey,
    CanonicalDirectoryRequired,
    InvalidWorkingDirectory,
    InvalidNativeReceipt,
}

impl CreateRefusal {
    fn into_submit_error(self) -> SubmitError {
        match self {
            Self::InvalidRequestKey => SubmitError::DefinitelyNotSent {
                reason: "invalid create request key".into(),
            },
            Self::CanonicalDirectoryRequired => SubmitError::DefinitelyNotSent {
                reason: "canonical target directory required".into(),
            },
            Self::InvalidWorkingDirectory => SubmitError::DefinitelyNotSent {
                reason: "invalid create working directory".into(),
            },
            Self::InvalidNativeReceipt => SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "invalid native create receipt".into(),
            },
        }
    }
}

struct CwdObservation<'a> {
    fallback_cwd: Option<&'a str>,
    override_is_dir: bool,
    canonical_override: Option<&'a std::path::Path>,
}

struct CreatePlan<'a> {
    cwd: &'a str,
    instance: &'a InstanceRef,
}

fn validate_create_request_key(request_key: &str) -> Result<(), CreateRefusal> {
    if request_key.is_empty() || request_key.len() > 4096 {
        Err(CreateRefusal::InvalidRequestKey)
    } else {
        Ok(())
    }
}

fn create_plan<'a>(
    options: &'a crate::application::scoped_stop::CodexCreateOptions,
    observed: CwdObservation<'a>,
    current_instance: &'a InstanceRef,
) -> Result<CreatePlan<'a>, CreateRefusal> {
    let cwd = if let Some(cwd) = options.cwd.as_deref() {
        if !observed.override_is_dir
            || observed.canonical_override != Some(std::path::Path::new(cwd))
        {
            return Err(CreateRefusal::CanonicalDirectoryRequired);
        }
        cwd
    } else {
        observed
            .fallback_cwd
            .ok_or(CreateRefusal::InvalidWorkingDirectory)?
    };
    Ok(CreatePlan {
        cwd,
        instance: current_instance,
    })
}

fn validate_created_address(
    current_instance: &InstanceRef,
    address: &SessionAddress,
) -> Result<(), CreateRefusal> {
    if address.instance != *current_instance
        || address.native_session_id.is_empty()
        || address.native_session_id.len() > 4096
        || address.native_session_id.chars().any(char::is_control)
    {
        Err(CreateRefusal::InvalidNativeReceipt)
    } else {
        Ok(())
    }
}

// SubmitError carries the observed admission phase; contradictory sent/timeout
// flags are unnecessary. Successful addresses have already passed R24 validation.
type CreateResponse = Result<SessionAddress, SubmitError>;

fn classify_create_result(request_key: &str, response: CreateResponse) -> NativeCreateOutcome {
    match response {
        Ok(address) => NativeCreateOutcome::Confirmed {
            request_key: request_key.to_owned(),
            instance: address.instance,
            native_session_id: address.native_session_id,
            parent_ref: None,
        },
        Err(SubmitError::DefinitelyNotSent { reason }) => {
            NativeCreateOutcome::DefinitelyNotSent { reason }
        }
        Err(SubmitError::OutcomeUnknown { .. } | SubmitError::BrowserOutcomeUnknown(_)) => {
            NativeCreateOutcome::Unknown
        }
    }
}

/// Create threads on exactly the Codex process/profile and cwd supplied here.
pub struct CodexCreateControl {
    control: Arc<CodexControl>,
    cwd: PathBuf,
}

impl CodexCreateControl {
    pub fn open(
        process: CodexInstance,
        instance: InstanceRef,
        timeout: Duration,
    ) -> Result<Self, super::control::CodexControlOpenError> {
        let cwd = process.cwd.clone();
        let control = CodexControl::open(process, instance, timeout)?;
        Ok(Self {
            control: Arc::new(control),
            cwd,
        })
    }

    /// Reuse the same instance-bound connection for other native control ports.
    pub fn native_control(&self) -> &CodexControl {
        &self.control
    }

    pub fn share_native_control(&self) -> Arc<CodexControl> {
        self.control.clone()
    }
}

impl CodexCreateControl {
    /// Codex thread/start creates a blank session and has no specification
    /// field. The specification remains bound in the core intent; this port
    /// never guesses that it should become an initial user message.
    fn create_address(&self, request_key: &str) -> Result<SessionAddress, SubmitError> {
        self.create_with_options(request_key, &Default::default())
    }

    fn create_with_options(
        &self,
        request_key: &str,
        options: &crate::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        // Reject the key before observing the filesystem, as the original port did.
        validate_create_request_key(request_key).map_err(CreateRefusal::into_submit_error)?;
        let override_path = options.cwd.as_deref().map(std::path::Path::new);
        let override_is_dir = override_path.is_some_and(std::path::Path::is_dir);
        // Keep canonicalize behind the successful is_dir observation.
        let canonical_override = if override_is_dir {
            override_path.and_then(|path| path.canonicalize().ok())
        } else {
            None
        };
        let plan = create_plan(
            options,
            CwdObservation {
                fallback_cwd: self.cwd.to_str(),
                override_is_dir,
                canonical_override: canonical_override.as_deref(),
            },
            self.control.instance(),
        )
        .map_err(CreateRefusal::into_submit_error)?;

        let address = self.control.start_thread_with_options(plan.cwd, options)?;
        validate_created_address(plan.instance, &address)
            .map_err(CreateRefusal::into_submit_error)?;
        Ok(address)
    }
}

impl NativeCreateControl for CodexCreateControl {
    fn instance(&self) -> &InstanceRef {
        self.control.instance()
    }
    async fn create_once(&self, request_key: &str, _specification: &str) -> NativeCreateOutcome {
        classify_create_result(request_key, self.create_address(request_key))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl crate::application::scoped_stop::BoundedFreshRootCreate for CodexCreateControl {
    fn instance(&self) -> &InstanceRef {
        self.control.instance()
    }
    fn create_root_with_options(
        &self,
        key: &str,
        _: &str,
        options: &crate::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        self.create_with_options(key, options)
    }
    fn create_root_bounded(
        &self,
        request_key: &str,
        _specification: &str,
    ) -> Result<SessionAddress, SubmitError> {
        self.create_address(request_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::target::{NativeCreateControl, NativeCreateOutcome},
        domain::address::NodeRef,
    };
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    #[test]
    fn create_result_decision_table() {
        use crate::domain::adapter::BrowserSendDiagnostic;
        use serde_json::json;

        let instance = InstanceRef {
            node: NodeRef("selected-node".into()),
            instance_id: "selected-instance".into(),
        };
        let address = |native_id: &str| SessionAddress {
            instance: instance.clone(),
            native_session_id: native_id.into(),
        };
        let mut cases = vec![
            (
                "confirmed",
                Ok(address("native-thread")),
                json!({
                    "request_key": "create-key", "instance_id": "selected-instance",
                    "node": "selected-node", "native_session_id": "native-thread", "parent_ref": null
                }),
            ),
            (
                "not sent",
                Err(SubmitError::DefinitelyNotSent {
                    reason: "connection never started".into(),
                }),
                json!({"not_sent": "connection never started"}),
            ),
            (
                "timeout after send",
                Err(SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "request timed out".into(),
                }),
                json!("unknown"),
            ),
            (
                "transport after send",
                Err(SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "connection lost".into(),
                }),
                json!("unknown"),
            ),
            (
                "browser uncertainty",
                Err(SubmitError::BrowserOutcomeUnknown(
                    BrowserSendDiagnostic::from_pair("before_click", "script_outcome_unknown")
                        .unwrap(),
                )),
                json!("unknown"),
            ),
        ];
        for (name, candidate) in [
            ("empty native ID", address("")),
            ("control character in ID", address("native\nthread")),
            ("oversized native ID", address(&"x".repeat(4097))),
            (
                "wrong instance",
                SessionAddress {
                    instance: InstanceRef {
                        node: NodeRef("other-node".into()),
                        instance_id: "selected-instance".into(),
                    },
                    native_session_id: "native-thread".into(),
                },
            ),
        ] {
            let response = validate_created_address(&instance, &candidate)
                .map(|()| candidate)
                .map_err(CreateRefusal::into_submit_error);
            cases.push((name, response, json!("unknown")));
        }
        for (name, response, expected) in cases {
            let actual = match classify_create_result("create-key", response) {
                NativeCreateOutcome::Confirmed {
                    request_key,
                    instance,
                    native_session_id,
                    parent_ref,
                } => json!({
                    "request_key": request_key, "instance_id": instance.instance_id,
                    "node": instance.node.0, "native_session_id": native_session_id,
                    "parent_ref": parent_ref
                }),
                NativeCreateOutcome::DefinitelyNotSent { reason } => json!({"not_sent": reason}),
                NativeCreateOutcome::Unknown => json!("unknown"),
            };
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn create_request_key_decision_table() {
        let ascii_max = "a".repeat(4096);
        let ascii_long = "a".repeat(4097);
        let utf8_max = "é".repeat(2048);
        let utf8_long = "é".repeat(2049);
        let cases = [
            ("empty", "", Err(CreateRefusal::InvalidRequestKey)),
            ("one byte", "k", Ok(())),
            ("maximum bytes", ascii_max.as_str(), Ok(())),
            (
                "oversized bytes",
                ascii_long.as_str(),
                Err(CreateRefusal::InvalidRequestKey),
            ),
            ("maximum UTF-8 bytes", utf8_max.as_str(), Ok(())),
            (
                "oversized UTF-8 bytes",
                utf8_long.as_str(),
                Err(CreateRefusal::InvalidRequestKey),
            ),
            ("whitespace is preserved", " ", Ok(())),
            ("no new key alphabet restriction", "\n", Ok(())),
        ];
        for (name, key, expected) in cases {
            assert_eq!(validate_create_request_key(key), expected, "{name}");
        }
    }

    #[test]
    fn create_plan_decision_table() {
        let instance = InstanceRef {
            node: NodeRef("selected-node".into()),
            instance_id: "selected-instance".into(),
        };
        let cases = [
            (
                "fallback",
                None,
                Some("/fallback"),
                false,
                None,
                Ok("/fallback"),
            ),
            (
                "fallback is not canonicalized",
                None,
                Some("/a/../b"),
                false,
                None,
                Ok("/a/../b"),
            ),
            (
                "empty fallback stays for control validation",
                None,
                Some(""),
                false,
                None,
                Ok(""),
            ),
            (
                "non-UTF8 fallback",
                None,
                None,
                false,
                None,
                Err(CreateRefusal::InvalidWorkingDirectory),
            ),
            (
                "canonical override",
                Some("/chosen"),
                Some("/fallback"),
                true,
                Some("/chosen"),
                Ok("/chosen"),
            ),
            (
                "override ignores non-UTF8 fallback",
                Some("/chosen"),
                None,
                true,
                Some("/chosen"),
                Ok("/chosen"),
            ),
            (
                "non-directory",
                Some("/chosen"),
                Some("/fallback"),
                false,
                None,
                Err(CreateRefusal::CanonicalDirectoryRequired),
            ),
            (
                "canonicalize error",
                Some("/chosen"),
                Some("/fallback"),
                true,
                None,
                Err(CreateRefusal::CanonicalDirectoryRequired),
            ),
            (
                "different canonical target",
                Some("/link"),
                Some("/fallback"),
                true,
                Some("/target"),
                Err(CreateRefusal::CanonicalDirectoryRequired),
            ),
            (
                "parent component is not normalized by the plan",
                Some("/a/../chosen"),
                Some("/fallback"),
                true,
                Some("/chosen"),
                Err(CreateRefusal::CanonicalDirectoryRequired),
            ),
            (
                "Path comparison preserves trailing separator",
                Some("/chosen/"),
                None,
                true,
                Some("/chosen"),
                Ok("/chosen/"),
            ),
        ];
        for (name, cwd, fallback_cwd, override_is_dir, canonical, expected) in cases {
            let options = crate::application::scoped_stop::CodexCreateOptions {
                cwd: cwd.map(str::to_owned),
                ..Default::default()
            };
            let observed = CwdObservation {
                fallback_cwd,
                override_is_dir,
                canonical_override: canonical.map(std::path::Path::new),
            };
            let actual = create_plan(&options, observed, &instance);
            if let Ok(plan) = &actual {
                assert_eq!(plan.instance, &instance, "{name}");
            }
            assert_eq!(actual.map(|plan| plan.cwd), expected, "{name}");
        }
    }

    #[test]
    fn created_address_decision_table() {
        let instance = InstanceRef {
            node: NodeRef("selected-node".into()),
            instance_id: "selected-instance".into(),
        };
        let maximum = "é".repeat(2048);
        let oversized = "a".repeat(4097);
        let oversized_utf8 = "é".repeat(2049);
        let cases = [
            (
                "matching address",
                "selected-node",
                "selected-instance",
                "thread",
                Ok(()),
            ),
            (
                "different node",
                "other-node",
                "selected-instance",
                "thread",
                Err(CreateRefusal::InvalidNativeReceipt),
            ),
            (
                "different instance",
                "selected-node",
                "other-instance",
                "thread",
                Err(CreateRefusal::InvalidNativeReceipt),
            ),
            (
                "empty native ID",
                "selected-node",
                "selected-instance",
                "",
                Err(CreateRefusal::InvalidNativeReceipt),
            ),
            (
                "oversized native ID",
                "selected-node",
                "selected-instance",
                oversized.as_str(),
                Err(CreateRefusal::InvalidNativeReceipt),
            ),
            (
                "control character",
                "selected-node",
                "selected-instance",
                "thread\n",
                Err(CreateRefusal::InvalidNativeReceipt),
            ),
            (
                "maximum UTF-8 bytes",
                "selected-node",
                "selected-instance",
                maximum.as_str(),
                Ok(()),
            ),
            (
                "oversized UTF-8 bytes",
                "selected-node",
                "selected-instance",
                oversized_utf8.as_str(),
                Err(CreateRefusal::InvalidNativeReceipt),
            ),
            (
                "no new trimming rule",
                "selected-node",
                "selected-instance",
                " ",
                Ok(()),
            ),
        ];
        for (name, node, instance_id, native_id, expected) in cases {
            let address = SessionAddress {
                instance: InstanceRef {
                    node: NodeRef(node.into()),
                    instance_id: instance_id.into(),
                },
                native_session_id: native_id.into(),
            };
            assert_eq!(
                validate_created_address(&instance, &address),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn create_refusal_error_decision_table() {
        let cases = [
            (
                CreateRefusal::InvalidRequestKey,
                false,
                "invalid create request key",
            ),
            (
                CreateRefusal::CanonicalDirectoryRequired,
                false,
                "canonical target directory required",
            ),
            (
                CreateRefusal::InvalidWorkingDirectory,
                false,
                "invalid create working directory",
            ),
            (
                CreateRefusal::InvalidNativeReceipt,
                true,
                "invalid native create receipt",
            ),
        ];
        for (refusal, unknown, expected_reason) in cases {
            match refusal.into_submit_error() {
                SubmitError::DefinitelyNotSent { reason } => {
                    assert!(!unknown, "{refusal:?}");
                    assert_eq!(reason, expected_reason);
                }
                SubmitError::OutcomeUnknown { receipt, reason } => {
                    assert!(unknown, "{refusal:?}");
                    assert!(receipt.is_none());
                    assert_eq!(reason, expected_reason);
                }
                other => panic!("unexpected refusal mapping: {other:?}"),
            }
        }
    }

    struct CreateFixture {
        // Field order keeps the directory alive until the process is reaped.
        control: CodexCreateControl,
        root: tempfile::TempDir,
    }

    fn fake_create_control(
        barrier: Option<&super::super::connection::test_fixture::RpcBarrier>,
    ) -> CreateFixture {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cwd = root.path().join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let prelude = barrier
            .map(|barrier| barrier.python_prelude())
            .unwrap_or_default();
        let thread_start = if barrier.is_some() {
            "barrier.sendall((json.dumps(r)+'\\n').encode()); assert barrier.recv(1)==b'R'; sys.exit(0)"
        } else {
            "result={'thread':{'id':'native-thread'}}"
        };
        // Python reads this closed file as data; only the stable interpreter
        // is executed, so concurrent fixture setup cannot produce ETXTBSY.
        fs::write(
            cwd.join("app-server"),
            format!(
                "{prelude}import json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']\n with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')\n if m == 'initialize': result={{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}\n elif m == 'thread/start': {thread_start}\n else: result={{}}\n print(json.dumps({{'id':r['id'],'result':result}}),flush=True)\n"
            ),
        ).unwrap();
        let instance = InstanceRef {
            node: NodeRef("codex-create-test-node".into()),
            instance_id: format!("codex-create-test-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        };
        let control = CodexCreateControl::open(
            CodexInstance {
                instance_id: instance.instance_id.clone(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: home,
                cwd,
                socket_path: None,
            },
            instance,
            Duration::from_secs(2),
        )
        .unwrap();
        CreateFixture { control, root }
    }

    #[tokio::test]
    async fn invalid_key_is_definitely_not_sent_by_both_ports() {
        let fixture = fake_create_control(None);
        let control = &fixture.control;
        assert!(matches!(
            control.create_once("", "specification").await,
            NativeCreateOutcome::DefinitelyNotSent { .. }
        ));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(matches!(
            crate::application::scoped_stop::BoundedFreshRootCreate::create_root_bounded(
                control,
                "",
                "specification"
            ),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(methods.lines().collect::<Vec<_>>(), ["initialize"]);
    }

    #[tokio::test]
    async fn confirms_exact_native_thread_and_request_binding() {
        let fixture = fake_create_control(None);
        let control = &fixture.control;
        let expected_instance = control.instance().clone();
        let outcome = control.create_once("create-key-1", "specification").await;
        assert!(matches!(
            outcome,
            NativeCreateOutcome::Confirmed {
                request_key,
                instance,
                native_session_id,
                parent_ref: None,
            } if request_key == "create-key-1"
                && instance == expected_instance
                && native_session_id == "native-thread"
        ));
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            ["initialize", "thread/start"]
        );
    }

    #[tokio::test]
    async fn disconnect_after_send_is_unknown_and_thread_start_is_not_repeated() {
        let barrier = super::super::connection::test_fixture::RpcBarrier::new();
        let fixture = fake_create_control(Some(&barrier));
        let worker = barrier.accept().release_in_background();
        let outcome = fixture
            .control
            .create_once("create-key-2", "specification")
            .await;
        let observed = worker.finish();
        assert_eq!(observed["method"], "thread/start");
        assert_eq!(observed["id"], 2);
        assert!(matches!(outcome, NativeCreateOutcome::Unknown));
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            ["initialize", "thread/start"]
        );
    }
}
