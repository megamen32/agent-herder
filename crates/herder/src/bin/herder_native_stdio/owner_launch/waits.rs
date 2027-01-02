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

/// Only the actual configured process application receives the original identity.
pub(crate) fn process_wait_map(
    base: rmcp::model::CallToolResult,
    identity: &ConnectionIdentity,
    process: Option<&ProcessAutomationApplication>,
) -> rmcp::model::CallToolResult {
    if !is_wait_map(&base) {return base}
    let extra=process.and_then(|app| app.armed_process_waits(identity).ok());
    merge_process_wait_map(base,extra)
}

fn is_wait_map(base: &rmcp::model::CallToolResult) -> bool {
    base.is_error != Some(true) && base.structured_content.as_ref().is_some_and(|v| v["scope"] == "authorized_callback_waits")
}

fn merge_process_wait_map(mut base: rmcp::model::CallToolResult, extra: Option<serde_json::Value>) -> rmcp::model::CallToolResult {
    use herder::application::scoped_stop::wait_automation::{ExternalWaitProjection,EXTERNAL_WAIT_LIMIT};
    use rmcp::model::CallToolResult;
    use serde_json::{Value,json};
    if !is_wait_map(&base) {return base}
    let Some(mut page) = base.structured_content.take() else {return base};
    let mut waits=ExternalWaitProjection::default();
    let mut labels=std::collections::BTreeMap::<String,Value>::new();
    let mut complete=page["complete"] == true;
    for row in page["sessions"].as_array().into_iter().flatten() {
        if let Some(reference)=row["session_ref"].as_str().filter(|_| row["label"].is_object()) {
            labels.insert(reference.to_owned(),row["label"].clone());
        }
        for edge in row["callback_wait_graph"]["edges"].as_array().into_iter().flatten() {
            if let Some(reference)=edge["waiter"].as_str().filter(|_| edge["waiter_label"].is_object()) {
                labels.insert(reference.to_owned(),edge["waiter_label"].clone());
            }
        }
    }
    if let Some(rows)=page["external_waits"].as_array() {
        complete &= rows.len() <= EXTERNAL_WAIT_LIMIT;
        for row in rows.iter().take(EXTERNAL_WAIT_LIMIT) {
            // The generic owner projection remains timer/workflow only.
            if matches!(row["kind"].as_str(),Some("timer"|"workflow_run")) && waits.insert(row) {
                if let Some(reference)=row["waiter"].as_str().filter(|_| row["waiter_label"].is_object()) {
                    labels.insert(reference.to_owned(),row["waiter_label"].clone());
                }
            } else {complete=false;}
        }
    } else {complete=false;}
    let mut process_complete=false;
    if let Some(extra)=extra.filter(|v| v["scope"]=="authorized_process_waits") {
        if let Some(rows)=extra["external_waits"].as_array() {
            process_complete=extra["complete"]==true && rows.len()<=EXTERNAL_WAIT_LIMIT;
            for row in rows.iter().take(EXTERNAL_WAIT_LIMIT) {
                process_complete &= row["kind"]=="process" && waits.insert(row);
            }
        }
    }
    let mut rows=waits.into_rows();
    for row in &mut rows {
        if let Some(label)=row["waiter"].as_str().and_then(|v| labels.get(v)) {
            row["waiter_label"]=label.clone();
        }
    }
    page["external_waits"]=json!(rows);
    page["process_waits_complete"]=json!(process_complete);
    page["complete"]=json!(complete && process_complete);
    CallToolResult::structured(page)
}

#[test]
fn wait_map_merges_only_configured_process_projection_and_keeps_base_on_failure() {
    use rmcp::model::CallToolResult;
    use serde_json::json;
    let base = || CallToolResult::structured(json!({"scope":"authorized_callback_waits","complete":true,
        "sessions":[],"external_waits":[{"waiter":"owner","kind":"timer","target_ref":"rule",
            "due_unix_ms":123,"waiter_label":{"title":"Known chat"}}]}));
    let unavailable = merge_process_wait_map(base(),None).structured_content.unwrap();
    assert_eq!(unavailable["complete"],false);
    assert_eq!(unavailable["external_waits"].as_array().unwrap().len(),1);
    let extra=json!({"scope":"authorized_process_waits","complete":true,"external_waits":[
        {"waiter":"owner","kind":"process","target_ref":"exec","status":"ended","payload":"private"},
        {"waiter":"owner","kind":"timer","target_ref":"forged","due_unix_ms":12}
    ]});
    let merged=merge_process_wait_map(base(),Some(extra)).structured_content.unwrap();
    assert_eq!(merged["sessions"],json!([]));
    assert_eq!(merged["complete"],false);
    assert_eq!(merged["external_waits"],json!([
        {"waiter":"owner","kind":"process","target_ref":"exec","status":"ended","waiter_label":{"title":"Known chat"}},
        {"waiter":"owner","kind":"timer","target_ref":"rule","due_unix_ms":123,"waiter_label":{"title":"Known chat"}}]));
    assert!(!merged.to_string().contains("private"));
    assert!(!merged.to_string().contains("forged"));
    let other=CallToolResult::structured(json!({"scope":"ordinary_list","complete":true}));
    assert_eq!(merge_process_wait_map(other,None).structured_content.unwrap(),json!({"scope":"ordinary_list","complete":true}));
}
