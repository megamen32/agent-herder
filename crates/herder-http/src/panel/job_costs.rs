use super::*;
#[derive(serde::Deserialize)]
pub(super) struct CostWindow {
    cost_days: u8,
}
pub(super) async fn read(
    State(panel): State<Panel>,
    Query(window): Query<CostWindow>,
) -> Result<Json<Value>, Error> {
    if !matches!(window.cost_days, 1 | 7) {
        return Err(error(StatusCode::BAD_REQUEST, "invalid days"));
    }
    let listing = panel.listing().await;
    let result = tokio::task::spawn_blocking(move || {
        let mut report = json!({});
        herder::adapters::worker_usage::jobs::attach(&mut report, &listing.rows, window.cost_days);
        report["jobCosts"].take()
    })
    .await
    .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "costs unavailable"))?;
    Ok(Json(result))
}
