//! One owner-authorized projection for MCP notifications; no agent or
//! per-subscription poll. The wire notice has only the exact resource URI.
use super::{Panel,human_questions};
use rmcp::{ErrorData,RoleServer,model::{CacheScope,Resource,ResourceContents,ReadResourceResult,ReadResourceResponse,SubscriptionFilter},service::{RequestContext,SubscriptionContext}};
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use std::{collections::BTreeSet,sync::Arc,time::Duration};
use tokio::sync::watch;
use herder::mcp::catalog_watch;

pub const URI:&str="herder://human-questions";

#[derive(Clone,Debug,Default)]
struct Projection {ids:BTreeSet<String>,revision:u64}
impl Projection {
    fn apply(&mut self,data:&Value)->bool {
        let Some(rows)=data["questions"].as_array() else {return false;};
        let mut next:BTreeSet<_>=rows.iter().filter(|row|row["status"]=="pending")
            .filter_map(|row|row["id"].as_str().map(str::to_owned)).collect();
        if data["partial"]==true {next.extend(self.ids.iter().cloned());}
        if self.ids==next {return false;}
        self.ids=next;self.revision=self.revision.wrapping_add(1);true
    }
}
#[derive(Clone)]
pub(crate) struct Questions {
    panel:Panel,
    oauth:Arc<crate::oauth::OAuthService>,
    updates:watch::Receiver<Projection>,
}
impl Questions {
    pub fn start(panel:Panel,oauth:Arc<crate::oauth::OAuthService>)->Self {
        let(mut signals,mut last)=(catalog_watch::question_changes(),Projection::default());
        let(tx,updates)=watch::channel(last.clone());
        let read_panel=panel.clone();
        tokio::spawn(async move {
            loop {
                // Initial snapshot includes pre-existing durable questions.
                // Retry only a specific observed edge with a busy/partial
                // source; after that return to sleeping without a timer.
                for delay in [0,100,250,500,1000,2000,4000,8000] {
                    if delay>0 {tokio::time::sleep(Duration::from_millis(delay)).await;}
                    if tx.is_closed(){return;}
                    if let Ok(value)=human_questions::pending(&read_panel).await {
                        if last.apply(&value){tx.send_replace(last.clone());}
                        if value["partial"]==false {break;}
                    }
                }
                tokio::select!{
                    result=signals.changed()=>if result.is_err(){return;},
                    _=tx.closed()=>return,
                }
            }
        });
        Self{panel,oauth,updates}
    }
    pub fn resource()->Resource {Resource::new(URI,"Pending owner human questions").with_mime_type("application/json")}
    pub fn accepts(filter:&SubscriptionFilter)->bool {
        filter.resource_subscriptions.as_ref().is_some_and(|uris|uris.iter().any(|u|u==URI))
    }
    pub async fn authorized(&self,ctx:&RequestContext<RoleServer>)->bool {
        let Some(parts)=ctx.extensions.get::<axum::http::request::Parts>() else {return false;};
        let mut values=parts.headers.get_all(axum::http::header::AUTHORIZATION).iter();
        let Some(value)=values.next().and_then(|v|v.to_str().ok()) else {return false;};
        if values.next().is_some(){return false;}
        let Some((scheme,token))=value.split_once(' ') else {return false;};
        if !scheme.eq_ignore_ascii_case("Bearer")||token.is_empty(){return false;}
        self.oauth.verify_access_token(token).await.is_ok_and(|client|client.is_some())
    }
    pub async fn read(&self,ctx:&RequestContext<RoleServer>)->Result<ReadResourceResponse,ErrorData>{
        if !self.authorized(ctx).await {return Err(ErrorData::resource_not_found("unknown resource",None));}
        let mut value=human_questions::pending(&self.panel).await.map_err(|_|ErrorData::internal_error("question source unavailable",None))?;
        let bytes=serde_json::to_vec(&value).map_err(|_|ErrorData::internal_error("question source unavailable",None))?;
        let version=Sha256::digest(bytes).iter().map(|b|format!("{b:02x}")).collect::<String>();
        value["version"]=json!(version);
        Ok(ReadResourceResult::new(vec![ResourceContents::text(value.to_string(),URI).with_mime_type("application/json")])
            .with_ttl_ms(0).with_cache_scope(CacheScope::Private).into())
    }
    pub async fn listen(&self,subscription:SubscriptionContext)->Result<(),ErrorData>{
        if !self.authorized(subscription.request_context()).await {return Ok(());}
        if subscription.accepted().tools_list_changed==Some(true) {
            let _=subscription.sink().notify_tool_list_changed().await;
        }
        let closing=subscription.request_context().extensions.get::<axum::http::request::Parts>()
            .and_then(|parts|parts.extensions.get::<catalog_watch::Closing>()).cloned();
        let closed=async {
            match closing {
                Some(catalog_watch::Closing(mut closing))=>drop(closing.wait_for(|closed|*closed).await),
                None=>std::future::pending().await,
            }
        };
        tokio::pin!(closed);
        let mut updates=self.updates.clone();
        // Existing pending rows are one initialization edge, not individually
        // repeated alerts. During this connection only new projection revisions
        // are delivered; the resource itself is always freshly authorized.
        let mut last=0;
        loop {
            let (revision,nonempty)={let snapshot=updates.borrow_and_update();(snapshot.revision,!snapshot.ids.is_empty())};
            if revision!=last && (last!=0 || nonempty) {
                if !self.authorized(subscription.request_context()).await {break;}
                if subscription.sink().notify_resource_updated(URI).await.is_err(){break;}
            }
            last=revision;
            tokio::select!{
                _=subscription.cancelled()=>break,
                _=&mut closed=>break,
                changed=updates.changed()=>if changed.is_err(){break;},
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_pending_ids_dedup_without_partial_false_removals() {
        let mut p=Projection::default();
        let data=json!({"partial":false,"questions":[{"id":"workflow:r:q1","status":"pending","question":"private"}]});
        assert!(p.apply(&data));assert_eq!(p.revision,1);
        assert!(!p.apply(&data));
        assert!(!p.apply(&json!({"partial":true,"questions":[]})));
        assert!(p.apply(&json!({"partial":false,"questions":[]})));
        assert_eq!(p.revision,2);
        assert!(Questions::accepts(&SubscriptionFilter::builder().resource_subscription(URI).build()));
        assert!(!Questions::accepts(&SubscriptionFilter::builder().resource_subscription("herder://foreign").build()));
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use herder::{application::scoped_stop::{ScopedAuthority,mcp_task_server::ScopedTaskServer},
        auth::identity::{Caller,ConnectionIdentity,PrincipalId,VerifiedPrincipal},
        mcp::{catalog,transport::{ApplicationFuture,ApplicationPort}}};
    use rmcp::{model::CallToolResult,transport::streamable_http_server::{StreamableHttpService,StreamableHttpServerConfig,session::local::LocalSessionManager}};
    use std::sync::Mutex;

    struct Adapter(Arc<Mutex<Vec<Value>>>);
    impl ApplicationPort for Adapter {
        fn call<'a>(&'a self,_:&'a ConnectionIdentity,request:catalog::Request)->ApplicationFuture<'a>{
            Box::pin(async move {
                let value=match request {
                    catalog::Request::HumanRequest(catalog::HumanRequest::ListForPanel{..})=>json!({"questions":self.0.lock().unwrap().clone(),"partial":false}),
                    _=>json!({"runs":[]}),
                };
                Some(CallToolResult::structured(value))
            })
        }
    }
    async fn until(stream:&mut reqwest::Response,needle:&str)->String {
        tokio::time::timeout(Duration::from_secs(5),async{
            let mut out=String::new();
            while !out.contains(needle) {
                let bytes=stream.chunk().await.unwrap().expect("open notification stream");
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
            out
        }).await.expect("exact subscribed notification")
    }
    #[tokio::test]
    async fn owner_token_receives_real_mcp_resource_notification_and_readback() {
        let dir=tempfile::tempdir().unwrap();
        let authority=Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let rows=Arc::new(Mutex::new(Vec::new()));
        let server=Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal{id:PrincipalId("fixture".into())}),None),vec![],authority,Arc::new(Adapter(rows.clone()))));
        let panel=Panel{sources:crate::panel::fixed_sources(vec![crate::panel::Source::new("instance","host","opencode",server.clone())]),
            server:server.clone().into(),harness:"opencode".into(),host:"host".into()};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let origin=format!("http://{addr}");
        let url=format!("{origin}/mcp");
        let oauth=Arc::new(crate::oauth::OAuthService::new(dir.path().join("oauth.json"),origin.clone(),url.clone()));
        let token=oauth.issue_local_token("agent-herder-owner").await.unwrap();
        let q=Questions::start(panel,oauth.clone());
        let fleet = Arc::new(crate::fleet_api::Fleet {
            local_host: "host".into(),
            profile: "instance".into(),
            principal: "fixture".into(),
            sender: None,
            peers: vec![],
            local_peers: None,
        });
        let service=StreamableHttpService::new(move||Ok(crate::neighbour_tools::Fleet::new(server.clone(),("host","instance"),false,&[],Some(q.clone()),fleet.clone())),
            Arc::new(LocalSessionManager::default()),StreamableHttpServerConfig::default().with_legacy_session_mode(false).with_json_response(true).with_allowed_hosts([addr.to_string()]));
        let protect=crate::access::prepare(crate::access::Config::OAuth{issuer:origin,resource:url.clone()},addr,false,oauth).unwrap();
        let app=protect(axum::Router::new().nest_service("/mcp",service));
        let task=tokio::spawn(async move{axum::serve(listener,app).await.unwrap();});
        let client=reqwest::Client::new();
        let request=|method:&str,mut params:Value,owner:bool| {
            params["_meta"]=json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
            let call=client.post(&url).header("accept","application/json, text/event-stream")
                .header("mcp-protocol-version","2026-07-28").header("mcp-method",method)
                .json(&json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}));
            // 2026-07-28 SEP-2243 requires Mcp-Name equal to params.uri
            // for resources/read. subscriptions/listen has no name.
            let call=if method=="resources/read"{call.header("mcp-name",URI)}else{call};
            if owner{call.bearer_auth(&token)}else{call}
        };
        let denied=request("resources/read",json!({"uri":URI}),false).send().await.unwrap();
        assert_eq!(denied.status(),401);
        let mut stream=request("subscriptions/listen",json!({"notifications":{"resourceSubscriptions":[URI]}}),true).send().await.unwrap();
        assert_eq!(stream.status(),200);
        let ack=until(&mut stream,"notifications/subscriptions/acknowledged").await;
        assert!(ack.contains(URI),"{ack}");
        // Fake provider records an actual typed question, then signals the same
        // internal edge as durable/native adapters. No real external session.
        rows.lock().unwrap().push(json!({"id":"human_request:instance:q","kind":"secret","source":"human_request","status":"pending","read_only":true,
            "session":{"hostId":"host","harness":"opencode","nativeSessionId":"n"},"question":"PRIVATE_FIXTURE"}));
        catalog_watch::question_changed();
        let event=until(&mut stream,"notifications/resources/updated").await;
        assert!(event.contains(URI)&&event.contains("io.modelcontextprotocol/subscriptionId"),"{event}");
        assert!(!event.contains("PRIVATE_FIXTURE"));
        // A valid bearer must not bypass the protocol's URI/header binding.
        for override_name in [None,Some("herder://wrong-resource")] {
            let mut malformed=request("resources/read",json!({"uri":URI}),true).build().unwrap();
            malformed.headers_mut().remove("mcp-name");
            if let Some(name)=override_name {
                malformed.headers_mut().insert("mcp-name",reqwest::header::HeaderValue::from_static(name));
            }
            let rejected=client.execute(malformed).await.unwrap();
            assert_eq!(rejected.status(),reqwest::StatusCode::BAD_REQUEST);
            let error:Value=rejected.json().await.unwrap();
            assert!(error["error"]["message"].as_str().is_some_and(|message|message.contains("Mcp-Name")),"{error}");
            assert!(error.get("result").is_none()&&!error.to_string().contains("PRIVATE_FIXTURE"));
        }
        let response=request("resources/read",json!({"uri":URI}),true).send().await.unwrap();
        let status=response.status();
        let read:Value=response.json().await.unwrap();
        assert_eq!(status,reqwest::StatusCode::OK,"{read}");
        assert_eq!(read["result"]["resultType"],"complete");
        assert_eq!(read["result"]["ttlMs"],0);
        assert_eq!(read["result"]["cacheScope"],"private");
        let text=read["result"]["contents"][0]["text"].as_str().expect("question resource");
        let data:Value=serde_json::from_str(text).unwrap();
        assert_eq!(data["questions"][0]["id"],"human_request:instance:q");
        assert!(!text.contains("PRIVATE_FIXTURE"));
        assert_eq!(data["version"].as_str().unwrap().len(),64);
        catalog_watch::question_changed();
        // Repeated same stable ID is not a repeated wire notification.
        let no_update=tokio::time::timeout(Duration::from_millis(300),stream.chunk()).await;
        assert!(no_update.is_err(),"duplicate resource notification");
        task.abort();
    }
}
