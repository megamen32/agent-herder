use super::*;
use crate::application::account_use::{Name, Proxied, Request};

const MIN: i64 = 60_000;

fn sent(source: &str, session: &str, account: &str, model: &str, at: i64, input: u64) -> Request {
    Request { source: source.into(), session: session.into(), account: account.into(), model: model.into(), at_ms: at * MIN, tokens: [input, 0, 0, 0] }
}
fn seen(account: &str, client: &str, conversation: &str, model: &str, at: i64, input: u64, refused: &str) -> Proxied {
    Proxied { account: account.into(), client: client.into(), conversation: conversation.into(), model: model.into(), at_ms: at * MIN, tokens: [input, 0, 0, 0], refused: refused.into() }
}
fn session(parent: Option<&str>, directory: &str, title: &str) -> Session {
    Session { parent: parent.map(Into::into), directory: directory.into(), title: title.into() }
}

#[test]
fn worktrees_belong_to_their_project() {
    let home = Path::new("/home/u");
    for (directory, expected) in [
        ("/home/u/agents-projects/auto-gram/autogram", "auto-gram"),
        ("/home/u/worktrees/auto-gram/draft-card", "auto-gram"),
        ("/home/u/agents-projects/.worktrees/herder", "herder"),
        ("/home/u/ServersAdmin", "ServersAdmin"),
        ("/home/u/agents-projects", "agents-projects"),
        ("/home/u", "home"),
        ("/tmp/x", "tmp"),
    ] {
        assert_eq!(project(directory, home), expected, "{directory}");
    }
}

#[test]
fn the_proxy_decides_the_account_and_the_session_the_project() {
    let million = 1_000_000;
    let facts = Facts {
        requests: vec![
            // Started as a subagent; the route of today names another account.
            sent("opencode", "child", "opencode:opencodex:p4", "gpt-6.3-astra", 11, million),
            // Not in the log of the proxy though inside its time: not counted.
            sent("opencode", "lost", "opencode:opencodex:main", "gpt-6.3-astra", 12, 5),
            // Straight to the provider, past the proxy.
            sent("codex", "direct", "codex@1050", "gpt-6.2-sol", 30, million),
            sent("codex", "other", "codex@9999", "gpt-6.2-sol", 30, million),
            sent("codex", "early", "codex@1050", "gpt-6.2-sol", 1, million),
        ],
        proxied: vec![
            seen("maha", "opencode", "c1", "gpt-6.3-astra", 10, million, ""),
            seen("maha", "opencode", "c1", "gpt-6.3-astra", 13, 0, "cyber_policy"),
            seen("maha", "traz", "", "gpt-6-luna", 14, million, ""),
            seen("pro100", "opencode", "c2", "gpt-6.3-astra", 15, million, ""),
        ],
        names: vec![
            Name { name: "maha".into(), label: "main".into(), reset_at: 1050 },
            Name { name: "pro100".into(), label: "p4".into(), reset_at: 2000 },
        ],
        sessions: [
            ("parent", session(None, "/home/u/agents-projects/auto-gram", "Lead")),
            ("child", session(Some("parent"), "/home/u/worktrees/auto-gram/x", "Worker")),
            ("direct", session(None, "/home/u/apps/vpn", "")),
        ]
        .map(|(id, s)| (id.to_owned(), s))
        .into(),
    };
    let ask = Ask { account: "maha", from_ms: 5 * MIN, now_ms: 40 * MIN, home: Path::new("/home/u"), plan_size: Some(20.) };
    let price = |model: &str| match model {
        "gpt-6.3-astra" => Some([22.1, 0., 0., 0.]),
        "gpt-6.2-sol" => Some([5.15, 0., 0., 0.]),
        _ => None,
    };
    let limit = Limit { used_percent: 12., reset_at: 604_800, period_s: 604_800, plan: "pro".into(), seen_ms: 0 };
    let out = report(&facts, &ask, Some(&limit), price);

    assert_eq!(out["counted"], json!({"percentOfWeek":1.5,"apiUsd":27.25,"requests":3}));
    let projects: Vec<_> = out["projects"].as_array().unwrap().iter().map(|p| (p["project"].as_str().unwrap(), p["percentOfWeek"].as_f64().unwrap())).collect();
    assert_eq!(projects, [("auto-gram", 1.), ("vpn", 0.5)]);
    assert_eq!(out["projects"][0]["startedWith"], json!(["opencode"]));
    assert_eq!((&out["sessions"][0]["session"], &out["sessions"][0]["title"]), (&json!("parent"), &json!("Lead")));
    assert_eq!(out["sessionsTotal"], 2);
    assert_eq!(out["withoutSession"][0]["startedWith"], json!(["client traz"]));
    assert_eq!((&out["refused"][0]["code"], &out["refused"][0]["times"], &out["refused"][0]["title"]), (&json!("cyber_policy"), &json!(1), &json!("Lead")));
    assert_eq!(out["limit"]["usedPercent"], 12.);
    assert!(out["notes"].to_string().contains("gpt-6-luna"));

    // A plan of a quarter of the size: the same tokens take four times the share.
    let small = report(&facts, &Ask { account: "pro100", plan_size: Some(5.), ..ask }, None, price);
    assert_eq!((&small["counted"]["percentOfWeek"], &small["limit"]), (&json!(4.), &Value::Null));
    let unknown = report(&facts, &Ask { account: "pro100", plan_size: None, ..ask }, None, price);
    assert!(unknown["counted"].get("percentOfWeek").is_none());
}

#[test]
fn a_brief_keeps_the_ten_largest_and_says_how_many_there_are() {
    let rows = |n: usize| (0..n).map(|i| json!({"project":format!("p{i}")})).collect::<Vec<_>>();
    let full = json!({"account":"maha","limit":{"usedPercent":15},"projects":rows(12),"sessions":rows(25),"sessionsTotal":207,"refused":[],"notes":["n"]});
    let brief = brief(&full);
    assert_eq!((&brief["projects"], &brief["projectsTotal"]), (&json!(rows(10)), &json!(12)));
    assert_eq!((&brief["sessions"], &brief["sessionsTotal"]), (&json!(rows(10)), &json!(207)));
    assert_eq!((&brief["limit"], &brief["notes"]), (&full["limit"], &full["notes"]));
}
