use super::*;
use sha2::{Digest, Sha256};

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
        let draft = self.drafts.get(&key).map_err(stored_error)?;
        let a = draft
            .chatgpt_attempt
            .as_ref()
            .filter(|a| p["input"] == a.input)
            .ok_or(RpcError::Identity)?;
        let ticket = a.ticket.as_deref().ok_or(RpcError::Identity)?;
        let (route, message) = match draft.state {
            DraftState::Admitted if !p["confirm"].is_null() => (
                draft.remote_id.ok_or(RpcError::Identity)?,
                draft.first_message.ok_or(RpcError::Identity)?,
            ),
            DraftState::Uncertain => {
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
        if p["confirm"] != digest {
            if draft.state == DraftState::Admitted {
                return Err(RpcError::Identity);
            }
            self.drafts
                .require_approval(&key, ticket, &digest)
                .map_err(stored_error)?;
            return Ok(json!({"route":route,"text":a.text,"digest":digest}));
        }
        self.drafts
            .bind_checked(&key, &route, &message, &a.target, Some(&digest))
            .map_err(stored_error)?;
        Ok(json!({"bound":true,"route":route,"message":message}))
    }
}
