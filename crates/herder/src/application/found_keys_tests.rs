use super::*;

// Made-up keys of real shapes, put together here so that no scanner takes this
// file for a leak.
const PART: &str = "Zk3vQ8mT1xRb7Lw5NcJ2hYp9Gd4SfUe6AaOiKqWt";
const HEX: &str = "9f3ac17be04d5826f1b7c93ad20e648b";

pub(crate) fn api_key() -> String {
    format!("sk-{PART}")
}

pub(crate) fn pem() -> String {
    format!(
        "-----BEGIN OPENSSH {0}-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtz\n\
         c2gtZWQyNTUxOQAAACBqT7xR2wLk9VnMp4ZyHs8QdCfE1uJgXoWbNaY5t3KrIgAA\nAJi0Vh2XtF==\n-----END OPENSSH {0}-----",
        "PRIVATE KEY"
    )
}

fn hidden(text: &str) -> String {
    hide(text, &mut |kind, _| Some(format!("[{kind}]")))
}

#[test]
fn hides_the_shapes_in_every_place() {
    let keys = [
        ("api-key", api_key()),
        (
            "anthropic-key",
            format!("sk-{}-api03-{PART}_x-{PART}", "ant"),
        ),
        ("openai-key", format!("sk-{}-{PART}{PART}", "proj")),
        ("github-token", format!("gh{}_{}", "p", &PART[..36])),
        ("telegram-token", format!("7391648205:AA{}", &PART[..33])),
        (
            "jwt",
            format!(
                "eyJ{}.eyJ{}.{PART}",
                "hbGciOiJIUzI1NiJ9", "zdWIiOiJhbGljZSJ9"
            ),
        ),
        ("private-key", pem()),
    ];
    for (kind, key) in &keys {
        assert_eq!(hidden(key), format!("[{kind}]"));
        assert_eq!(
            hidden(&format!("KEY=\"{key}\"\nNEXT=1")),
            format!("KEY=\"[{kind}]\"\nNEXT=1")
        );
        let escaped = key.replace('\n', "\\n");
        assert_eq!(
            hidden(&format!("{{\"out\":\"a\\n{escaped}\\n\"}}")),
            format!("{{\"out\":\"a\\n[{kind}]\\n\"}}")
        );
    }
    assert_eq!(
        hidden(&format!("Authorization: Bearer {PART}=")),
        "Authorization: Bearer [bearer-token]"
    );
}

#[test]
fn leaves_the_rest_visible() {
    let css = PART.to_lowercase();
    for text in [
        "4b105cb7f3ac17be04d5826f1b7c93ad20e648b1 Merge PR 95".to_owned(),
        format!("sha256:{HEX}{HEX}"),
        "3cdebbdb-d478-434b-98e5-b52c002aae05".to_owned(),
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGpPvFHbAuT1WcynhnIezxB0J8TW4mBehZs1pjm3cqsi me@host"
            .to_owned(),
        format!("export OPENAI_API_KEY=sk-{}", "x".repeat(40)),
        format!("AKIA{}", "IOSFODNN7EXAMPLE"),
        "Authorization: Bearer $GITHUB_TOKEN_FOR_CI_2026".to_owned(),
        format!("class=\"task-{css} mask-image\" /disk-{PART}"),
        format!("{}TAIL", "AKIAQ7ZK3MWX9RTL2VNB"),
        "Bearer <secret:agent-herder-mcp-token>".to_owned(),
    ] {
        assert_eq!(hidden(&text), text);
    }
}

#[test]
fn a_private_key_from_json_gets_its_lines_back() {
    let mut kept = String::new();
    hide(&pem().replace('\n', "\\n"), &mut |_, value| {
        kept = value.to_owned();
        None
    });
    assert_eq!(kept, pem());
}

#[test]
fn fills_known_marks_and_names_the_first_unknown() {
    let (text, unknown) = fill(
        "a <secret:found-api-key-00000000aa> b <secret:found-jwt-00000000bb>",
        &mut |name| name.ends_with("aa").then(|| "KEY".to_owned()),
    );
    assert_eq!(text, "a KEY b <secret:found-jwt-00000000bb>");
    assert_eq!(unknown.as_deref(), Some("found-jwt-00000000bb"));
}

#[test]
fn text_byte_mapping_preserves_native_framing() {
    assert_eq!(
        super::map_text_bytes(b"before\n\xffkey\r\n", &mut |text| text.replace("key", "mark")),
        b"before\n\xffmark\r\n",
    );
}
