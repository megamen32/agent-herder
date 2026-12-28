use super::*;

fn request(reference: &str, host: &str, harness: &str, instance: &str, native: &str) -> catalog::Request {
    catalog::Request::Session(catalog::Session::PermissionStateForPanel {
        session_ref:reference.into(), instance_ref:instance.into(), host_id:host.into(),
        harness:harness.into(), native_session_id:native.into(),
    })
}

#[test]
fn permission_state_uses_exact_existing_grant_and_never_calls_unsupported_or_foreign_owner() {
    let fixture=Fixture::new();
    let address=fixture.own();
    fixture.create("bob","foreign",&fixture.policy.instance,"native-foreign");
    let calls=Cell::new(0);
    let native=|selected: &SessionAddress| -> Result<Value, &'static str> {
        calls.set(calls.get()+1);
        assert_eq!(selected,&address);
        Ok(json!({"target":{"hostId":"node","harness":"opencode","sessionId":"native-owned"},
            "scope":"session","canSetMode":true,"currentMode":"default","supportedModes":["fullAuto"],
            "pendingRequests":[{"id":"private-id","command":"private-command","canRespond":true}],
            "observedAt":"2026-12-25T00:00:00Z"}))
    };
    let owner=&fixture.policy;
    let exact=request("owned","node","opencode","instance","native-owned");
    for (who,req,supported) in [
        ("bob",exact.clone(),true),
        ("alice",request("foreign","node","opencode","instance","native-foreign"),true),
        ("alice",request("owned","wrong","opencode","instance","native-owned"),true),
        ("alice",request("owned","node","zcode","instance","native-owned"),true),
        ("alice",request("owned","node","opencode","wrong","native-owned"),true),
        ("alice",request("owned","node","opencode","instance","native-foreign"),true),
        ("alice",exact.clone(),false),
    ] {
        let result=permission_state::read(&identity(who),owner,&owner.instance,&req,supported,&native);
        assert_eq!(result.is_error,Some(true),"{who} {req:?}");
    }
    assert_eq!(calls.get(),0);
    let output=payload(permission_state::read(&identity("alice"),owner,&owner.instance,&exact,true,&native));
    assert_eq!(calls.get(),1);
    assert_eq!(output["currentMode"],"default");
    assert_eq!(output["pendingCount"],1);
    assert_eq!(output["canSetMode"],false);
    assert!(!output.to_string().contains("private-"));
    let forged=|_: &SessionAddress| -> Result<Value, &'static str> {
        Ok(json!({"target":{"hostId":"other","harness":"opencode","sessionId":"native-owned"},
            "scope":"session","canSetMode":false,"pendingRequests":[],
            "observedAt":"2026-12-25T00:00:00Z"}))
    };
    assert_eq!(permission_state::read(&identity("alice"),owner,&owner.instance,&exact,true,&forged).is_error,Some(true));
}
