use herder::{
    auth::identity::{ConnectionIdentity, OAuthAuthority, OAuthPolicy, VerifiedOAuthGrant},
    mcp::{
        catalog::Request,
        transport::{ApplicationFuture, ApplicationPort},
    },
};

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct Authority {
    revoked: AtomicBool,
}

impl OAuthAuthority for Authority {
    fn verify<'a>(
        &'a self,
        bearer: &'a str,
        policy: &'a OAuthPolicy,
    ) -> Pin<Box<dyn Future<Output = Result<Option<VerifiedOAuthGrant>, ()>> + Send + 'a>> {
        Box::pin(async move {
            if bearer != "isolated-test-token" || self.revoked.load(Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(Some(VerifiedOAuthGrant {
                subject: "owner".into(),
                issuer: policy.issuer.clone(),
                audience: policy.audience.clone(),
                scopes: vec![policy.required_scope.clone()],
                expires_at_ms: u64::MAX,
            }))
        })
    }
}

struct Unused;
impl ApplicationPort for Unused {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: Request) -> ApplicationFuture<'a> {
        panic!("access must not contact the executor")
    }
}

struct Server(tokio::task::JoinHandle<()>);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test]
async fn fleet_access() {
    let authority = Arc::new(Authority {
        revoked: AtomicBool::new(false),
    });
    let app = Arc::new(Unused);
    let router = herder_http::router(
        authority.clone(),
        OAuthPolicy {
            issuer: "https://issuer.invalid".into(),
            audience: "https://fixture.invalid/mcp".into(),
            required_scope: "owner".into(),
        },
        app.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/fleet/access", listener.local_addr().unwrap());
    let _server = Server(tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    }));
    let client = reqwest::Client::new();
    let response = client
        .get(&url)
        .bearer_auth("isolated-test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    authority.revoked.store(true, Ordering::SeqCst);
    let denied = client
        .get(&url)
        .bearer_auth("isolated-test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
}
