use super::*;

// The nonce of a letter to a Dot stays within the 128 bytes herder() lets
// through for the longest item id (128 bytes, like any member id), with each
// suffix, and two long ids that share their start still get two nonces.
#[test]
fn a_letter_nonce_fits_for_the_longest_item_id_with_each_suffix() {
    let probe = include_str!("../../../workflows/hand-out.ts").replace(
        "export default async function main(",
        "async function mainOfTheHandOut(",
    ) + r#"
export default async function main() {
  const long = "x".repeat(128), other = "x".repeat(127) + "y", ms = 1767016000000;
  return ["", "remind", "late"].flatMap(suffix => [letterNonce(long, ms, suffix), letterNonce(other, ms, suffix)])
    .concat([letterNonce("one", ms, ""), letterNonce("one", ms, "late")]);
}
"#;
    let source = compile_workflow(&probe).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("the probe did not complete");
    };
    let nonces: Vec<&str> = value.as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    for nonce in &nonces {
        assert!(!nonce.is_empty() && nonce.len() <= 128, "{nonce} has {} bytes", nonce.len());
    }
    for pair in nonces[..6].chunks(2) {
        assert_ne!(pair[0], pair[1], "two long ids with one start get two nonces");
    }
    let distinct: std::collections::HashSet<_> = nonces[..6].iter().collect();
    assert_eq!(distinct.len(), 6, "each suffix gives its own nonce: {nonces:?}");
    assert_eq!(&nonces[6..], ["one-1767016000000", "one-1767016000000-late"], "a short id stays readable");
}
