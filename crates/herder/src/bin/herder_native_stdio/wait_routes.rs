use super::*;

// Old client names stay out of discovery. Only canonical reads and CAS writes
// cross the owner boundary, including when a client still has a JSON wait ID.
fn legacy_key(owner: &Value, request_id: &str) -> Option<String> {
    let harness = owner["harness"].as_str()?;
    let session = owner["sessionId"].as_str()?;
    if request_id.trim().is_empty() || request_id.len() > 256 {
        return None;
    }
    let key = json!([harness, session]).to_string();
    let digest = Sha256::digest(json!([key, request_id]).to_string());
    let suffix: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("resume-after:wait_{suffix}"))
}

fn registration(args: &Value, session: String, refs: Vec<String>) -> Option<Value> {
    let request_key = legacy_key(&args["owner"], args["requestId"].as_str()?)?;
    let mut kind = match (args.get("trigger"), refs.is_empty()) {
        (Some(t), true) => {
            let trigger = match t["kind"].as_str()? {
                "delay" => json!({"kind":"delay","delay_ms":t["delayMs"].as_u64()?}),
                "at" => json!({"kind":"at","at":t["at"].as_str()?}),
                _ => return None,
            };
            json!({"kind":"scheduled","trigger":trigger})
        }
        (None, false) => json!({"kind":"sessions","dependencies":refs}),
        _ => return None,
    };
    if args.get("expiresAt").is_some() || args.get("humanRequestId").is_some() {
        kind["binding"] = json!({"expires_at":args["expiresAt"].as_str()?,"human_request_id":args["humanRequestId"]});
    }
    Some(
        json!({"session_ref":session,"request_key":request_key,"wake_message":args["message"].as_str()?,"kind":kind}),
    )
}

fn matching_rule<'a>(rows: &'a Value, id: &str) -> Option<&'a Value> {
    if rows["complete"] != true {
        return None;
    }
    let key = format!("resume-after:{id}");
    let mut matches = rows["rules"].as_array()?.iter().filter(|r| {
        r["rule_ref"]
            .as_str()
            .is_some_and(|s| s.starts_with("wait-rule:"))
            && (r["rule_ref"] == id || r["request_key"] == key)
    });
    let row = matches.next()?;
    matches.next().is_none().then_some(row)
}

impl MultiOwner {
    async fn alias_read(
        &self,
        tool: &'static str,
        args: Value,
        ctx: &RequestContext<RoleServer>,
    ) -> Option<Value> {
        let req = CallToolRequestParams::new(tool).with_arguments(args.as_object()?.clone());
        let CallToolResponse::Complete(result) = self.route_call(req, ctx.clone()).await.ok()?
        else {
            return None;
        };
        if result.is_error == Some(true) {
            return None;
        }
        result.structured_content
    }

    async fn alias_session(&self, a: &Value, ctx: &RequestContext<RoleServer>) -> Option<String> {
        let mut args =
            json!({"harness":a["harness"].as_str()?,"native_session_id":a["sessionId"].as_str()?});
        if let Some(host) = a.get("hostId") {
            args["node_ref"] = json!(host.as_str()?)
        }
        let row = self.alias_read("session_resolve", args, ctx).await?;
        if row["complete"] != true {
            return None;
        }
        Some(row["session_ref"].as_str()?.into())
    }

    pub(super) async fn wait_alias(
        &self,
        mut req: CallToolRequestParams,
        ctx: &RequestContext<RoleServer>,
    ) -> Option<CallToolRequestParams> {
        let args = Value::Object(req.arguments.clone()?);
        if args.get("session_ref").is_some() || args.get("rule_ref").is_some() {
            return Some(req);
        }
        let action = match req.name.as_ref() {
            "resume_after" => args["action"].as_str().unwrap_or("wait"),
            "resume_after_status" => "status",
            "resume_after_cancel" => "cancel",
            _ => return None,
        };
        let out = match action {
            "wait" => {
                let session = self.alias_session(&args["owner"], ctx).await?;
                let mut refs = vec![];
                if let Some(deps) = args.get("dependencies") {
                    if deps.as_array()?.len() > 32 {
                        return None;
                    }
                    for a in deps.as_array()? {
                        refs.push(self.alias_session(a, ctx).await?)
                    }
                    refs.sort();
                }
                registration(&args, session, refs)?
            }
            "status" | "cancel" => {
                let id = args["waitId"].as_str()?;
                let row = if id.starts_with("wait-rule:") {
                    self.alias_read("automation_get", json!({"rule_ref":id}), ctx).await?
                } else {
                    let rows = self.alias_read("automation_list", json!({}), ctx).await?;
                    matching_rule(&rows, id)?.clone()
                };
                if action == "cancel" {
                    if row["session_ref"] != self.alias_session(&args["owner"], ctx).await? {
                        return None;
                    }
                    req.name = "resume_after_cancel".into();
                    json!({"rule_ref":row["rule_ref"],"revision":row["revision"]})
                } else {
                    req.name = "resume_after_status".into();
                    json!({"rule_ref":row["rule_ref"]})
                }
            }
            _ => return None,
        };
        req.arguments = Some(out.as_object()?.clone());
        Some(req)
    }
}
#[cfg(test)]
mod route_argument_tests {
    use super::routed_action_for;

    #[test]
    fn old_inputs_are_scoped_and_unambiguous() {
        use super::*;
        let args = json!({"owner":{"harness":"codex","sessionId":"a"},"requestId":"key","message":"continue","trigger":{"kind":"delay","delayMs":100}});
        let reg = registration(&args, "s".into(), vec![]).unwrap();
        assert_eq!(reg["kind"]["trigger"]["delay_ms"], 100);
        assert!(registration(&args, "s".into(), vec!["other".into()]).is_none());
        let row = json!({"rule_ref":"wait-rule:x","request_key":reg["request_key"]});
        let id = reg["request_key"]
            .as_str()
            .unwrap()
            .strip_prefix("resume-after:")
            .unwrap();
        assert_eq!(id.len(), 37);
        assert!(matching_rule(&json!({"complete":true,"rules":[row]}), id).is_some());
        assert!(matching_rule(&json!({"complete":true,"rules":[row,row]}), id).is_none());
    }

    #[test]
    fn omitted_arguments_route_like_an_empty_object() {
        let empty = serde_json::Map::new();
        for tool in [
            "session_list",
            "discover_instances",
            "discover_model_quotas",
        ] {
            assert_eq!(
                routed_action_for(tool, None),
                routed_action_for(tool, Some(&empty)),
                "{tool}"
            );
        }
    }
}
