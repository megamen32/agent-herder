use super::*;

impl OAuthService {
    pub(super) async fn register_client(&self, form: RegisterForm) -> Result<Value, Denied> {
        let _operation = self.operation.lock().await;
        // Lenient by RFC 7591 §3.2.1: the server may replace requested metadata
        // and answers with what it registered (public client, code + refresh).
        if form.redirect_uris.is_empty()
            || form.redirect_uris.len() > 8
            || !form
                .redirect_uris
                .iter()
                .all(|uri| allowed_redirect_uri(uri))
            || form.token_endpoint_auth_method.as_deref().is_some_and(|v| {
                !matches!(v, "none" | "client_secret_post" | "client_secret_basic")
            })
            || form.grant_types.as_deref().is_some_and(|v| {
                !v.iter().any(|item| item == "authorization_code")
                    || v.iter()
                        .any(|item| item != "authorization_code" && item != "refresh_token")
            })
            || form
                .response_types
                .as_deref()
                .is_some_and(|v| v != ["code"])
            || form
                .application_type
                .as_deref()
                .is_some_and(|v| v != "web" && v != "native")
        {
            return Err("invalid_client_metadata".into());
        }
        let mut uris = form.redirect_uris.into_iter();
        let redirect_uri = uris.next().unwrap_or_default();
        let extra_redirect_uris: Vec<String> = uris.collect();
        let (lock, mut state) = self.begin_write().await?;
        let client = Client {
            client_id: format!("ahc_{}", random_token()),
            client_name: form
                .client_name
                .unwrap_or_else(|| "ChatGPT custom MCP".into()),
            redirect_uri,
            extra_redirect_uris,
            created_at: now(),
        };
        state.clients.push(client.clone());
        self.save(lock, state).await?;
        Ok(
            json!({"client_id":client.client_id,"client_id_issued_at":client.created_at,"client_name":client.client_name,"redirect_uris":client.redirect_uris(),"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}),
        )
    }
    pub(super) async fn begin(
        &self,
        q: AuthorizeQuery,
        headers: &HeaderMap,
    ) -> Result<String, Denied> {
        let _operation = self.operation.lock().await;
        let invalid = if q.response_type != "code" {
            Some("response_type_unsupported")
        } else if !allowed_redirect_uri(&q.redirect_uri) {
            Some("redirect_invalid")
        } else if q.code_challenge_method != "S256" || q.code_challenge.len() != 43 {
            Some("pkce_invalid")
        } else if !self.resource_matches(q.resource.as_deref()) {
            Some("resource_mismatch")
        } else if q.state.is_empty() {
            Some("state_missing")
        } else {
            None
        };
        if let Some(reason) = invalid {
            return Err(Denied::new("invalid_request", reason));
        }
        let scopes = scopes(q.scope.as_deref())?;
        self.check_owner(headers).await?;
        let (lock, mut state) = self.begin_write().await?;
        match state.clients.iter().find(|c| c.client_id == q.client_id) {
            Some(client) if !client.accepts(&q.redirect_uri) => {
                return Err(Denied::new("invalid_client", "redirect_mismatch"));
            }
            Some(_) => (),
            None => self.check_legacy_registration(&q).await?,
        }
        let transaction = random_token();
        state.transactions.push(Transaction {
            hash: hash(&transaction),
            client_id: q.client_id,
            redirect_uri: q.redirect_uri,
            challenge: q.code_challenge,
            resource: self.resource.clone(),
            scopes,
            state_hash: hash(&q.state),
            expires_at: now() + TRANSACTION_TTL,
        });
        self.save(lock, state).await?;
        Ok(transaction)
    }
    pub(super) async fn check_legacy_registration(&self, q: &AuthorizeQuery) -> Result<(), Denied> {
        use tokio::io::AsyncReadExt;
        let unknown = || Denied::new("invalid_client", "client_unknown");
        let Some(path) = &self.legacy_registry else {
            return Err(unknown());
        };
        let mut file = match tokio::fs::File::open(path).await {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(unknown()),
            Err(_) => return Err("oauth_store_unavailable".into()),
        };
        let meta = file
            .metadata()
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        #[cfg(not(unix))]
        return Err(unknown());
        #[cfg(unix)]
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return Err("oauth_store_invalid".into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let registry: LegacyRegistry =
            serde_json::from_slice(&bytes).map_err(|_| "oauth_store_invalid")?;
        if registry.schema_version != 1 {
            return Err(unknown());
        }
        let mut registrations = registry
            .clients
            .iter()
            .filter(|c| c.client_id == q.client_id)
            .peekable();
        if registrations.peek().is_none() {
            return Err(unknown());
        }
        if registrations.any(|c| c.redirect_uri == q.redirect_uri) {
            Ok(())
        } else {
            Err(Denied::new("invalid_client", "redirect_mismatch"))
        }
    }
    pub(crate) async fn check_owner(&self, headers: &HeaderMap) -> Result<(), Denied> {
        self.verified_owner(headers).await.map(|_| ())
    }
    pub(crate) async fn verified_owner(&self, headers: &HeaderMap) -> Result<String, Denied> {
        let identity = sso_identity(headers).await?;
        let owner = self.owner_subject().await;
        if admits(identity.as_deref(), &owner, None) {
            Ok(owner)
        } else {
            Err(Denied::new("owner_sso_required", "owner_sso_identity_mismatch"))
        }
    }
    /// `reader` is the sign-in that may look at the panel; the caller passes it only for a read.
    pub(crate) async fn check_panel(
        &self,
        headers: &HeaderMap,
        reader: Option<&str>,
    ) -> Result<(), Denied> {
        let identity = sso_identity(headers).await?;
        let owner = self.owner_subject().await;
        if admits(identity.as_deref(), &owner, reader) {
            Ok(())
        } else {
            Err(Denied::new(
                "owner_sso_required",
                "owner_sso_identity_mismatch",
            ))
        }
    }
    pub(super) async fn approve(
        &self,
        form: &HashMap<String, String>,
        headers: &HeaderMap,
    ) -> Result<(String, String), Denied> {
        let _operation = self.operation.lock().await;
        self.check_owner(headers).await?;
        let transaction = form
            .get("transaction")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let client_id = form
            .get("client_id")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let redirect = form
            .get("redirect_uri")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let state_value = form
            .get("state")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let (lock, mut state) = self.begin_write().await?;
        let row = state
            .transactions
            .iter()
            .position(|t| {
                t.hash == hash(transaction)
                    && t.client_id == *client_id
                    && t.redirect_uri == *redirect
                    && t.state_hash == hash(state_value)
                    && t.expires_at > now()
            })
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let tx = state.transactions.remove(row);
        let redirect_uri = tx.redirect_uri.clone();
        let subject = self.owner_subject.lock().await.clone();
        let code = random_token();
        state.codes.push(Code {
            hash: hash(&code),
            client_id: tx.client_id,
            redirect_uri: tx.redirect_uri,
            challenge: tx.challenge,
            resource: tx.resource,
            scopes: tx.scopes,
            subject,
            expires_at: now() + CODE_TTL,
        });
        self.save(lock, state).await?;
        Ok((code, redirect_uri))
    }
    pub(super) async fn exchange(&self, form: TokenForm) -> Result<Value, Denied> {
        let _operation = self.operation.lock().await;
        let (lock, mut state) = self.begin_write().await?;
        let code_value = form
            .code
            .as_deref()
            .ok_or_else(|| Denied::new("invalid_grant", "code_invalid"))?;
        let index = state
            .codes
            .iter()
            .position(|c| c.hash == hash(code_value))
            .ok_or_else(|| Denied::new("invalid_grant", "code_invalid"))?;
        let code = state.codes[index].clone();
        // The wire error stays "invalid_grant"; the reason tells the journal
        // which of the checks refused, without changing the auth decision.
        let reason = if code.client_id != form.client_id {
            Some("client_mismatch")
        } else if form.redirect_uri.as_deref() != Some(&code.redirect_uri) {
            Some("redirect_mismatch")
        } else if !self.resource_matches(form.resource.as_deref()) || code.resource != self.resource
        {
            Some("resource_mismatch")
        } else if !form
            .code_verifier
            .as_deref()
            .is_some_and(|verifier| verify_pkce(verifier, &code.challenge))
        {
            Some("pkce_failed")
        } else if form
            .scope
            .as_deref()
            .is_some_and(|scope| !same_scopes(scope, &code.scopes))
        {
            Some("scope_mismatch")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Denied::new("invalid_grant", reason));
        }
        state.codes.remove(index);
        let grant = Grant {
            id: Uuid::new_v4().to_string(),
            client_id: code.client_id,
            subject: code.subject,
            issuer: self.issuer.clone(),
            audience: code.resource,
            scopes: code.scopes,
            revoked: false,
        };
        let access = random_token();
        let refresh = random_token();
        let now = now();
        state.grants.push(grant.clone());
        state.access.push(Token {
            hash: hash(&access),
            grant_id: grant.id.clone(),
            expires_at: now + ACCESS_TTL,
            revoked: false,
        });
        state.refresh.push(Refresh {
            hash: hash(&refresh),
            grant_id: grant.id,
            expires_at: now + REFRESH_TTL,
            used: false,
            revoked: false,
        });
        self.save(lock, state).await?;
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh,"scope":grant.scopes.join(" ")}),
        )
    }
    pub(super) async fn refresh(&self, form: TokenForm) -> Result<Value, Denied> {
        let _operation = self.operation.lock().await;
        let (lock, mut state) = self.begin_write().await?;
        let invalid = || Denied::new("invalid_grant", "refresh_invalid");
        let digest = hash(form.refresh_token.as_deref().ok_or_else(invalid)?);
        let index = state
            .refresh
            .iter()
            .position(|r| r.hash == digest && !r.revoked && r.expires_at > now())
            .ok_or_else(invalid)?;
        let grant_id = state.refresh[index].grant_id.clone();
        let grant = state
            .grants
            .iter()
            .find(|g| g.id == grant_id && g.client_id == form.client_id && !g.revoked)
            .cloned()
            .ok_or_else(|| Denied::new("invalid_grant", "refresh_grant_rejected"))?;
        if state.refresh[index].used {
            for grant in &mut state.grants {
                if grant.id == grant_id {
                    grant.revoked = true;
                }
            }
            for access in &mut state.access {
                if access.grant_id == grant_id {
                    access.revoked = true;
                }
            }
            for refresh in &mut state.refresh {
                if refresh.grant_id == grant_id {
                    refresh.revoked = true;
                }
            }
            self.save(lock, state).await?;
            return Err(Denied::new("invalid_grant", "refresh_replayed"));
        }
        if form
            .scope
            .as_deref()
            .is_some_and(|scope| !same_scopes(scope, &grant.scopes))
        {
            return Err(Denied::new("invalid_grant", "scope_mismatch"));
        }
        state.refresh[index].used = true;
        let access = random_token();
        let refresh = random_token();
        let current = now();
        state.access.push(Token {
            hash: hash(&access),
            grant_id: grant.id.clone(),
            expires_at: current + ACCESS_TTL,
            revoked: false,
        });
        state.refresh.push(Refresh {
            hash: hash(&refresh),
            grant_id: grant.id,
            expires_at: current + REFRESH_TTL,
            used: false,
            revoked: false,
        });
        self.save(lock, state).await?;
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh,"scope":grant.scopes.join(" ")}),
        )
    }
    /// The client a valid access token belongs to. The grant registry is the
    /// only source of that name, so an opaque token never invents one.
    pub async fn verify_access_token(&self, value: &str) -> Result<Option<String>, &'static str> {
        let state = self
            .load()
            .await
            .map_err(|error| Denied::from(error).reason)?;
        let digest = hash(value);
        Ok(state
            .access
            .iter()
            .find(|t| t.hash == digest && !t.revoked && t.expires_at > now())
            .and_then(|t| {
                state.grants.iter().find(|g| {
                    g.id == t.grant_id
                        && !g.revoked
                        && g.issuer == self.issuer
                        && g.audience == self.resource
                        && g.scopes.iter().any(|s| s == OWNER_SCOPE)
                })
            })
            .map(|grant| grant.client_id.clone()))
    }

    pub async fn issue_local_token(&self, subject: &str) -> Result<String, String> {
        let _operation = self.operation.lock().await;
        let (lock, mut state) = self.begin_write().await?;
        let grant = Grant {
            id: Uuid::new_v4().to_string(),
            client_id: "local-token".into(),
            subject: subject.into(),
            issuer: self.issuer.clone(),
            audience: self.resource.clone(),
            scopes: vec![OWNER_SCOPE.into()],
            revoked: false,
        };
        let access = random_token();
        state.grants.push(grant.clone());
        state.access.push(Token {
            hash: hash(&access),
            grant_id: grant.id,
            expires_at: now() + LOCAL_ACCESS_TTL,
            revoked: false,
        });
        self.save(lock, state).await?;
        Ok(access)
    }
}

/// Who the browser cookie belongs to, as the SSO tells it.
async fn sso_identity(headers: &HeaderMap) -> Result<Option<String>, Denied> {
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .ok_or(Denied::from("owner_sso_required"))?;
    let endpoint =
        std::env::var("AGENT_HERDER_SSO_CHECK_URL").unwrap_or_else(|_| OWNER_SSO_CHECK.into());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|_| "owner_sso_unavailable")?;
    let response = client
        .get(endpoint)
        .header(header::COOKIE, cookie)
        .send()
        .await
        .map_err(|_| "owner_sso_unavailable")?;
    if response.status() != StatusCode::NO_CONTENT {
        return Err(Denied::new("owner_sso_required", "owner_sso_rejected"));
    }
    Ok(response
        .headers()
        .get("X-GPTAdmin-User")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned))
}

/// Who passes: the owner, or the one named reader. Nobody without an identity.
fn admits(identity: Option<&str>, owner: &str, reader: Option<&str>) -> bool {
    identity.is_some_and(|name| name == owner || reader == Some(name))
}

#[cfg(test)]
mod tests {
    use super::admits;

    #[test]
    fn only_the_owner_and_the_named_reader_are_admitted() {
        for (identity, reader, expected) in [
            (Some("owner"), None, true),
            (Some("owner"), Some("agent-qa"), true),
            (Some("agent-qa"), Some("agent-qa"), true),
            (Some("agent-qa"), None, false),
            (Some("other"), Some("agent-qa"), false),
            (None, Some("agent-qa"), false),
            (None, None, false),
        ] {
            assert_eq!(admits(identity, "owner", reader), expected, "{identity:?} {reader:?}");
        }
    }
}
