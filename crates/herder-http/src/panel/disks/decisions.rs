//! Review metadata, never an execution request or proof of authorization to move files.
use super::{local_path, MAC, SERVER};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const MAX_DECISIONS: usize = 50;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Keep,
    Remove,
    Move,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    pub(super) path: String,
    pub(super) action: Action,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    pub(super) host: String,
    pub(super) id: String,
    pub(super) decisions: Vec<Decision>,
}

pub(super) fn valid_host(host: &str) -> bool {
    matches!(host, SERVER | MAC)
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
            }
        })
}

pub(super) fn valid(batch: &Batch) -> bool {
    let mut paths = BTreeSet::new();
    valid_host(&batch.host)
        && valid_id(&batch.id)
        && (1..=MAX_DECISIONS).contains(&batch.decisions.len())
        && batch.decisions.iter().all(|decision| {
            decision.path != "/" && local_path(&decision.path) && paths.insert(&decision.path)
        })
}

pub(super) fn key(host: &str, id: &str) -> String {
    format!("batch:{host}:{id}")
}

pub(super) fn write_args(namespace: &str, batch: &Batch) -> Value {
    // All decisions land in one revision-checked store write, or none do. A
    // repeated request with the same id cannot append or overwrite a batch.
    json!({"name":namespace,"key":key(&batch.host, &batch.id),"value":batch,"revision":0})
}

pub(super) fn from_row(row: &Value, host: &str) -> Option<Batch> {
    if row["secret"] == true {
        return None;
    }
    let batch = serde_json::from_value::<Batch>(row["value"].clone()).ok()?;
    (batch.host == host && valid(&batch) && row["key"] == key(&batch.host, &batch.id))
        .then_some(batch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_batch_shape_before_store_and_identifies_an_exact_receipt() {
        let batch = Batch {
            host: SERVER.into(),
            id: "01234567-89ab-4cde-8f01-23456789abcd".into(),
            decisions: vec![Decision {
                path: "/fixture/old".into(),
                action: Action::Remove,
            }],
        };
        assert!(valid_host(MAC));
        assert!(!valid_host("*"));
        assert!(!valid_id(".."));
        assert!(valid(&batch));
        let args = write_args("disk-review", &batch);
        assert_eq!(args["key"], format!("batch:{SERVER}:{}", batch.id));
        assert_eq!(args["revision"], 0);
        let mut row = json!({"key":args["key"],"value":args["value"]});
        assert_eq!(from_row(&row, SERVER), Some(batch.clone()));
        assert_eq!(from_row(&row, MAC), None);
        row["secret"] = json!(true);
        assert_eq!(from_row(&row, SERVER), None);
        row["secret"] = json!(false);
        row["key"] = json!("proposal:fake");
        assert_eq!(from_row(&row, SERVER), None);
        for paths in [vec![], vec!["/"], vec!["/foo/../x"], vec!["/foo", "/foo"]] {
            let decisions = paths
                .into_iter()
                .map(|path| Decision {
                    path: path.into(),
                    action: Action::Keep,
                })
                .collect();
            assert!(!valid(&Batch {
                decisions,
                ..batch.clone()
            }));
        }
    }
}
