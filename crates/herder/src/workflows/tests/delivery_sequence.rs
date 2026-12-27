use super::*;

/// A fake history advances only when a distinct delivery was accepted, never on a read.
pub(super) struct DeliveryBoundCompletion {
    pub(super) requests: Arc<Mutex<Vec<Value>>>,
    pub(super) answers: Vec<String>,
    pub(super) refuses_correction: bool,
}
impl WorkflowCompletionReader for DeliveryBoundCompletion {
    fn completion(&self, _: &str, last: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        let requests = self.requests.lock().unwrap();
        let mut keys = std::collections::BTreeSet::new();
        for row in requests.iter().filter(|row| row["kind"] == "deliver") {
            if let Some(key) = row["request_key"].as_str()
                && !(self.refuses_correction && key.ends_with(":schema:1")) {
                keys.insert(key);
            }
        }
        let Some(index) = keys.len().checked_sub(1) else { return Ok(None) };
        let id = format!("fixture-answer-{index}");
        Ok(take_unseen_completion(last, &id, self.answers.get(index).cloned()))
    }
}

#[test]
fn repeated_reads_and_refused_corrections_do_not_advance_the_history() {
    let events = Arc::new(Mutex::new(vec![json!({"kind":"deliver","request_key":"first"})]));
    let reader = DeliveryBoundCompletion { requests: events.clone(), answers: vec!["wrong".into(),"right".into()], refuses_correction: true };
    let read = |last| reader.completion("native", last).unwrap();
    let first = read(None).unwrap();
    assert_eq!(read(None), Some(first.clone()));
    assert_eq!(read(Some(&first.message_id)), None);
    events.lock().unwrap().extend([json!({"kind":"deliver","request_key":"first"}),
        json!({"kind":"deliver","request_key":"first:schema:1"})]);
    assert_eq!(read(None), Some(first.clone()));
    events.lock().unwrap().push(json!({"kind":"deliver","request_key":"fallback"}));
    assert_eq!(read(Some(&first.message_id)).unwrap().text, "right");
}
