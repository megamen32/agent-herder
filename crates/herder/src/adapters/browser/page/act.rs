use super::*;

impl PageConnection {
    pub(crate) async fn evaluate(&mut self, expression: &str) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => connection.evaluate(expression).await,
            Self::Extension { .. } => Err(CdpError::Protocol),
            Self::Bezbrowser { .. } => {
                self.command(
                    "Runtime.evaluate",
                    json!({
                        "expression": expression,
                        "awaitPromise": true,
                        "returnByValue": true,
                        "userGesture": false,
                    }),
                )
                .await
            }
        }
    }

    /// Runs `source` in every document this tab loads from now on, before the page's own scripts. Only the bezbrowser
    /// transport keeps the debugger session that such a script lives in.
    pub(crate) async fn before_every_document(&mut self, source: &str) -> Result<(), CdpError> {
        self.command("Page.addScriptToEvaluateOnNewDocument", json!({"source": source})).await.map(|_| ())
    }

    /// The Enter key, as the browser itself makes it (a trusted event), to whatever has the focus in the page.
    pub(crate) async fn press_enter(&mut self) -> Result<(), CdpError> {
        self.prepare_background_tab().await?;
        let key = |kind: &str| json!({"type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13});
        let mut down = key("keyDown");
        down["text"] = json!("\r");
        self.command("Input.dispatchKeyEvent", down).await?;
        self.command("Input.dispatchKeyEvent", key("keyUp")).await.map(|_| ())
    }

    pub(crate) async fn upload_files(
        &mut self,
        selector: &str,
        files: &[crate::adapters::browser::BrowserAttachment],
    ) -> Result<(), CdpError> {
        let Self::Bezbrowser {
            mcp,
            browser_id,
            session_id,
            tab,
            lease,
            ..
        } = self
        else {
            return Err(CdpError::Protocol);
        };
        renew_lease(mcp, browser_id, session_id, *tab, lease).await?;
        let files = files
            .iter()
            .map(|file| {
                json!({
                    "name": file.name,
                    "mimeType": file.mime_type,
                    "data": file.data_base64,
                })
            })
            .collect::<Vec<_>>();
        call_mcp(
            mcp.clone(),
            "browser_files_upload",
            json!({
                "browserId": browser_id,
                "tabId": tab,
                "leaseId": lease.id,
                "selector": selector,
                "files": files,
            }),
        )
        .await
        .map(|_| ())
    }
}
