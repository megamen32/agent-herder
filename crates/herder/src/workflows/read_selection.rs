use serde_json::Value;

/// Project a successful Herder read before it enters the replay journal.
/// Missing object fields stay missing; a changed shape remains visible as null.
pub(super) fn select_result(value: Value, selection: &Value) -> Value {
    match (value, selection) {
        (value, Value::Bool(true)) => value,
        (Value::Object(mut object), Value::Object(fields)) => Value::Object(
            fields.iter().filter_map(|(name, spec)| {
                object.remove(name).map(|child| (name.clone(), select_result(child, spec)))
            }).collect(),
        ),
        (Value::Array(items), Value::Array(spec)) if spec.len() == 1 => {
            Value::Array(items.into_iter().map(|item| select_result(item, &spec[0])).collect())
        }
        _ => Value::Null,
    }
}

#[test]
fn selection_keeps_only_requested_fields_and_preserves_array_order() {
    use serde_json::json;
    let input = json!({"tasks":[{"id":"a","body":"large"},{"id":"b","state":"done"}],"pages":2,"body":"large"});
    assert_eq!(
        select_result(input.clone(), &json!({"tasks":[{"id":true,"state":true}],"pages":true,"absent":true})),
        json!({"tasks":[{"id":"a"},{"id":"b","state":"done"}],"pages":2}),
    );
    assert_eq!(select_result(input.clone(), &json!({})), json!({}));
    assert_eq!(select_result(input.clone(), &json!(true)), input);
    assert_eq!(select_result(json!({"tasks":{}}), &json!({"tasks":[{"id":true}]})), json!({"tasks":null}));
}
