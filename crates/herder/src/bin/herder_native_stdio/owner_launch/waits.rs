use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeWaitRoute {
    ReturnBase,
    TryProcess,
    MergeProcessList,
    MergeProcessStatus,
}

pub(crate) fn native_wait_route(
    request: &catalog::Request,
    base: Option<&rmcp::model::CallToolResult>,
    process_configured: bool,
) -> NativeWaitRoute {
    if !process_configured || base.is_some_and(|result| result.is_error == Some(true)) {
        return NativeWaitRoute::ReturnBase;
    }
    match (request, base.is_some()) {
        (catalog::Request::Automation(catalog::Automation::List { .. }), true) => {
            NativeWaitRoute::MergeProcessList
        }
        (catalog::Request::Automation(catalog::Automation::WaitStatus { .. }), true) => {
            NativeWaitRoute::MergeProcessStatus
        }
        (
            catalog::Request::Automation(
                catalog::Automation::List { .. } | catalog::Automation::WaitStatus { .. },
            ),
            false,
        ) => NativeWaitRoute::ReturnBase,
        (_, false) => NativeWaitRoute::TryProcess,
        (_, true) => NativeWaitRoute::ReturnBase,
    }
}

pub(crate) fn merge_process_rules(
    mut base: rmcp::model::CallToolResult,
    extra: Option<rmcp::model::CallToolResult>,
) -> rmcp::model::CallToolResult {
    use rmcp::model::CallToolResult;
    use serde_json::{Value, json};
    let fail = || {
        CallToolResult::structured_error(json!({
            "code":"process_automation_unavailable","effect":"none",
        }))
    };
    let Some(extra) = extra else { return fail() };
    if extra.is_error == Some(true) {
        return extra;
    }
    let (Some(mut value), Some(extra)) = (base.structured_content.take(), extra.structured_content)
    else {
        return fail();
    };
    let (Some(base_complete), Some(process_complete), Some(add)) = (
        value.get("complete").and_then(Value::as_bool),
        extra.get("complete").and_then(Value::as_bool),
        extra.get("rules").and_then(Value::as_array),
    ) else {
        return fail();
    };
    if add
        .iter()
        .any(|row| row.get("kind").and_then(Value::as_str) != Some("process_completion"))
    {
        return fail();
    }
    let Some(rows) = value.get_mut("rules").and_then(Value::as_array_mut) else {
        return fail();
    };
    rows.extend(add.iter().cloned());
    value["complete"] = json!(base_complete && process_complete);
    value["process_gauges"] = json!(herder::application::process_diagnostics::list_gauges(
        add,
        process_complete
    ));
    CallToolResult::structured(value)
}

pub(crate) fn merge_process_status(
    base: rmcp::model::CallToolResult,
    extra: Option<rmcp::model::CallToolResult>,
) -> rmcp::model::CallToolResult {
    let extra = extra.unwrap_or_else(|| {
        rmcp::model::CallToolResult::structured_error(
            serde_json::json!({"code":"canonical_wait_unavailable","effect":"none"}),
        )
    });
    super::super::owner_opencode::merge_wait_status(base, extra)
}

pub(crate) async fn call_waits_and_process(
    identity: &ConnectionIdentity,
    request: catalog::Request,
    waits: &dyn ApplicationPort,
    process: Option<&dyn ApplicationPort>,
) -> Option<rmcp::model::CallToolResult> {
    let base = waits.call(identity, request.clone()).await;
    match native_wait_route(&request, base.as_ref(), process.is_some()) {
        NativeWaitRoute::ReturnBase => base,
        NativeWaitRoute::TryProcess => process?.call(identity, request).await,
        NativeWaitRoute::MergeProcessList => Some(merge_process_rules(
            base?,
            process?.call(identity, request).await,
        )),
        NativeWaitRoute::MergeProcessStatus => Some(merge_process_status(
            base?,
            process?.call(identity, request).await,
        )),
    }
}
