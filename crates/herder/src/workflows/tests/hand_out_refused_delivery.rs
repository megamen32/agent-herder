use super::*;

#[test]
fn a_proven_delivery_refusal_is_unsent_but_unknown_effect_is_lost() {
    let source = include_str!("../../../workflows/hand-out.ts");
    assert!(source.contains("details?.code === \"delivery_refused\""));
    assert!(source.contains("details?.effect === \"none\""));
    assert!(source.contains("busy || refusedBeforeSend ? \"unsent\" : \"lost\""));
    assert!(source.contains("again: Math.max(0, asked - 1)"));
}
