use super::*;

#[test]
fn declarations_and_composition_keep_order_and_exact_bytes() {
    for (signature, expected) in [("tools.a(x: number): string", Some("declare var tools: { a: (x: number) => string; }")), ("invalid", None)] {
        assert_eq!(block_declaration(signature).as_deref(), expected);
    }
    let blocks = vec![BlockDefinition { name:"a".into(), signature:"tools.a(x: number): string".into(), source:"tools.a = x => x;".into() }, BlockDefinition { name:"b".into(), signature:"tools.b: number".into(), source:"tools.b = 1;".into() }];
    assert_eq!(compose_source(&blocks, "main();"), "declare var tools: { a: (x: number) => string; }\ndeclare var tools: { b: number; }\ntools.a = x => x;\ntools.b = 1;\nmain();");
    assert_eq!(compose_source(&[], "main();"), "main();");
}
