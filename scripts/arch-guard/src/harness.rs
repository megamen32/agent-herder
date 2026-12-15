use proc_macro2::{TokenStream, TokenTree};
use syn::{
    Attribute, LitStr,
    visit::{self, Visit},
};

fn test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().segments.last().is_some_and(|s| s.ident == "test")
            || (a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test"))
    })
}

#[derive(Default)]
struct Names(std::collections::BTreeSet<usize>);
impl Names {
    fn tokens(&mut self, tokens: TokenStream) {
        for t in tokens {
            match t {
                TokenTree::Group(g) => self.tokens(g.stream()),
                TokenTree::Literal(l) => {
                    if let Ok(s) = syn::parse2::<LitStr>(TokenTree::Literal(l).into()) {
                        self.visit_lit_str(&s);
                    }
                }
                _ => (),
            }
        }
    }
}
impl<'ast> Visit<'ast> for Names {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test(&m.attrs) {
            visit::visit_item_mod(self, m)
        }
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if !test(&f.attrs) {
            visit::visit_item_fn(self, f)
        }
    }
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        self.tokens(m.tokens.clone())
    }
    fn visit_lit_str(&mut self, s: &'ast LitStr) {
        if matches!(
            s.value().as_str(),
            "codex"
                | "chatgpt"
                | "claude"
                | "opencode"
                | "zcode"
                | "hermes"
                | "minimax"
                | "qoder"
                | "zai"
                | "deepseek"
                | "acp"
        ) {
            self.0.insert(s.span().start().line);
        }
    }
}

pub fn check(path: &str, source: &str, config: &str) -> syn::Result<Vec<String>> {
    let Some(file) = path.strip_prefix("crates/herder/src/") else {
        return Ok(vec![]);
    };
    if !file.ends_with(".rs")
        || file.starts_with("adapters/")
        || file
            .split('/')
            .any(|s| s == "tests" || s == "tests.rs" || s.ends_with("_tests.rs"))
    {
        return Ok(vec![]);
    }
    let ast = syn::parse_file(source)?;
    let mut names = Names::default();
    if !test(&ast.attrs) {
        names.visit_file(&ast);
    }
    let lines: Vec<_> = source.lines().collect();
    Ok(names.0.into_iter().filter_map(|n| {
        let key = format!("# data {file}: {}",lines[n-1].trim());
        (!config.lines().any(|l| l==key)).then(|| format!("{path}:{n}: используй capability адаптера, см. docs/plans/harness-capabilities/design.md\n{key}"))
    }).collect())
}

#[test]
fn data_exception_does_not_exempt_decisions_in_same_file() {
    let src = "const DEFAULT: &str = \"claude\";\nfn f(x:&str)->bool { x !=\n r#\"claude\"# }";
    let errors = check(
        "crates/herder/src/config.rs",
        src,
        "# data config.rs: const DEFAULT: &str = \"claude\";",
    )
    .unwrap();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("config.rs:3: используй capability адаптера"));
}

#[test]
fn names_in_core_only() {
    let src = r#"fn f(x:&str) {
        if x == "hermes" {}
        match x { "codex" => (), _ => () }
        matches!(x, "zai" | "acp");
    }
    #[cfg(test)] mod checks {const NAME:&str="claude";}
    #[tokio::test] async fn t(){assert_eq!(x,"chatgpt");}"#;
    for (file, count) in [
        ("application/a.rs", 3),
        ("adapters/a.rs", 0),
        ("a/tests.rs", 0),
    ] {
        assert_eq!(
            check(&format!("crates/herder/src/{file}"), src, "")
                .unwrap()
                .len(),
            count
        );
    }
}
