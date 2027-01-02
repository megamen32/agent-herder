//! Present verified resets on their quota row. Keep distinct sign-ins distinct
//! when a provider cannot prove that a quota API key belongs to a reset login.
use super::limit_board;
use crate::{
    adapters::quota_providers::model_plan,
    application::limit_resets::{held, journal::Journal, manual, settings::Settings},
};
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub struct ResetBoard<'a> {
    pub journal: Option<&'a Journal>,
    pub settings: &'a Settings,
}

pub(super) fn card(board: ResetBoard<'_>, provider: &str, row: &Value, now: i64) -> Value {
    if let Some(journal) = board.journal
        && let Some((id, account)) = held::exact(journal, provider, row)
    {
        return manual::view(
            journal,
            id,
            account,
            board.settings,
            now * 1000,
            true,
            &row["windows"],
        );
    }
    json!({"unread":true,"grants":[]})
}

pub(super) fn append_unlinked(subs: &mut Vec<Value>, board: ResetBoard<'_>, now: i64) {
    let Some(journal) = board.journal else { return };
    for (id, account) in &journal.accounts {
        if subs
            .iter()
            .any(|s| s["resets"]["account"].as_str() == Some(id.as_str()))
        {
            continue;
        }
        let provider = model_plan(&format!("{}/x", account.provider));
        let Some(title) = limit_board::title(provider) else {
            continue;
        };
        let resets = manual::view(
            journal,
            id,
            account,
            board.settings,
            now * 1000,
            true,
            &Value::Null,
        );
        if !resets["grants"]
            .as_array()
            .is_some_and(|grants| !grants.is_empty())
        {
            continue;
        }
        subs.push(
            json!({"id":format!("reset-{id}"),"title":title,"account":account.label,
            "known":false,"windows":[],"resets":resets,
            "reason":"Этот вход не связан с показаниями лимитов подписки"}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::limit_resets::{journal::Account, Reset};

    #[test]
    fn only_a_proven_identity_gets_an_action_on_the_quota_row() {
        let mut journal = Journal::default();
        journal.accounts.insert(
            "zai-123".into(),
            Account {
                provider: "zai".into(),
                resets: vec![Reset {
                    id: "card".into(),
                    window: "weekly".into(),
                    left: 1,
                    expires_at_ms: Some(200_000),
                    claim: Value::Null,
                }],
                ..Account::default()
            },
        );
        let settings = Settings::default();
        let board = ResetBoard {
            journal: Some(&journal),
            settings: &settings,
        };
        assert!(
            card(board, "glm", &json!({"backend_id":"key-123"}), 10)["grants"][0]["token"]
                .is_string()
        );
        assert_eq!(
            card(board, "glm", &json!({"backend_id":"key-other"}), 10)["unread"],
            true
        );
        let mut subs = vec![];
        append_unlinked(&mut subs, board, 10);
        assert!(subs[0]["resets"]["grants"][0]["token"].is_string());
        append_unlinked(&mut subs, board, 10);
        assert_eq!(subs.len(), 1);
    }
}
