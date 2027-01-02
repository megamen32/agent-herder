//! Optional explicit titles for already visible exact canonical wait endpoints.
//! No transcript, inventory-wide query, browser tab opening or extra grant.
use super::*;
use std::collections::BTreeSet;

const MAX_LABEL_READS: usize = 16;

pub(super) fn targets(result: &CallToolResult, identity: &ConnectionIdentity,
    policy: &OwnerPolicy, instance: &InstanceRef) -> Vec<(String,SessionAddress)> {
    if result.is_error == Some(true) || instance != &policy.instance
        || !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
        return Vec::new();
    }
    let Some(page) = result.structured_content.as_ref().filter(|v| v["scope"] == "authorized_callback_waits")
        else { return Vec::new() };
    let mut refs = BTreeSet::new();
    for row in page["sessions"].as_array().into_iter().flatten() {
        let Some(target) = row["session_ref"].as_str() else {continue};
        let graph = &row["callback_wait_graph"];
        if graph["scope"] != "authorized_child_instance" {continue}
        for edge in graph["edges"].as_array().into_iter().flatten() {
            if edge["target"] != target {continue}
            let Some(waiter) = edge["waiter"].as_str().filter(|v| *v != target) else {continue};
            refs.extend([target,waiter]);
        }
    }
    for row in page["external_waits"].as_array().into_iter().flatten() {
        if let Some(waiter) = row["waiter"].as_str() {refs.insert(waiter);}
    }
    refs.into_iter().take(MAX_LABEL_READS).filter_map(|reference| {
        let address = authorize(identity,policy,instance,&SessionRef(reference.to_owned())).ok()?;
        (address.instance == *instance).then(|| (reference.to_owned(),address))
    }).collect()
}

/// Exact registered endpoints already authorized by \`targets\`, even when the
/// adapter cannot read a title. The opaque reference keeps the instance exact.
pub(super) fn registered_labels(base: &str, harness: &str, targets: &[(String, SessionAddress)]) -> BTreeMap<String, Value> {
    use herder::session_link::{session_link, SessionRoute};
    targets.iter().filter_map(|(reference, address)| {
        let link = session_link(base, harness, &address.native_session_id, SessionRoute::Reference(reference))?;
        Some((reference.clone(), json!({"link":link})))
    }).collect()
}

pub(super) fn add_metadata(label: &mut Value, metadata: Value) {
    if let (Some(label), Value::Object(metadata)) = (label.as_object_mut(), metadata) {
        label.extend(metadata);
    }
}

/// Only actual title/cwd from the exact metadata response; the adapter must
/// not substitute its preview or first-user-text fallback for title.
pub(super) fn metadata_label(canonical: &str, native: &str, row: &Value) -> Value {
    if row["id"] != native {return Value::Null}
    let mut label = json!({});
    if let Some(title) = row["title"].as_str().and_then(|v| v.lines().next())
        .filter(|v| !v.chars().any(char::is_control)) {
        let explicit = herder::domain::session_title::session_title(Some(title),None,native);
        let fallback = herder::domain::session_title::session_title(None,None,native);
        if explicit != fallback && explicit != canonical {
            label["title"] = json!(explicit.chars().take(120).collect::<String>());
        }
    }
    if let Some(project) = row["cwd"].as_str().and_then(|v| v.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
        .filter(|v| !v.is_empty() && *v != "." && *v != ".." && v.len() <= 160 && !v.chars().any(char::is_control)) {
        label["project"] = json!(project);
    }
    label
}

pub(super) fn attach(mut result: CallToolResult, labels: &BTreeMap<String,Value>) -> CallToolResult {
    if labels.is_empty() || result.is_error == Some(true) {return result}
    let Some(mut page) = result.structured_content.take() else {return result};
    fn merge(row: &mut Value, key: &str, reference: &str, labels: &BTreeMap<String,Value>) {
        let Some(label) = labels.get(reference).and_then(Value::as_object) else {return};
        if label.is_empty() {return}
        if !row[key].is_object() {row[key] = json!({})}
        if let Some(link) = label.get("link") { row[key]["link"] = link.clone(); }
        if label.get("title").is_some() {row[key]["title"] = label["title"].clone()}
        if !row[key]["project"].is_string() && label.get("project").is_some() {row[key]["project"] = label["project"].clone()}
    }
    for row in page["sessions"].as_array_mut().into_iter().flatten() {
        if let Some(reference) = row["session_ref"].as_str().map(str::to_owned) {
            merge(row,"label",&reference,labels);
        }
        for edge in row["callback_wait_graph"]["edges"].as_array_mut().into_iter().flatten() {
            if let Some(reference) = edge["waiter"].as_str().map(str::to_owned) {
                merge(edge,"waiter_label",&reference,labels);
            }
        }
    }
    for edge in page["external_waits"].as_array_mut().into_iter().flatten() {
        if let Some(reference) = edge["waiter"].as_str().map(str::to_owned) {
            merge(edge,"waiter_label",&reference,labels);
        }
    }
    CallToolResult::structured(page)
}

#[test]
fn metadata_targets_recheck_owner_and_instance_even_for_an_already_projected_graph() {
    use herder::auth::identity::{PrincipalId,VerifiedPrincipal};
    let f = super::tests::Fixture::new();
    let own = f.own();
    f.create("bob","foreign",&f.policy.instance,"native-foreign");
    let other = InstanceRef { instance_id:"other-instance".into(), ..f.policy.instance.clone() };
    f.create("alice","other-instance",&other,"native-other");
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {id: PrincipalId("alice".into())}),None);
    let result = CallToolResult::structured(json!({"scope":"authorized_callback_waits","sessions":[
        {"session_ref":"owned","callback_wait_graph":{"scope":"authorized_child_instance","edges":[
            {"target":"owned","waiter":"foreign"},{"target":"owned","waiter":"other-instance"}]}}
    ]}));
    assert_eq!(targets(&result,&identity,&f.policy,&f.policy.instance),vec![("owned".into(),own)]);
    assert!(targets(&result,&identity,&f.policy,&other).is_empty());
}

#[test]
fn attaching_titles_preserves_declared_projects_counts_and_external_waits() {
    let source = json!({"scope":"authorized_callback_waits","complete":false,
        "sessions":[{"session_ref":"child","label":{"project":"declared-child","purpose":"keep"},
          "callback_wait_graph":{"scope":"authorized_child_instance","complete":false,"edges":[
          {"target":"child","waiter":"parent","queued":2,"in_flight":1,"waiter_label":{"project":"declared-parent"}}]}}],
        "external_waits":[{"waiter":"parent","kind":"timer","target_ref":"t","due_unix_ms":123}]});
    let labels = BTreeMap::from([
        ("child".into(),json!({"title":"Child title","project":"native-child"})),
        ("parent".into(),json!({"title":"Parent title","project":"native-parent"}))
    ]);
    let result = attach(CallToolResult::structured(source),&labels).structured_content.unwrap();
    let row = &result["sessions"][0];
    assert_eq!(row["label"],json!({"project":"declared-child","purpose":"keep","title":"Child title"}));
    assert_eq!(row["callback_wait_graph"]["edges"][0],
        json!({"target":"child","waiter":"parent","queued":2,"in_flight":1,
            "waiter_label":{"project":"declared-parent","title":"Parent title"}}));
    assert_eq!(result["external_waits"][0],json!({"waiter":"parent","kind":"timer","target_ref":"t",
        "due_unix_ms":123,"waiter_label":{"project":"native-parent","title":"Parent title"}}));
    assert_eq!(row["callback_wait_graph"]["complete"],false);
    assert_eq!(result["complete"],false);
}

#[test]
fn registered_wait_identity_does_not_depend_on_metadata() {
    let targets = vec![("session:known".into(), SessionAddress {
        instance: InstanceRef { node: herder::domain::address::NodeRef("host".into()), instance_id: "instance".into() },
        native_session_id: "native".into(),
    })];
    let mut labels = registered_labels("https://herder.example", "codex", &targets);
    let known = labels.get_mut("session:known").unwrap();
    add_metadata(known, json!({"title":"Human title"}));
    assert_eq!(*known, json!({
        "title":"Human title",
        "link":{"label":"codex/native","url":"https://herder.example/#/session/session%3Aknown"}
    }));
}
