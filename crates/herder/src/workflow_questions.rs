use super::{JobRecord, JobState, Value};

pub(super) fn pending_matches(job: &JobRecord, key: &str, expected: &Value) -> bool {
    job.result.as_ref().is_some_and(|result| {
        result["pending"]
            .as_array()
            .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
            && result["dispatch"][key]["native_session_id"] == expected["native_session_id"]
            && result["dispatch"][key]["session_ref"] == expected["session_ref"]
            && result["journal"].get(key).is_none()
    })
}

// A sibling can advance the guest between claim, delivery and receipt. Its
// Running state does not revoke this pending question or its delivery key.
pub(super) fn current(job: &JobRecord, key: &str, expected: &Value) -> bool {
    matches!(job.state, JobState::Waiting | JobState::Running)
        && pending_matches(job, key, expected)
        && job.result.as_ref().is_some_and(|result| {
            let dispatch = &result["dispatch"][key];
            dispatch["delivery_key"] == expected["delivery_key"]
                && dispatch["question"]["id"].is_string()
                && dispatch["question"]["id"] == expected["question"]["id"]
                && dispatch["question"]["state"] == expected["question"]["state"]
        })
}

fn sequence(question: &Value) -> Option<u64> {
    question["id"].as_str()?.strip_prefix('q')?.parse().ok()
}

// Parallel asks can report questions in the opposite order to pending calls.
pub(super) fn next(job: &JobRecord, key: &str, expected: &Value) -> bool {
    if job.state != JobState::Waiting || !current(job, key, expected) {
        return false;
    }
    let result = job.result.as_ref().unwrap();
    let question = &expected["question"];
    result["dispatch"][key]["question"] == *question
        && !result["pending"].as_array().unwrap().iter().any(|call| {
            let Some(other) = call["key"].as_str() else {
                return false;
            };
            let earlier = &result["dispatch"][other]["question"];
            earlier["state"] == "leader" && sequence(earlier) < sequence(question)
        })
}
