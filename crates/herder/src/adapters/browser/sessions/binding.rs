use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq)]
enum Plan {
    Observe,
    Replay,
    Ask,
    Bind,
    Conflict,
}

/// A verified candidate already proves the attempt: our own ticket, our click,
/// the exact rendered input and a fresh conversation route. Bind it without a
/// question; ask the owner only when the page could not be observed.
fn plan(state: DraftState, confirm: Option<&str>, digest: Option<&str>) -> Plan {
    use Plan::*;
    match (state, confirm, digest) {
        (DraftState::Uncertain, _, None) => Observe,
        (DraftState::Admitted, Some(_), None) => Replay,
        (DraftState::Uncertain, _, Some("unseen")) => Ask,
        (DraftState::Uncertain, _, Some(_)) => Bind,
        (DraftState::Admitted, Some(answer), Some(actual)) if answer == actual => Bind,
        _ => Conflict,
    }
}

#[test]
fn verified_candidate_binds_without_a_question() {
    use DraftState::*;
    use Plan::*;
    for (state, answer, digest, expected) in [
        (Uncertain, None, None, Observe),
        (Admitted, Some("a"), None, Replay),
        (Uncertain, None, Some("a"), Bind),
        (Uncertain, Some("a"), Some("b"), Bind),
        (Uncertain, Some("a"), Some("a"), Bind),
        (Uncertain, None, Some("unseen"), Ask),
        (Uncertain, Some("unseen"), Some("unseen"), Ask),
        (Admitted, Some("a"), Some("b"), Conflict),
        (Admitted, None, Some("a"), Conflict),
        (Pending, None, None, Conflict),
        (Admitted, Some("a"), Some("a"), Bind),
    ] {
        assert_eq!(
            plan(state, answer, digest),
            expected,
            "{state:?} {answer:?} {digest:?}"
        );
    }
}

impl Sessions {
    pub(in crate::adapters::browser) async fn binding(
        &mut self,
        config: &Config,
        id: &str,
        p: &Value,
    ) -> Result<Value, RpcError> {
        let SessionId::Draft(key) = config.provider.parse_id(id)? else {
            return Err(RpcError::Invalid);
        };
        let draft = self.drafts.approval_draft(&key).map_err(stored_error)?;
        let a = draft
            .chatgpt_attempt
            .as_ref()
            .filter(|a| p["input"] == a.input)
            .ok_or(RpcError::Identity)?;
        let ticket = a.ticket.as_deref().ok_or(RpcError::Identity)?;
        let confirm = p["confirm"].as_str();
        let (route, message) = match plan(draft.state, confirm, None) {
            Plan::Replay => (
                draft.remote_id.ok_or(RpcError::Identity)?,
                draft.first_message.ok_or(RpcError::Identity)?,
            ),
            Plan::Observe => {
                let observed = async {
                    let mut attached = None;
                    let page = if self.anchor.target() == a.target {
                        &mut self.anchor
                    } else if let Some((_, page)) = self
                        .writer
                        .as_mut()
                        .filter(|(_, page)| page.target() == a.target)
                    {
                        page
                    } else {
                        attached.insert(Page::attach(config, &a.target).await?)
                    };
                    let Page::ChatGpt(reader) = page else {
                        return Err(RpcError::Identity);
                    };
                    let result = reader.binding_candidate(ticket, &a.text).await;
                    if let Some(page) = attached {
                        page.release().await;
                    }
                    result.map_err(|_| RpcError::Identity)
                }
                .await;
                match observed {
                    Ok(pair) => pair,
                    Err(_) => {
                        self.drafts
                            .require_approval(&key, ticket, "unseen")
                            .map_err(stored_error)?;
                        return Ok(json!({"digest":"unseen","text":a.text}));
                    }
                }
            }
            _ => return Err(RpcError::Invalid),
        };
        if !valid_route(&route) {
            return Err(RpcError::Invalid);
        }
        let digest: String = Sha256::digest(
            json!([id, a.input, ticket, a.target, route, message, a.text]).to_string(),
        )
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
        // A failed question replacement can leave a different digest on disk.
        // Reconcile it with this observation before applying the scoped answer.
        if draft.state == DraftState::Uncertain {
            self.drafts
                .require_approval(&key, ticket, &digest)
                .map_err(stored_error)?;
        }
        match plan(draft.state, confirm, Some(&digest)) {
            Plan::Bind => (),
            Plan::Ask => {
                return Ok(json!({"route":route,"text":a.text,"digest":digest}));
            }
            _ => return Err(RpcError::Identity),
        }
        self.drafts
            .bind_checked(&key, &route, &message, &a.target, Some(&digest))
            .map_err(stored_error)?;
        Ok(json!({"bound":true,"route":route,"message":message}))
    }
}
