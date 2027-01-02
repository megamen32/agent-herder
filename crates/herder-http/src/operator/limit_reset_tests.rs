use super::*;
use axum::{extract::State, routing::get};
use herder::application::{
    account_names::Names,
    coordination::{
        limit_board::{self, WeeklyBoard, WeeklyEstimates},
        limit_reset_board::ResetBoard,
    },
    limit_resets::{
        journal::{self, Journal},
        manual::{Access, Endpoints, Login, Provider, Source},
        run_pass,
        settings::Settings,
    },
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::atomic::{AtomicI64, AtomicUsize, Ordering},
};

const NOW: i64 = 1_798_387_100_000; // Both cards are about to expire.
const SUBS: &str = "/api/settings/worker-models/subscriptions";

struct Fixture {
    provider: Provider,
    logins: Vec<Login>,
    journal: PathBuf,
    settings: Settings,
    now: AtomicI64,
    attempts: Arc<AtomicUsize>,
}

impl Fixture {
    fn board(&self) -> Value {
        let journal = journal::load(&self.journal).unwrap();
        let used = if self.attempts.load(Ordering::SeqCst) == 0 {
            94
        } else {
            0
        };
        let plans = json!([{"provider":"glm","accounts":[{"backend_id":"key-fixture",
            "observed_ms":self.now.load(Ordering::SeqCst),
            "windows":[{"window":"weekly","used_percent":used,"reset_at":1_798_999_999}]}]}]);
        limit_board::board_with_targets(
            &plans,
            &Value::Null,
            &BTreeMap::new(),
            &[],
            &Names::default(),
            self.now.load(Ordering::SeqCst) / 1000,
            WeeklyBoard {
                estimates: WeeklyEstimates {
                    rates: &Value::Null,
                    read: &Value::Null,
                    medium_costs: &Value::Null,
                },
                targets: None,
                resets: Some(ResetBoard {
                    journal: Some(&journal),
                    settings: &self.settings,
                }),
            },
        )
    }

    async fn spend(&self, confirmation: Confirmation) -> Answer {
        manual::spend_with(
            &self.provider,
            &self.logins,
            &self.settings,
            &self.journal,
            &confirmation,
            || self.now.load(Ordering::SeqCst),
        )
        .await
        .map_err(problem)?;
        let board = self.board();
        Ok(Json(
            json!({"message":refreshed(&board, &confirmation.account, NOW, true),"board":board}),
        ))
    }
}

async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    (
        base,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

async fn list(State(attempts): State<Arc<AtomicUsize>>) -> Json<Value> {
    let card =
        |record| json!({"recordId":record,"expireTime":"2026-12-28 00:29:59","available":true});
    let cards = if attempts.load(Ordering::SeqCst) == 0 {
        vec![card(1), card(2)]
    } else {
        vec![card(2)]
    };
    Json(json!({"success":true,"data":{"customerId":7,"weekResets":cards}}))
}

async fn use_card(
    State(attempts): State<Arc<AtomicUsize>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    attempts.fetch_add(1, Ordering::SeqCst);
    assert!(body["requestId"].is_string());
    if body["recordId"] == 1 {
        Json(json!({"success":true}))
    } else {
        Json(json!({"success":false,"msg":"Сброс не положен по тарифу"}))
    }
}

#[tokio::test]
async fn subscriptions_reset_over_http_uses_one_claim_and_reports_refusal() {
    let temp = tempfile::tempdir().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let provider_path = "/api/biz/customer-package-reset";
    let (provider, fake) = serve(
        Router::new()
            .route(&format!("{provider_path}/list"), get(list))
            .route(&format!("{provider_path}/use"), post(use_card))
            .with_state(attempts.clone()),
    )
    .await;
    let journal = temp.path().join("journal.json");
    journal::save(&journal, &Journal::default()).unwrap();
    let fx = Arc::new(Fixture {
        provider: Provider::new(Endpoints {
            zai: provider,
            ..Endpoints::default()
        })
        .unwrap(),
        logins: vec![Login {
            provider: "zai",
            id: "zai-fixture".into(),
            label: "Тест".into(),
            source: Source::Ready(Access::Zai {
                token: "fixture".into(),
            }),
        }],
        journal,
        settings: Settings {
            enabled: true,
            ..Settings::default()
        },
        now: AtomicI64::new(NOW),
        attempts: attempts.clone(),
    });
    // Seed reads only: the cards are not due yet.
    run_pass(
        &fx.provider,
        &fx.logins,
        &fx.settings,
        &fx.journal,
        NOW - 48 * 3_600_000,
    )
    .await
    .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    let read = {
        let fx = fx.clone();
        Router::new().route(
            SUBS,
            get(move || {
                let fx = fx.clone();
                async move { Json(fx.board()) }
            }),
        )
    };
    let mutation = {
        let fx = fx.clone();
        action(move |confirmation| {
            let fx = fx.clone();
            async move { fx.spend(confirmation).await }
        })
        .layer(middleware::from_fn(super::super::mutation_origin))
    };
    // Exercise the real read vs owner boundary on an external loopback port;
    // no production SSO or provider is reachable from either test route.
    let sso = Arc::new(crate::oauth::OAuthService::new(
        temp.path().join("oauth.json"),
        "https://agent.example".into(),
        "https://agent.example/mcp".into(),
    ));
    let (reader, reader_server) = serve(
        read.clone().merge(
            mutation
                .clone()
                .layer(middleware::from_fn_with_state(Some(sso), owner)),
        ),
    )
    .await;
    // Trusted test owner after the SSO boundary, keeping the real action and CSRF guard.
    let (writer, writer_server) = serve(read.merge(mutation)).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let board: Value = client
        .get(format!("{reader}{SUBS}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let card = &board["subscriptions"][0]["resets"];
    assert_eq!(card["grants"][0]["left"], 1);
    assert_eq!(card["grants"][0]["window"], "weekly");
    assert!(card["grants"][0]["expiresAt"].is_number() && card["grants"][0]["spendAt"].is_number());
    let first = json!({"account":card["account"],"token":card["grants"][0]["token"]});
    let post_body = |base: &str, body: &Value| {
        client
            .post(format!("{base}{PATH}"))
            .header("origin", base)
            .header("sec-fetch-site", "same-origin")
            .json(body)
    };
    assert_eq!(
        post_body(&reader, &first).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    let response: Value = post_body(&writer, &first)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        response["board"]["subscriptions"][0]["windows"][0]["usedPercent"].as_f64(),
        Some(0.0)
    );
    assert_eq!(response["message"], "Сброс применён. Лимит обновлён.");
    assert_eq!(
        post_body(&writer, &first).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    run_pass(
        &fx.provider,
        &fx.logins,
        &fx.settings,
        &fx.journal,
        NOW + 100,
    )
    .await
    .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // Check an explicit refusal with a separate, still valid grant.

    let second = &response["board"]["subscriptions"][0]["resets"];
    assert_eq!(second["grants"].as_array().unwrap().len(), 1);
    // Let the manual retry guard expire, without expiring the grant itself.
    fx.now.store(NOW + 4 * 60_000, Ordering::SeqCst);
    let other = json!({"account":second["account"],"token":second["grants"][0]["token"]});
    let refusal = post_body(&writer, &other).send().await.unwrap();
    assert_eq!(refusal.status(), StatusCode::CONFLICT);
    assert_eq!(
        refusal.json::<Value>().await.unwrap()["error"],
        "Провайдер не применил сброс: Сброс не положен по тарифу."
    );
    fake.abort();
    reader_server.abort();
    writer_server.abort();
}

#[test]
fn an_old_measurement_is_not_reported_as_refreshed() {
    let board = json!({"subscriptions":[{"resets":{"account":"fixture"},
        "limitReadAt":NOW-1, "limitReadProblem":"Ключ больше не подходит"}]});
    assert_eq!(
        refreshed(&board, "fixture", NOW, true),
        "Сброс применён, но обновить лимит не удалось: Ключ больше не подходит."
    );
}
