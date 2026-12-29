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
    options: &'a crate::application::codex_create_options::CodexCreateOptions,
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
        Err(SubmitError::WithWarning { source, .. }) => {
            classify_create_result(request_key, Err(*source))
        }
        Err(SubmitError::DefinitelyNotSent { reason }) => {
            NativeCreateOutcome::DefinitelyNotSent { reason }
        }
        Err(SubmitError::OutcomeUnknown { .. } | SubmitError::BrowserOutcomeUnknown(_) | SubmitError::TurnFailed { .. }) => {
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

    #[cfg(windows)]
    fn create_with_options(
        &self, request_key: &str,
        _options: &crate::application::codex_create_options::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        validate_create_request_key(request_key).map_err(CreateRefusal::into_submit_error)?;
        Err(SubmitError::DefinitelyNotSent {
            reason: "Windows Codex native creation is not supported before owner transport proof".into(),
        })
    }

    #[cfg(unix)]
    fn create_with_options(
        &self,
        request_key: &str,
        options: &crate::application::codex_create_options::CodexCreateOptions,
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
        options: &crate::application::codex_create_options::CodexCreateOptions,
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
mod tests;
