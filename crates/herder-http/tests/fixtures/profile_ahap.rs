//! Synthetic adapter for the protected-profile-to-owner-page acceptance test.
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

struct Chat {
    session: Value,
    messages: Vec<Value>,
    pending: bool,
}

impl Chat {
    fn answer(&mut self, request: &Value, harness: &str, host: &str) -> Value {
        let p = &request["params"];
        let method = request["method"].as_str().unwrap();
        let same_target = self.session.is_object() && p["id"] == self.session["id"];
        match method {
            "initialize" => {
                assert_eq!(p["harness"], harness);
                json!({"harness":harness,"capabilities":{
                    "methods":["init","listSessions","getSession","getSessionMessages","createSession",
                        "sendMessage","cancelTurn","getPermissionState","respondPermission"],
                    "deliveryModes":["queue"],"cancelByInput":true,
                    "permissionReplyReadbackV1":true,"permissionReplyDetailV1":true
                }})
            }
            "init" => Value::Null,
            "listSessions" if self.session.is_null() => json!([]),
            "listSessions" => json!([self.session]),
            "createSession" => {
                assert!(self.session.is_null(), "duplicate native create");
                self.session = json!({"id":"native-fixture","harness":harness,"status":"idle",
                    "title":p["options"]["name"],"cwd":p["options"]["cwd"],
                    "meta":{"nativeStateObserved":true,"lastActivity":"2026-12-25T00:00:00Z"},
                    "lastActivity":"2026-12-25T00:00:00Z"});
                self.session.clone()
            }
            "getSession" if same_target => self.session.clone(),
            "getSessionMessages" if same_target => json!(self.messages),
            "sendMessage" if same_target => {
                assert!(self.messages.is_empty(), "duplicate native send");
                self.session["status"] = json!("running");
                self.pending = true;
                self.messages.push(
                    json!({"id":"native-input","role":"user","text":p["options"]["message"]}),
                );
                json!({"admitted":true,"nativeInputMessageId":"native-input","sessionId":p["id"],
                    "harness":harness,"inputId":p["options"]["inputId"]})
            }
            "getPermissionState" if same_target => {
                let pending = self.pending.then(|| {
                    json!({"id":"allow-fixture","canRespond":true,
                    "toolName":"Fixture tool","command":"echo fixture"})
                });
                json!({"target":{"hostId":host,"harness":harness,"sessionId":p["id"]},
                    "scope":"session","canSetMode":false,"pendingRequests":pending.into_iter().collect::<Vec<_>>(),
                    "observedAt":"2026-12-25T00:00:00Z"})
            }
            "respondPermission" if same_target => {
                assert!(self.pending, "duplicate native reply");
                assert_eq!(p["permissionId"], "allow-fixture");
                assert_eq!(p["remember"], false);
                assert_eq!(
                    p["expectedDetail"],
                    json!({"toolName":"Fixture tool","command":"echo fixture"})
                );
                self.pending = false;
                json!({"ok":true,"sessionId":p["id"],"permissionReplyReceipt":{
                    "receiptType":"permission-reply-readback-v1","sessionId":p["id"],"permissionId":p["permissionId"],
                    "response":p["response"],"acknowledged":true,"state":"request_gone"
                }})
            }
            "cancelTurn" if same_target => {
                assert_eq!(self.session["status"], "running");
                assert_eq!(p["inputMessageId"], "native-input");
                self.session["status"] = json!("stopped");
                json!({"sessionId":p["id"],"inputMessageId":p["inputMessageId"],"cancelled":true})
            }
            _ => panic!("unexpected adapter request: {request}"),
        }
    }
}

pub(super) fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let harness = std::env::var("AHAP_HARNESS")?;
    let host = std::env::args()
        .nth(2)
        .expect("fixture host from profile argv");
    let mut chat = Chat {
        session: Value::Null,
        messages: vec![],
        pending: false,
    };
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line?)?;
        let reply = chat.answer(&request, &harness, &host);
        writeln!(
            output,
            "{}",
            json!({"jsonrpc":"2.0","id":request["id"],"result":reply})
        )?;
        output.flush()?;
    }
    Ok(())
}
