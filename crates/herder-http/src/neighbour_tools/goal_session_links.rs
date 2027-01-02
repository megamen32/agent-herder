//! Resolve only through the caller's existing session_context grants.
use super::*;
use futures_util::{stream, StreamExt};
use herder::session_link::{context_link, opaque_reference, SessionLink, DEFAULT_PUBLIC_BASE};
use std::collections::{BTreeMap, BTreeSet};

fn references(value: &Value) -> BTreeSet<String> {
    ["tasks", "goals"]
        .into_iter()
        .flat_map(|key| value[key].as_array().into_iter().flatten())
        .filter_map(|task| opaque_reference(task["assigneeSessionRef"].as_str()?))
        .collect()
}

fn apply(value: &mut Value, links: &BTreeMap<String, SessionLink>) {
    for task in value.as_object_mut().into_iter().flat_map(|object| {
        object.iter_mut().filter(|(key, _)| matches!(key.as_str(), "tasks" | "goals"))
    }).flat_map(|(_, rows)| rows.as_array_mut().into_iter().flatten())
      .filter_map(Value::as_object_mut) {
        let Some(reference) = task.remove("assigneeSessionRef") else {
            continue;
        };
        if let Some(link) = reference
            .as_str()
            .and_then(opaque_reference)
            .as_ref()
            .and_then(|ref_| links.get(ref_))
        {
            task.insert("assigneeLink".into(), json!(link));
        }
    }
}

pub(super) async fn enrich(
    owner: &impl ServerHandler,
    ctx: RequestContext<RoleServer>,
    response: CallToolResponse,
) -> CallToolResponse {
    let CallToolResponse::Complete(mut result) = response else {
        return response;
    };
    let Some(value) = result.structured_content.as_mut() else {
        return result.into();
    };
    let refs = references(value);
    if refs.is_empty() || result.is_error == Some(true) {
        return result.into();
    }
    let base =
        std::env::var("AGENT_HERDER_PUBLIC_URL").unwrap_or_else(|_| DEFAULT_PUBLIC_BASE.into());
    let pending = stream::iter(refs.into_iter().map(|reference| {
        let (ctx, base) = (ctx.clone(), &base);
        async move {
            let request = CallToolRequestParams::new("session_context")
                .with_arguments(Map::from_iter([("session_ref".into(), json!(reference))]));
            let CallToolResponse::Complete(answer) = owner.call_tool(request, ctx).await.ok()?
            else {
                return None;
            };
            if answer.is_error == Some(true) {
                return None;
            }
            let link = context_link(base, &reference, &answer.structured_content?)?;
            Some((reference, link))
        }
    }))
    .buffer_unordered(8);
    tokio::pin!(pending);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut links = BTreeMap::new();
    while let Ok(Some(entry)) = tokio::time::timeout_at(deadline, pending.next()).await {
        links.extend(entry);
    }
    let original = value.to_string();
    apply(value, &links);
    let enriched = value.to_string();
    for content in &mut result.content {
        if let rmcp::model::ContentBlock::Text(text) = content
            && text.text == original
        {
            text.text = enriched.clone();
        }
    }
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deduplicates_lookups_and_only_adds_links_that_resolved() {
        let mut list = json!({"tasks":[
            {"assignee":"worker", "assigneeSessionRef":"session:a"},
            {"assignee":"worker", "assigneeSessionRef":"session:a"},
            {"assignee":"other", "assigneeSessionRef":"session:b"},
            {"assignee":"person"},
        ],"goals":[{"assigneeSessionRef":"session:a"}]});
        assert_eq!(
            references(&list),
            BTreeSet::from(["session:a".into(), "session:b".into()])
        );
        let link = SessionLink {
            label: "codex/native".into(),
            url: "/#/session/session%3Aa".into(),
        };
        apply(
            &mut list,
            &BTreeMap::from([("session:a".into(), link.clone())]),
        );
        for index in 0..2 {
            assert_eq!(list["tasks"][index]["assigneeLink"], json!(link));
        }
        assert_eq!(list["tasks"][2], json!({"assignee":"other"}));
        assert_eq!(list["tasks"][3], json!({"assignee":"person"}));
        assert_eq!(list["goals"][0], json!({"assigneeLink":link}));
    assert!(references(&list).is_empty());
    }
}
