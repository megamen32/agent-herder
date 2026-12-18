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

#[test]
fn identifier_validation_preserves_existing_boundaries() {
    for (name, expected) in [("abc", true), ("_x2", true), ("$x", true), ("2x", false), ("x-y", false), ("", true)] {
        assert_eq!(is_identifier(name), expected, "{name}");
    }
}

#[test]
fn builtin_block_factories_preserve_names_and_declarations() {
    for (block, name, signature) in [
        (github_wait_ci(), "github.waitCI", "github.waitCI(owner: string, repo: string, runId: number): Promise<object>"),
        (resource_wait(), "resource.wait", "resource.wait(target: string, uri: string): Promise<any>"),
        (bezbrowser_wait_inbox(), "bezbrowser.waitInbox", "bezbrowser.waitInbox(target: string, browserId: string): Promise<any>"),
    ] {
        assert_eq!(block.name, name);
        assert_eq!(block.signature, signature);
        assert!(!block.source.is_empty());
        assert!(block_declaration(&block.signature).is_some());
    }
}
