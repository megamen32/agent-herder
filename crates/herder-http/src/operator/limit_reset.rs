//! Spending a reset requires the owner's SSO cookie and a same-origin confirmation.
use super::{
    claude_signin::from_owner_page,
    worker_models::{subscription_board, ItemCosts},
};
use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use herder::application::{
    coordination::{channel_store::ChannelStore, worker_limits, worker_models::file},
    limit_resets::{
        manual::{self, Confirmation, Problem},
        Outcome,
    },
};
use serde_json::{json, Value};
use std::{future::Future, sync::Arc};

const PATH: &str = "/api/settings/worker-models/limit-reset";

type Reply = (StatusCode, Json<Value>);
type Answer = Result<Json<Value>, Reply>;

pub(super) fn routes(
    store: Option<ChannelStore>,
    costs: ItemCosts,
    sso: Option<Arc<crate::oauth::OAuthService>>,
) -> Router {
    action(move |confirmation| {
        let store = store.clone();
        let costs = costs.clone();
        async move {
            let store = store.ok_or_else(|| {
                error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Лимиты подписок недоступны.",
                )
            })?;
            manual::spend(&confirmation).await.map_err(problem)?;
            let since = chrono::Utc::now().timestamp_millis();
            let (models, _) = file::read(&store);
            let (snapshot, read) = worker_limits::snapshot_after_reset(store.root(), &models).await;
            let board = subscription_board(store, costs, models, snapshot).await;
            let message = refreshed(&board, &confirmation.account, since, read);
            Ok(Json(json!({"board":board, "message":message})))
        }
    })
    .layer(middleware::from_fn_with_state(sso, owner))
}

fn action<F, Fut>(execute: F) -> Router
where
    F: Fn(Confirmation) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Answer> + Send + 'static,
{
    Router::new().route(PATH, post(move |headers: HeaderMap, Json(confirmation): Json<Confirmation>| {
        let execute = execute.clone();
        async move {
            if !from_owner_page(&headers) {
                return Err(error(StatusCode::FORBIDDEN, "Сброс доступен только на странице владельца."));
            }
            // The journal must be finished even if the browser leaves the page.
            tokio::spawn(execute(confirmation)).await.map_err(|_| error(
                StatusCode::SERVICE_UNAVAILABLE, "Не удалось получить итог. Обновите страницу, прежде чем пробовать снова.",
            ))?
        }
    }))
}

async fn owner(
    axum::extract::State(sso): axum::extract::State<Option<Arc<crate::oauth::OAuthService>>>,
    request: Request,
    next: Next,
) -> Response {
    match sso {
        Some(sso) => {
            crate::panel::human_question_owner(axum::extract::State(sso), request, next).await
        }
        None => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Для сброса нужен вход владельца. Служба входа сейчас недоступна.",
        )
        .into_response(),
    }
}

fn refreshed(board: &Value, id: &str, since: i64, read: bool) -> String {
    let card = board["subscriptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|card| card["resets"]["account"].as_str() == Some(id));
    if read
        && card
            .and_then(|card| card["limitReadAt"].as_i64())
            .is_some_and(|at| at >= since)
    {
        return "Сброс применён. Лимит обновлён.".into();
    }
    let reason = if !read {
        "новое показание пока недоступно"
    } else if let Some(card) = card {
        card["limitReadProblem"]
            .as_str()
            .or_else(|| card["reason"].as_str())
            .unwrap_or("провайдер не дал свежего показания")
    } else {
        "этот вход не связан с показаниями подписки"
    };
    format!("Сброс применён, но обновить лимит не удалось: {reason}.")
}

fn error(status: StatusCode, message: impl Into<String>) -> Reply {
    (status, Json(json!({"error": message.into()})))
}

fn reason(detail: &str) -> &str {
    match detail {
        "auth" | "login_expired" | "login_required" | "login_missing" => {
            "нужно снова войти в аккаунт"
        }
        "nothing_to_reset" | "not_limited" => "лимит ещё не исчерпан",
        "cooldown" | "LOCK_BUSY" | "RETRYABLE_FAIL" => "провайдер просит подождать",
        "no_credit" | "NOT_FOUND" => "этот сброс больше недоступен",
        "EXPIRED" => "срок сброса истёк",
        "ineligible" => "на этом аккаунте сброс недоступен",
        "client_version" => "провайдер не показывает сбросы для этой версии клиента",
        "invalid_answer" => "провайдер прислал непонятный ответ",
        "timeout" => "провайдер не ответил вовремя",
        "http_429" => "провайдер пока ограничивает частоту запросов",
        "" => "провайдер не объяснил причину",
        other => other,
    }
}

fn problem(problem: Problem) -> Reply {
    match problem {
        Problem::Journal(err) => {
            eprintln!("manual limit reset journal: {err}");
            error(StatusCode::SERVICE_UNAVAILABLE, "Не удалось сохранить или прочитать запись о сбросе. Обновите страницу и проверьте остаток.")
        }
        Problem::Busy => error(
            StatusCode::CONFLICT,
            "Пастух уже проверяет сбросы или ждёт итог предыдущего сброса. Попробуйте позже.",
        ),
        Problem::Changed => error(
            StatusCode::CONFLICT,
            "Этот сброс уже применён или изменился. Проверьте обновлённый список.",
        ),
        Problem::Read(failure) => error(
            StatusCode::CONFLICT,
            format!("Не удалось проверить сброс: {}.", reason(&failure.reason)),
        ),
        Problem::Provider(Outcome::Refused(detail) | Outcome::Gone(detail)) => error(
            StatusCode::CONFLICT,
            format!("Провайдер не применил сброс: {}.", reason(&detail)),
        ),
        Problem::Provider(Outcome::Unknown(detail)) => error(
            StatusCode::BAD_GATEWAY,
            format!(
                "Провайдер не подтвердил сброс: {}. Проверьте остаток, не повторяйте сразу.",
                reason(&detail)
            ),
        ),
        Problem::Provider(Outcome::Done) => unreachable!("a completed reset is not an error"),
    }
}

#[cfg(test)]
#[path = "limit_reset_tests.rs"]
mod tests;
