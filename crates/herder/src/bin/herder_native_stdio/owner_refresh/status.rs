//! Pure: the status document `<list>.status.json` describes every seat of the process.
use super::{plan::Runner, reload::Unread};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Current,
    Updating,
    Waiting,
    Failed,
    NeedsRestart,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Updating => "updating",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
            Self::NeedsRestart => "needs_restart",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub instance: String,
    pub executable: String,
    /// What can be done to the runner without a restart. None for an owner that is not up yet.
    pub runner: Option<Runner>,
    pub state: State,
    pub reason: Option<String>,
    pub at_ms: u64,
}

/// Pure: the whole document. Rows keep the order they are given in. `unread` are the listed
/// profiles that could not be read, by path: their instance may be unknown.
pub fn document(rows: &[Row], unread: &[(PathBuf, Unread)]) -> Value {
    let instances: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut value = json!({
                "instance": row.instance,
                "executable": row.executable,
                "state": row.state.as_str(),
                "at_ms": row.at_ms,
            });
            if let Some(runner) = row.runner {
                value["runner"] = json!(runner.as_str());
            }
            if let Some(reason) = &row.reason {
                value["reason"] = json!(reason);
            }
            value
        })
        .collect();
    let mut document = json!({"version": 1, "instances": instances});
    if !unread.is_empty() {
        document["unread"] = unread
            .iter()
            .map(|(path, why)| json!({"profile": path, "reason": why.reason()}))
            .collect();
    }
    document
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: State, reason: Option<&str>) -> Row {
        Row {
            instance: "a".into(),
            executable: "/r/v2".into(),
            runner: reason.map(|_| Runner::Swappable),
            state,
            reason: reason.map(str::to_owned),
            at_ms: 7,
        }
    }

    #[test]
    fn state_names() {
        let cases = [
            (State::Current, "current"),
            (State::Updating, "updating"),
            (State::Waiting, "waiting"),
            (State::Failed, "failed"),
            (State::NeedsRestart, "needs_restart"),
        ];
        for (state, want) in cases {
            assert_eq!(state.as_str(), want);
        }
    }

    #[test]
    fn document_shape_and_reason() {
        let cases = vec![
            ("no reason", vec![row(State::Current, None)], json!({"version":1,"instances":[{"instance":"a","executable":"/r/v2","state":"current","at_ms":7}]})),
            ("with reason", vec![row(State::Failed, Some("boom"))], json!({"version":1,"instances":[{"instance":"a","executable":"/r/v2","runner":"swappable","state":"failed","reason":"boom","at_ms":7}]})),
            ("empty", vec![], json!({"version":1,"instances":[]})),
        ];
        for (name, rows, want) in cases {
            assert_eq!(document(&rows, &[]), want, "{name}");
        }
        let unread = [(PathBuf::from("/l/a.json"), Unread::Failed("denied".into()))];
        assert_eq!(
            document(&[], &unread),
            json!({"version":1,"instances":[],"unread":[{"profile":"/l/a.json","reason":"denied"}]})
        );
    }
}
