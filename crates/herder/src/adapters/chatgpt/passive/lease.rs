// A display read borrows the live lease that the same owner already holds on
// its tab (the session writer). The browser refuses a claim from that owner
// without the lease id (TAB_LEASED), and a read must not release a lease it
// does not own, so the release of a borrowed lease is answered locally.
use crate::application::browser_chat_parent::{BrowserMcp, existing_lease_id};
use crate::application::completion::ParentSinkError;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Borrowed {
    pub(crate) tab: u64,
    pub(crate) lease_id: String,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Forward(Value),
    Answer(Value),
}

/// The lease `owner` already holds on `tab`, read from the tab listing. A
/// lease of any other owner is never borrowed.
pub(crate) fn borrow_for(listing: &Value, tab: u64, owner: &str) -> Option<Borrowed> {
    existing_lease_id(listing, tab, owner).map(|lease_id| Borrowed {
        tab,
        lease_id: lease_id.into(),
    })
}

/// Claims on the borrowed tab carry its lease id; a release of that lease is
/// not sent, because the writer still owns it. Every other call passes through.
pub(crate) fn plan(borrowed: &Borrowed, tool: &str, args: Value) -> Step {
    let on_tab = args["tabId"].as_u64() == Some(borrowed.tab);
    match tool {
        "browser_tab_claim" if on_tab && args["leaseId"].is_null() => {
            let mut args = args;
            args["leaseId"] = json!(borrowed.lease_id);
            Step::Forward(args)
        }
        "browser_tab_release"
            if on_tab && args["leaseId"].as_str() == Some(borrowed.lease_id.as_str()) =>
        {
            Step::Answer(json!({"released": false, "borrowed": true}))
        }
        _ => Step::Forward(args),
    }
}

/// Effect edge: applies [`plan`] to each call the page connection makes.
pub(crate) struct Borrowing {
    pub(crate) inner: Arc<dyn BrowserMcp + Send + Sync>,
    pub(crate) borrowed: Borrowed,
}

impl BrowserMcp for Borrowing {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match plan(&self.borrowed, tool, args) {
            Step::Forward(args) => self.inner.call(tool, args),
            Step::Answer(value) => Ok(value),
        }
    }
}

#[test]
fn borrow_takes_only_the_same_owner_live_lease_on_that_tab() {
    let listing = json!({"leases": [
        {"tabId": 3, "owner": "herder-chatgpt", "leaseId": "writer"},
        {"tabId": 4, "owner": "other", "leaseId": "foreign"},
        {"tabId": 5, "owner": "herder-chatgpt", "leaseId": ""},
    ]});
    let cases: [(u64, &str, Option<&str>); 6] = [
        (3, "herder-chatgpt", Some("writer")),
        (4, "herder-chatgpt", None),
        (5, "herder-chatgpt", None),
        (3, "other", None),
        (6, "herder-chatgpt", None),
        (3, "herder-chatgpt-observer", None),
    ];
    for (tab, owner, expected) in cases {
        assert_eq!(
            borrow_for(&listing, tab, owner).map(|b| b.lease_id),
            expected.map(str::to_owned),
            "tab {tab} owner {owner}"
        );
    }
    assert_eq!(borrow_for(&json!({}), 3, "herder-chatgpt"), None);
}

#[test]
fn plan_adds_the_borrowed_lease_to_claims_and_keeps_it_from_release() {
    let borrowed = Borrowed {
        tab: 3,
        lease_id: "writer".into(),
    };
    let claim = |tab: u64, lease: Value| json!({"browserId": "b", "tabId": tab, "leaseId": lease});
    let forwarded = |args: Value| Step::Forward(args);
    let cases: Vec<(&str, Value, Step)> = vec![
        (
            "browser_tab_claim",
            json!({"browserId": "b", "tabId": 3, "owner": "o", "ttlMs": 1}),
            forwarded(
                json!({"browserId": "b", "tabId": 3, "owner": "o", "ttlMs": 1, "leaseId": "writer"}),
            ),
        ),
        (
            "browser_tab_claim",
            claim(3, Value::Null),
            forwarded(claim(3, json!("writer"))),
        ),
        (
            "browser_tab_claim",
            claim(3, json!("writer")),
            forwarded(claim(3, json!("writer"))),
        ),
        (
            "browser_tab_claim",
            claim(4, Value::Null),
            forwarded(claim(4, Value::Null)),
        ),
        (
            "browser_tab_release",
            json!({"browserId": "b", "tabId": 3, "leaseId": "writer"}),
            Step::Answer(json!({"released": false, "borrowed": true})),
        ),
        (
            "browser_tab_release",
            json!({"browserId": "b", "tabId": 3, "leaseId": "other"}),
            forwarded(json!({"browserId": "b", "tabId": 3, "leaseId": "other"})),
        ),
        (
            "browser_tab_release",
            json!({"browserId": "b", "tabId": 4, "leaseId": "writer"}),
            forwarded(json!({"browserId": "b", "tabId": 4, "leaseId": "writer"})),
        ),
        (
            "browser_cdp",
            json!({"browserId": "b", "tabId": 3, "leaseId": "writer", "method": "Page.navigate"}),
            forwarded(
                json!({"browserId": "b", "tabId": 3, "leaseId": "writer", "method": "Page.navigate"}),
            ),
        ),
    ];
    for (tool, args, expected) in cases {
        assert_eq!(
            plan(&borrowed, tool, args.clone()),
            expected,
            "{tool} {args}"
        );
    }
}
