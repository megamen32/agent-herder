use super::*;

#[test]
fn only_exact_direct_children_in_same_workspace() {
    let root = json!({"id":"ses_root","projectID":"p","location":{"directory":"/a"}});
    let child = json!({"id":"ses_child","parentID":"ses_root","projectID":"p","location":{"directory":"/a"}});
    assert!(related(&root, &child));
    assert_eq!(children(&root, &json!({"data":[child]})).unwrap(), ["ses_child"]);
    assert!(children(&root, &json!([child, child])).is_err());
    for (field, value) in [
        ("parentID", json!("ses_other")),
        ("parentID", Value::Null),
        ("id", json!("ses_root")),
        ("id", json!("../x")),
        ("projectID", json!("q")),
        ("location", json!({"directory":"/b"})),
    ] {
        let mut foreign = child.clone();
        foreign[field] = value;
        assert!(!related(&root, &foreign));
        assert!(children(&root, &json!([child, foreign])).is_err());
    }
}

#[test]
fn scoped_requests_and_decisions() {
    assert!(permission_supported(200).unwrap());
    assert!(!permission_supported(404).unwrap());
    assert!(permission_supported(403).is_err());
    let request = json!({"id":"req_1","sessionID":"ses_a","resources":["a","b"],"action":"bash"});
    let pending = requests(&json!({"data":[request]}), "ses_a").unwrap();
    assert_eq!(pending[0]["command"], "a, b");
    for bad in [
        json!([request, request]),
        json!([request,{"id":"r","sessionID":"ses_b"}]),
        json!([{"id":"r"}]),
        json!({}),
    ] {
        assert!(requests(&bad, "ses_a").is_err());
    }
    for (response, remember, expected) in [
        ("deny", true, "reject"),
        ("allow", true, "always"),
        ("allow", false, "once"),
    ] {
        let p =
            serde_json::from_value(json!({"permissionId":"req_1","response":response,"remember":remember})).unwrap();
        assert!(decision(&p, &[]).is_err());
        assert_eq!(
            decision(&p, &pending).unwrap(),
            ("permission/req_1/reply".into(), json!({"decision":expected}))
        );
    }
}

#[test]
fn permission_modes_require_exact_readback() {
    let before = json!({"id":"ses_a"});
    for (mode, effect, current) in [
        ("plan", "ask", "ask"),
        ("default", "ask", "ask"),
        ("fullAuto", "allow", "fullAuto"),
    ] {
        let body = patch("setPermissions", json!({"mode":mode,"allowedTools":" read, bash "})).unwrap();
        assert_eq!(body["permissions"][2]["effect"], effect);
        let after = json!({"id":"ses_a","permissions":body["permissions"]});
        assert_eq!(confirmed(&before, &body, Some(&after))["ok"], true);
        assert_eq!(confirmed(&before, &body, Some(&before))["nonRetryable"], true);
        let out = state(&after, "host", vec![], "now".into()).unwrap();
        assert_eq!(out["currentMode"], current);
        serde_json::from_value::<wire::HarnessPermissionState>(out).unwrap();
    }
    for bad in [json!({}), json!({"mode":"allow"}), json!({"allowedTools":"*"})] {
        assert!(patch("setPermissions", bad).is_err());
    }
}

#[test]
fn rename_and_idle_require_matching_observations() {
    let before = json!({"id":"ses_a","title":"old","time":{"idle":2,"busy":1}});
    let body = patch("renameSession", json!({"title":" new "})).unwrap();
    let after = json!({"id":"ses_a","title":"new"});
    assert_eq!(exact(&json!({"data":after}), "ses_a").unwrap(), after);
    assert!(exact(&after, "ses_b").is_err());
    assert_eq!(confirmed(&before, &body, Some(&after))["previousTitle"], "old");
    assert_eq!(confirmed(&before, &body, None)["nonRetryable"], true);
    assert!(idle(&before, &json!({}), &[json!([])], None));
    assert!(!idle(&before, &json!({"ses_a":{}}), &[], None));
    assert!(!idle(&before, &json!({}), &[json!([{}])], None));
    assert!(!idle(&before, &json!({}), &[], Some(&after)));
}

#[test]
fn permission_reply_readback_is_complete_and_never_claims_applied_decision() {
    for bad in [
        json!({"data":[],"complete":false}),json!({"data":[],"partial":true}),
        json!({"data":[],"cursor":{"next":"page"}}),json!({"data":[],"cursor":{}}),
        json!({"data":[],"hasMore":true}),json!({"data":[],"nextCursor":"next"}),
        json!([{"id":"foreign","sessionID":"ses_other"}]),
        json!({"sessionID":"ses_other","data":[]}),
        json!({"sessionId":7,"data":[]}),
        json!({"sessionID":"ses_a","sessionId":"ses_other","data":[]}),
    ] {assert!(requests(&bad,"ses_a").is_err(),"{bad}");}
    let empty=requests(&json!({"data":[],"complete":true,"cursor":{"next":null},"sessionID":"ses_a","sessionId":"ses_a"}),"ses_a").unwrap();
    let pending=requests(&json!([{"id":"req_a","sessionID":"ses_a"}]),"ses_a").unwrap();
    for (ack,after,want) in [(true,Some(empty.as_slice()),"request_gone"),
        (true,Some(pending.as_slice()),"unknown"),(true,None,"unknown"),
        (false,Some(empty.as_slice()),"unknown"),(false,None,"unknown")] {
        let receipt=permission_reply_receipt("ses_a","req_a",wire::PermissionResponse::Allow,ack,after);
        assert_eq!(receipt["state"],want);
        assert_eq!(receipt["acknowledged"],ack);
        assert!(receipt.get("applied").is_none());
    }
}
