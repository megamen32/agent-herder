use super::*;

impl PageConnection {
    pub(crate) async fn site(
        &mut self,
        operation: &str,
        params: Value,
        direct_expression: impl FnOnce() -> String,
    ) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => connection.evaluate(&direct_expression()).await,
            Self::Extension { link, tab, .. } => {
                link.call("site", json!({"tab":tab,"op":operation,"params":params}))
                    .await
            }
            Self::Bezbrowser { .. } => {
                let cdp_input = operation == "fill" && params["cdpInput"] == true;
                let cdp_click = operation == "click" && params["cdpClick"] == true;
                if cdp_input || cdp_click {
                    self.prepare_background_tab().await?;
                }
                if cdp_input {
                    let text = params["text"].as_str().ok_or(CdpError::Protocol)?;
                    let ticket = params["ticket"].as_str().ok_or(CdpError::Protocol)?;
                    let guard = if params["cdpUploadGuard"] == true {
                        json!({"id":params["id"],"scope":params["scope"]})
                    } else {
                        Value::Null
                    };
                    self.insert_text(ticket, text, guard).await?;
                }
                let result = self.evaluate(&direct_expression()).await?;
                Ok(result)
            }
        }
    }

    pub(super) async fn prepare_background_tab(&mut self) -> Result<(), CdpError> {
        self.command(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled": true}),
        )
        .await?;
        self.command("Page.setWebLifecycleState", json!({"state": "active"}))
            .await?;
        self.command(
            "Emulation.setIdleOverride",
            json!({"isUserActive": true, "isScreenUnlocked": true}),
        )
        .await
        .map(|_| ())
    }

    pub(super) async fn insert_text(
        &mut self,
        ticket: &str,
        text: &str,
        guard: Value,
    ) -> Result<(), CdpError> {
        let ticket = serde_json::to_string(ticket).map_err(|_| CdpError::Protocol)?;
        let focused = self
            .command(
                "Runtime.evaluate",
                json!({
                        "expression": format!("({CHATGPT_INPUT})({ticket},{guard})"),
                    "awaitPromise": true,
                    "returnByValue": true,
                    "userGesture": false,
                }),
            )
            .await?;
        if focused == "unknown" {
            return Err(CdpError::OutcomeUnknown { request_id: 0 });
        }
        if focused.as_bool() != Some(true) {
            return Err(CdpError::Protocol);
        }
        if text.is_empty() {
            return Ok(());
        }
        let literal = serde_json::to_string(text).map_err(|_| CdpError::Protocol)?;
        let typed = self
            .command(
                "Runtime.evaluate",
                json!({
                    "expression": format!("({CHATGPT_LITERAL})({ticket},{literal})"),
                    "returnByValue": true,
                    "userGesture": false,
                }),
            )
            .await?;
        if typed.as_bool() == Some(true) {
            return Ok(());
        }
        // An editor that takes no paste (a plain text box) is typed into as before.
        self.command("Input.insertText", json!({"text": text}))
            .await
            .map(|_| ())
    }
}
