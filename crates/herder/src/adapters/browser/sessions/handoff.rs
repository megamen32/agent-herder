//! GenUI handoff of the last assistant turn. Looking never navigates or opens a
//! tab; a click may bring the conversation back first, exactly like a send.
use super::{BrowserActivity, Config, Page, Provider, RpcError, Sessions};
use crate::adapters::browser::protocol::session_id;
use crate::adapters::chatgpt::{HandoffClick, MAX_KEY};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

/// The two RPCs of this module; any other method stays unsupported.
pub(in crate::adapters::browser) async fn dispatch(
    sessions: &mut Sessions,
    config: &Config,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    let id = session_id(params)?;
    match method {
        "sessionHandoff" => sessions.handoff(config, id).await,
        "clickHandoff" => sessions.click_handoff(config, id, params["key"].as_str().unwrap_or("")).await,
        _ => Err(RpcError::Unsupported),
    }
}

// The same lookup cancelTurn uses: the bound writer, the anchor, the saved
// target, then the one existing tab on this route.
async fn existing_route<R, F>(
    sessions: &mut Sessions,
    config: &Config,
    remote: &str,
    saved: Option<&str>,
    run: F,
) -> Result<Option<R>, RpcError>
where
    for<'page> F: FnOnce(&'page mut Page) -> Pin<Box<dyn Future<Output = Result<R, RpcError>> + Send + 'page>>,
{
    let mut run = Some(run);
    if let Some((route, page)) = &mut sessions.writer
        && route == remote
    {
        match page.on_route(config.provider, remote).await {
            Ok(true) => return Ok(Some((run.take().expect("unused"))(page).await?)),
            Ok(false) | Err(RpcError::Unavailable) => sessions.release_writer().await,
            Err(error) => return Err(error),
        }
    }
    if sessions.anchor.on_route(config.provider, remote).await? {
        return Ok(Some(
            (run.take().expect("unused"))(&mut sessions.anchor).await?,
        ));
    }
    if let Some(target) = saved.filter(|target| *target != sessions.anchor.target())
        && let Ok(mut page) = Page::attach(config, target).await
    {
        match page.on_route(config.provider, remote).await {
            Ok(true) => {
                let result = (run.take().expect("unused"))(&mut page).await;
                page.release().await;
                return Ok(Some(result?));
            }
            Ok(false) => page.release().await,
            Err(error) => {
                page.release().await;
                return Err(error);
            }
        }
    }
    let Ok(target) = sessions.anchor.existing_target(config, remote).await else {
        return Ok(None);
    };
    let mut page = Page::attach(config, &target).await?;
    let result = (run.take().expect("unused"))(&mut page).await;
    page.release().await;
    Ok(Some(result?))
}

impl Sessions {
    /// `{id, status, handoff}` of a chat that a tab already shows. Without such
    /// a tab the status is "unknown" and nothing is claimed about the chat.
    pub(in crate::adapters::browser) async fn handoff(
        &mut self,
        config: &Config,
        id: &str,
    ) -> Result<Value, RpcError> {
        let unknown = || json!({"id": id, "status": "unknown", "handoff": null});
        self.anchor.verify_scope(config).await?;
        let Some((remote, saved)) = self.bound_route(config.provider, id)? else {
            return Ok(unknown());
        };
        let route = remote.clone();
        let observed = existing_route(
            self,
            config,
            &remote,
            saved.as_deref(),
            |page| {
                Box::pin(async move {
                    let status = page.activity(&route).await?;
                    Ok((status, page.handoff(&route).await?))
                })
            },
        )
        .await;
        let Ok(Some((status, handoff))) = observed else {
            return Ok(unknown());
        };
        let status = match self.text_status(&remote, status) {
            BrowserActivity::Idle => "idle",
            BrowserActivity::Busy => "running",
            BrowserActivity::Unknown => "unknown",
        };
        let handoff = handoff.map(|handoff| json!({"key": handoff.key, "text": handoff.text, "kind": handoff.kind}));
        Ok(json!({"id": id, "status": status, "handoff": handoff}))
    }

    /// `{id, key, clicked, confirmed}` of one click attempt on one exact button.
    pub(in crate::adapters::browser) async fn click_handoff(
        &mut self,
        config: &Config,
        id: &str,
        key: &str,
    ) -> Result<Value, RpcError> {
        if config.provider != Provider::ChatGpt
            || key.is_empty()
            || key.len() > MAX_KEY
            || key.chars().any(char::is_control)
        {
            return Err(RpcError::Invalid);
        }
        let (remote, _) = self
            .bound_route(config.provider, id)?
            .ok_or(RpcError::Missing)?;
        let Page::ChatGpt(reader) = self.writer_for(config, &remote, None).await? else {
            return Err(RpcError::Identity);
        };
        let click = reader.click_handoff(&remote, key).await?;
        Ok(match click {
            HandoffClick::Clicked { confirmed } => {
                json!({"id": id, "key": key, "clicked": true, "confirmed": confirmed})
            }
            HandoffClick::NotClicked => {
                json!({"id": id, "key": key, "clicked": false, "confirmed": null})
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use std::sync::{Arc, Mutex};

    const REMOTE: &str = "6b212387-dc94-83eb-817f-8f1d085a1fdf";
    const KEY: &str = r#"["90e59d60-91ff-4635-a6a0-4c705558108f","Продолжить разработку PR 1"]"#;

    /// A tab that already shows the chat, with the page ops answered in full.
    struct Tab {
        calls: Mutex<Vec<(String, Value)>>,
        activity: &'static str,
        handoff: Option<Value>,
    }

    impl BrowserMcp for Tab {
        fn supports_parallel_calls(&self) -> bool {
            true
        }
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            match tool {
                "browser_tabs" if args["action"] == "list" => Ok(json!({"tabs":[],"leases":[]})),
                "browser_tabs" => Ok(json!({"tab":{"tabId":1},"lease":{"leaseId":"lease-1"}})),
                "browser_tab_claim" => Ok(json!({"lease":{"leaseId":"lease-1"}})),
                "browser_tab_release" => Ok(Value::Null),
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let scope = "a".repeat(64);
                    // Every native op starts with a marker line; the page source repeats the other names.
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let marker = expression.lines().next().unwrap_or_default().to_owned();
                    let value = if marker.contains("herder.chatgpt.activity") {
                        json!({"origin":"https://chatgpt.com","scope":scope,"value":{"id":REMOTE,"activity":self.activity}})
                    } else if marker.contains("herder.chatgpt.handoff") {
                        json!({"origin":"https://chatgpt.com","scope":scope,"value":self.handoff.clone().unwrap_or(Value::Null)})
                    } else if marker.contains("herder.chatgpt.clickHandoff") {
                        json!({"origin":"https://chatgpt.com","scope":scope,"value":{"clicked":true,"key":KEY,
                            "text":"Продолжить разработку PR 1","confirmed":null}})
                    } else if expression.starts_with("({origin:location.origin") {
                        json!({"origin":"https://chatgpt.com","path":format!("/c/{REMOTE}"),"href":format!("https://chatgpt.com/c/{REMOTE}")})
                    } else {
                        json!({"origin":"https://chatgpt.com","scope":scope})
                    };
                    Ok(json!({"result":{"value":value}}))
                }
                "browser_cdp" => Ok(json!({})),
                _ => panic!("unexpected operation: {tool}"),
            }
        }
    }

    async fn fixture(tab: Arc<Tab>) -> (tempfile::TempDir, Sessions, Config) {
        let home = tempfile::tempdir().unwrap();
        let config = Config {
            provider: Provider::ChatGpt,
            identity: crate::adapters::cdp::CdpTargetIdentity {
                node_id: "node".into(),
                instance_id: "instance".into(),
                browser_context_id: "fixture".into(),
                target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(),
            scope: "a".repeat(64),
            origin_port: None,
            extension: None,
            browser_id: Some("fixture".into()),
            bezbrowser_namespace: Some("fixture".into()),
            bezbrowser_legacy_namespace: None,
            bezbrowser: Some(tab),
            home: home.path().into(),
            cwd: home.path().into(),
        };
        let sessions = Sessions::open(&config).await.unwrap();
        (home, sessions, config)
    }

    /// The page arguments of one native op, as the adapter serialized them.
    fn page_args(calls: &[(String, Value)], marker: &str) -> Value {
        let args = &calls
            .iter()
            .find(|(tool, args)| {
                tool == "browser_cdp"
                    && args["params"]["expression"].as_str().is_some_and(|e| {
                        e.lines().next().is_some_and(|first| first.contains(marker))
                    })
            })
            .unwrap()
            .1;
        let expression = args["params"]["expression"].as_str().unwrap();
        serde_json::from_str(expression.rsplit_once('\n').unwrap().1.strip_suffix(')').unwrap()).unwrap()
    }

    fn params(id: &str, key: &str) -> Value {
        json!({"id": id, "key": key})
    }

    #[tokio::test]
    async fn observation_reads_only_a_tab_on_the_route_and_a_click_names_the_exact_button() {
        let button = json!([{"key":KEY,"text":"Продолжить разработку PR 1","messageId":"90e59d60-91ff-4635-a6a0-4c705558108f"}]);
        let tab = Arc::new(Tab { calls: Mutex::new(vec![]), activity: "idle", handoff: Some(button) });
        let (_home, mut sessions, config) = fixture(tab.clone()).await;
        let id = format!("chatgpt::{REMOTE}");
        assert_eq!(
            dispatch(&mut sessions, &config, "sessionHandoff", &json!({"id": id})).await.unwrap(),
            json!({"id": id, "status": "idle", "handoff": {"key":KEY,"text":"Продолжить разработку PR 1","kind":"continue"}})
        );
        // A draft that never became a chat is not a handoff source.
        assert!(dispatch(&mut sessions, &config, "sessionHandoff", &json!({"id": "chatgpt::draft%3Amissing"})).await.is_err());
        assert_eq!(
            dispatch(&mut sessions, &config, "clickHandoff", &params(&id, "bad\nkey")).await.unwrap_err(),
            RpcError::Invalid
        );
        assert_eq!(dispatch(&mut sessions, &config, "anythingElse", &params(&id, KEY)).await.unwrap_err(), RpcError::Unsupported);
        assert_eq!(
            dispatch(&mut sessions, &config, "clickHandoff", &params(&id, KEY)).await.unwrap(),
            json!({"id": id, "key": KEY, "clicked": true, "confirmed": null})
        );
        sessions.prepare_close().await.unwrap();
        sessions.close().await;
        let calls = tab.calls.lock().unwrap().clone();
        let observe = page_args(&calls, "herder.chatgpt.handoff");
        assert_eq!((observe["op"].as_str(), observe["id"].as_str()), (Some("handoff"), Some(REMOTE)));
        // The page's account pin replaces a session request; nothing is written to the chat.
        assert!(observe["cachePolicy"].is_object() && observe.get("gateDenied") == Some(&json!(false)));
        let click = page_args(&calls, "herder.chatgpt.clickHandoff");
        assert_eq!((click["op"].as_str(), click["id"].as_str(), click["key"].as_str()), (Some("clickHandoff"), Some(REMOTE), Some(KEY)));
        assert!(click.get("cachePolicy").is_none());
        assert_eq!(click["dismissLabels"], json!(["Cancel", "Отмена", "Close", "Закрыть", "Back", "Назад", "Skip", "Пропустить", "Dismiss"]));
    }

    #[tokio::test]
    async fn observation_reports_status_without_a_handoff_and_claims_nothing_new() {
        let tab = Arc::new(Tab { calls: Mutex::new(vec![]), activity: "busy", handoff: Some(json!([])) });
        let (_home, mut sessions, config) = fixture(tab.clone()).await;
        let id = format!("chatgpt::{REMOTE}");
        let opened = tab.calls.lock().unwrap().len();
        assert_eq!(
            dispatch(&mut sessions, &config, "sessionHandoff", &json!({"id": id})).await.unwrap(),
            json!({"id": id, "status": "running", "handoff": null})
        );
        let calls = tab.calls.lock().unwrap().clone();
        sessions.prepare_close().await.unwrap();
        sessions.close().await;
        // After the adapter's own anchor exists, looking only evaluates in that tab.
        assert!(calls[opened..].iter().all(|(tool, _)| tool == "browser_cdp"), "{:#?}", &calls[opened..]);
    }
}
