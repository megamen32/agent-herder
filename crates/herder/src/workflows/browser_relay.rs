use super::*;

pub fn browser_mcp_request(tool: &str, args: Value) -> (&'static str, Value) {
    (
        "mcp_call",
        json!({"ref":"bezbrowser","name":tool,"arguments":args}),
    )
}

pub(crate) fn browser_relay_outcome(
    result: Result<Value, crate::application::fleet::relay::RelayCallFailure>,
) -> Result<Value, String> {
    use crate::application::fleet::relay::RelayCallFailure;
    result.map_err(|failure| match failure {
        RelayCallFailure::BeforeAdmission(code) => code.to_owned(),
        RelayCallFailure::OutcomeUnknown(_) => UNCONFIRMED_EXTERNAL_EFFECT.to_owned(),
    })
}

#[cfg(test)]
pub(crate) type BrowserTestCall = dyn Fn(&PendingCall) -> Result<Value, crate::application::fleet::relay::RelayCallFailure>
    + Send + Sync;
