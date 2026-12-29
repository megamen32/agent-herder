//! Gateway reads that need neither a local Hermes process nor a durable send
//! claim. Windows currently supports only this exact subset. The same request
//! planner is exercised through an injected synthetic transport in tests.
use super::{Params, Reply, ERR, admission, session, json, Value};
use std::future::Future;

pub(super) fn advertised() -> Vec<&'static str> {
    vec![
        "init", "listModels", "getSession", "findNamedSessions",
        "getMessageAdmission", "getCoordinationMessageAdmission",
    ]
}

enum Read<'a> {
    Session(&'a str),
    Find { name: &'a str, cwd: &'a str },
    Receipt { id: &'a str, input: &'a str },
}

fn nonempty(value: Option<&str>) -> Result<&str, super::Fault> {
    value.filter(|v| !v.trim().is_empty()).ok_or(ERR)
}
fn session_id(p: &Params) -> Result<&str, super::Fault> {
    let id = nonempty(p.id.as_deref())?;
    if id.strip_prefix("agent:").is_some_and(|tail| !tail.trim().is_empty()) {
        Ok(id)
    } else {
        Err(ERR)
    }
}
fn plan<'a>(method: &str, p: &'a Params) -> Result<Read<'a>, super::Fault> {
    match method {
        "getSession" => Ok(Read::Session(session_id(p)?)),
        "findNamedSessions" => Ok(Read::Find {
            name: nonempty(p.name.as_deref())?, cwd: nonempty(p.cwd.as_deref())?,
        }),
        "getMessageAdmission" | "getCoordinationMessageAdmission" => Ok(Read::Receipt {
            id: session_id(p)?, input: nonempty(p.input_id.as_deref())?,
        }),
        // Reject before any provider I/O: nothing can widen the read plan.
        _ => Err(ERR),
    }
}

/// Exactly one existing gateway read per permitted method. No CLI fallback,
/// session creation, send/steer, model mutation, filesystem claim or process
/// control, including when a gateway read fails or returns malformed data.
pub(super) async fn call<F, Fut>(method: &str, p: &Params, host: &str, post: F) -> Reply
where F: FnOnce(Value) -> Fut, Fut: Future<Output = Reply> {
    match plan(method, p)? {
        Read::Session(id) => session(post(json!({"op":"session","session_key":id})).await?, id, host),
        Read::Find { name, cwd } => {
            let data = post(json!({"op":"find","name":name,"cwd":cwd})).await?;
            if data["ok"] != true { return Err(ERR); }
            if data.get("session").is_some_and(Value::is_null) { return Ok(json!([])); }
            let row = session(data, "", host)?;
            if row["title"] != name || row["cwd"] != cwd { return Err(ERR); }
            Ok(json!([row]))
        }
        Read::Receipt { id, input } => {
            let data = post(json!({"op":"receipt","session_key":id,"input_id":input}))
                .await.unwrap_or_default();
            // Even a negative admission must explicitly bind to this exact
            // input and session. A bare not_found is not proof of absence.
            let state = if data["sessionKey"] == id && data["inputId"] == input {
                admission(id, input, &data)
            } else {
                "unknown"
            };
            Ok(json!({"state":state}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, future::{Ready, ready}};

    fn p(value: Value) -> Params { serde_json::from_value(value).unwrap() }
    fn row(id: &str, title: &str, cwd: &str) -> Value {
        json!({"ok":true,"session":{"id":id,"harness":"hermes","title":title,"cwd":cwd,
            "model":null,"status":"idle","lastActivity":"","needsPermission":false,
            "meta":{"nativeSessionId":"native","taskBinding":{"generation":"1"}}}})
    }

    #[tokio::test]
    async fn exact_gateway_reads_and_no_subprocess_fallback() {
        let captured = RefCell::new(Vec::new());
        let params = p(json!({"id":"agent:a"}));
        let result = call("getSession", &params, "local", |body| {
            captured.borrow_mut().push(body);
            ready(Ok(row("agent:a","test","C:/workspace")))
        }).await.unwrap();
        assert_eq!(result["id"], "agent:a");
        assert_eq!(result["hostId"], "local");
        assert_eq!(captured.borrow().as_slice(), [json!({"op":"session","session_key":"agent:a"})]);
        assert!(call("getSession", &params, "local", |_| ready(Ok(row("agent:b","test","C:/workspace"))))
            .await.is_err());
        assert!(call("getSession", &params, "local", |_| ready(Err(ERR))).await.is_err());
        assert_eq!(call("getSession", &params, "local", |_| ready(Ok(json!({"ok":true,"session":null}))))
            .await.unwrap(), Value::Null);
    }

    #[tokio::test]
    async fn find_and_receipts_keep_exact_requested_identity() {
        let find = p(json!({"name":"test","cwd":"C:/workspace"}));
        let result = call("findNamedSessions", &find, "local", |body| {
            assert_eq!(body, json!({"op":"find","name":"test","cwd":"C:/workspace"}));
            ready(Ok(row("agent:a","test","C:/workspace")))
        }).await.unwrap();
        assert_eq!(result[0]["id"], "agent:a");
        assert!(call("findNamedSessions", &find, "local", |_| ready(Ok(row("agent:a","other","C:/workspace"))))
            .await.is_err());
        assert!(call("findNamedSessions", &find, "local", |_| ready(Ok(json!({"ok":true}))))
            .await.is_err());
        let receipt = p(json!({"id":"agent:a","inputId":"input1"}));
        for (data,state) in [
            (json!({"ok":true,"admitted":true,"sessionKey":"agent:a","inputId":"input1"}), "admitted"),
            (json!({"ok":true,"state":"not_found","sessionKey":"agent:a","inputId":"input1"}), "not_found"),
            (json!({"ok":true,"state":"not_found"}), "unknown"),
            (json!({"ok":true,"admitted":true,"sessionKey":"agent:b","inputId":"input1"}), "unknown"),
        ] {
            let reply = call("getCoordinationMessageAdmission", &receipt, "local", |body| {
                assert_eq!(body, json!({"op":"receipt","session_key":"agent:a","input_id":"input1"}));
                ready(Ok(data))
            }).await.unwrap();
            assert_eq!(reply["state"], state);
        }
    }

    #[tokio::test]
    async fn mutations_and_missing_identity_cannot_reach_transport() {
        let params = p(json!({"id":"agent:a","inputId":"input1"}));
        for method in ["createSession","sendMessage","sendActiveMessage","changeModel",
            "stopSession","cancelTurn","terminate","recover","respondPermission",
            "setPermissions","detach","listSessions","getRawTranscript","getTranscript",
            "getSessionMessages","resumeSession","forkSession","isReady"]
        {
            assert!(call(method, &params, "local", |_| -> Ready<Reply> {
                panic!("non-read/excluded method reached gateway")
            }).await.is_err(), "{method}");
            assert!(!advertised().contains(&method));
        }
        for (method, invalid) in [("getSession",p(json!({"id":"non-agent"}))),
            ("getMessageAdmission",p(json!({"id":"agent:a"}))),
            ("findNamedSessions",p(json!({"name":"test"})))]
        {
            assert!(call(method, &invalid, "local", |_| -> Ready<Reply> {
                panic!("invalid read identity reached gateway")
            }).await.is_err());
        }
        assert!(super::super::Profile::new("hermes",&advertised()).is_ok());
    }
}
