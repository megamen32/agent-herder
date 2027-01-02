use super::super::model_results::{session_costs, Dispatch};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) struct Costs<'a> {
    totals: BTreeMap<String, f64>,
    opencode: BTreeMap<&'a str, &'a serde_json::Map<String, Value>>,
}

impl<'a> Costs<'a> {
    pub(super) fn from(report: &'a Value) -> Self {
        let opencode = report["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|job| job["branches"].as_array().into_iter().flatten())
            .filter_map(|branch| {
                let session = branch["session"]
                    .as_str()
                    .filter(|id| id.starts_with("ses_"))?;
                Some((session, branch["models"].as_object()?))
            })
            .collect();
        Self {
            totals: session_costs(report),
            opencode,
        }
    }

    /// Older runs had only the requested model. Use the priced history when
    /// it names one actual model; do not guess for chats with mixed evidence.
    pub(super) fn attribute_legacy_ask(&self, ask: &mut Dispatch) {
        if ask.actual_model.is_some() {
            return;
        }
        let Some(models) = ask.session.as_deref().and_then(|id| self.opencode.get(id)) else {
            return;
        };
        ask.actual_model = match models.len() {
            1 => models.keys().next().cloned(),
            2.. => Some("OpenCode (несколько моделей)".into()),
            _ => None,
        };
    }

    pub(super) fn price(&self, session: &str, model: &str, canonical: &str) -> Option<f64> {
        if let Some(models) = self.opencode.get(session) {
            let amount = models.get(model).or_else(|| models.get(canonical))?;
            return (amount["unpriced"] != true)
                .then(|| amount["apiUsd"].as_f64())
                .flatten();
        }
        self.totals.get(session).copied()
    }
}

#[test]
fn recorded_glm_calls_are_never_charged_at_deepseek_in_the_model_table() {
    use super::super::{
        channel::Size,
        model_results::{attempts, dispatches, table_with_costs, Sized},
    };
    use serde_json::json;

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/opencode-runner/model-switched.json"
    ))
    .unwrap();
    let audit = &fixture["data"][1];
    let model = |key: &str| {
        format!(
            "{}/{}",
            audit[key]["providerID"].as_str().unwrap(),
            audit[key]["id"].as_str().unwrap()
        )
    };
    let (asked, actual) = (model("previous"), model("model"));
    let session = audit["sessionID"].as_str().unwrap();
    let mut asks = dispatches(
        "run",
        &json!({
            "dispatch":{"ask":{"hand_out_item":["agent-herder","example"],"dispatched_at":1,"model":asked,"native_session_id":session}},
            "journal":{"ask":{"ok":true,"value":{"outcome":"done"}}}
        }),
        None,
        true,
    );
    let report = json!({"jobs":[{"branches":[
        {"session": session, "models":{ (actual.clone()): {"apiUsd":0.51,"unpriced":false} }}
    ]}]});
    let costs = Costs::from(&report);
    assert_eq!(costs.price(session, &asked, &asked), None);
    costs.attribute_legacy_ask(&mut asks[0]);
    let sizes = [Sized { kind: Default::default(),
        topic: "agent-herder".into(),
        item: "example".into(),
        size: Size::S,
        at_ms: 0,
    }];
    let rows = attempts(&asks, &sizes);
    let cells = table_with_costs(&rows, |session, model| costs.price(session, model, model)).cells;
    assert_eq!(cells.len(), 1);
    assert_eq!(
        (cells[0].model.as_str(), cells[0].usd),
        (actual.as_str(), Some(0.51))
    );
}
