//! Native execution is not available without a supported supervised process backend.
use super::*;

/// No instance can be constructed on this platform. The application therefore
/// retains None and uses the existing owner authorization and receipt paths.
pub enum NativeExec {}

impl NativeExec {
    pub fn identity(&self) -> &ConnectionIdentity {
        match *self {}
    }
    pub fn instance_ref(&self) -> &str {
        match *self {}
    }
    pub fn policy_generation(&self) -> &str {
        match *self {}
    }
    pub(super) fn authorize_identity(&self) -> Result<(), ExecError> {
        match *self {}
    }
    pub(super) fn verify_principal(&self, _: &str) -> Result<(), ExecError> {
        match *self {}
    }
    pub(super) fn verify_stop_owner(&self, _: &str) -> Result<(), ExecError> {
        match *self {}
    }
    pub(super) fn verify_descriptor(&self, _: &str, _: &str, _: &PreparedExec) -> Result<(), ExecError> {
        match *self {}
    }
    pub fn prepare(&self, _: &str, _: &str, _: &str, _: &Value) -> Result<PreparedExec, ExecError> {
        match *self {}
    }
    pub fn observe_or_start(&self, _: &str, _: &str, _: &PreparedExec) -> Result<ExecProgress, ExecError> {
        match *self {}
    }
    pub fn result(&self, _: &str, _: &str, _: &PreparedExec) -> Result<ExecResult, ExecError> {
        match *self {}
    }
    pub fn status(&self, _: &str, _: &str, _: &PreparedExec) -> Result<Value, ExecError> {
        match *self {}
    }
    pub(super) fn recover_descriptor(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> Result<Option<PreparedExec>, ExecError> {
        match *self {}
    }
    pub(super) fn cancel_accepted(&self, _: &str, _: &str, _: &PreparedExec) -> Result<ExecCancellation, ExecError> {
        match *self {}
    }
    pub fn cancel(&self, _: &str, _: &str, _: &PreparedExec) -> Result<ExecCancellation, ExecError> {
        match *self {}
    }
    pub(super) fn validate_resume_output(&self, _: &PreparedExec) -> Result<(), &'static str> {
        match *self {}
    }
}
