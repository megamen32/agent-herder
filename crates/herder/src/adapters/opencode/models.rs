use crate::{
    adapters::opencode::connection::OpenCodeConnection, application::models::ObservedModel,
};
use serde_json::Value;

pub async fn read(peer: &OpenCodeConnection) -> Option<Vec<ObservedModel>> {
    let response = peer
        .request("discover.models", reqwest::Method::GET, "/api/model")
        .ok()?
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let raw: Value = response.json().await.ok()?;
    let rows = raw.as_array().or_else(|| raw["data"].as_array())?;
    Some(
        rows.iter()
            .filter_map(|row| {
                let provider = row["providerID"].as_str()?.trim();
                let id = row["modelID"]
                    .as_str()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .or_else(|| row["id"].as_str().map(str::trim))?;
                if provider.is_empty() || id.is_empty() {
                    return None;
                }
                let mut model = ObservedModel::new(&format!("{provider}/{id}"));
                model.context_tokens = row["limit"]["context"].as_u64();
                model.output_tokens = row["limit"]["output"].as_u64();
                Some(model)
            })
            .collect(),
    )
}
