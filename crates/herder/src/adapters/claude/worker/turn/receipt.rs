//! One atomic terminal receipt per session, keyed by the admitted turn ID.
use super::*;

pub(in crate::adapters::claude::worker) const FILE: &str = "turn-result";

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Receipt {
    turn: String,
    native_id: Value,
    outcome: Outcome,
    at: String,
    reply_id: String,
}

impl Receipt {
    pub(super) fn new(
        row: &Value,
        outcome: Outcome,
        at: String,
        reply_id: String,
    ) -> io::Result<Self> {
        Ok(Self {
            turn: row["turn"]
                .as_str()
                .ok_or(io::ErrorKind::InvalidData)?
                .into(),
            native_id: row["nativeId"].clone(),
            outcome,
            at,
            reply_id,
        })
    }

    pub(super) fn save(&self, dir: &Path) -> io::Result<()> {
        atomic(&dir.join(FILE), &serde_json::to_value(self)?)
    }
}

pub(in crate::adapters::claude::worker) fn recover(
    dir: &Path,
    row: &Value,
) -> io::Result<Option<Value>> {
    let file = match File::open(dir.join(FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let receipt: Receipt = serde_json::from_reader(file)?;
    if row["turn"].as_str() != Some(&receipt.turn) {
        return Ok(None);
    }
    Ok(Some(apply(row.clone(), receipt)))
}

pub(super) fn apply(mut row: Value, receipt: Receipt) -> Value {
    if !receipt.native_id.is_null() {
        row["nativeId"] = receipt.native_id;
    }
    let status = match receipt.outcome {
        Outcome::Answer(text) => {
            let message = json!({"id":receipt.reply_id,"sessionId":row["info"]["id"],"role":"assistant","text":text,"timestamp":receipt.at,"endTurn":true,"completionStatus":"finished_successfully"});
            row["messages"].as_array_mut().unwrap().push(message);
            row["info"]["event"] = json!("completed");
            "idle"
        }
        other => settle(&mut row, other),
    };
    row["info"]["lastActivity"] = json!(receipt.at);
    row["info"]["nativeLastTurn"]["status"] = json!(match status {
        "idle" => "completed",
        "stopped" => "interrupted",
        other => other,
    });
    row["info"]["status"] = json!(status);
    row
}

#[test]
fn restores_answer_and_native_id_together() {
    let row = json!({"turn":"turn","info":{"id":"session","nativeLastTurn":{"turnId":"turn"}},"messages":[]});
    let receipt = Receipt::new(
        &json!({"turn":"turn","nativeId":"native-one"}),
        Outcome::Answer("answer".into()),
        "now".into(),
        "reply".into(),
    )
    .unwrap();
    let settled = apply(row, receipt);
    assert_eq!(settled["nativeId"], "native-one");
    assert_eq!(
        settled["info"]["nativeLastTurn"],
        json!({"turnId":"turn","status":"completed"})
    );
    assert_eq!(settled["messages"][0]["id"], "reply");
    assert_eq!(settled["messages"][0]["text"], "answer");
}
