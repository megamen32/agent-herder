use super::*;
use crate::domain::extension_change::{ExtensionAction, McpServer};
use serde_json::json;

const URL: &str = "https://mcp.example.com/mcp";

fn change(server: Option<McpServer>) -> ExtensionChange {
    ExtensionChange {
        change: ExtensionAction::Add,
        kind: ExtensionKind::Mcp,
        name: "docs".into(),
        project: None,
        server,
        content: None,
        force: false,
    }
}

fn answer(complete: bool) -> Value {
    let plugin = |id: &str, name: &str, enabled: bool, installed: bool| {
        json!({"id":id,"name":name,"app":"asdk_app_1","enabled":enabled,"installed":installed})
    };
    json!({"complete":complete,"plugins":[
        plugin("plugin_asdk_app_1", "docs", true, true), plugin("plugin_asdk_app_2", "twice", true, false),
        plugin("plugin_asdk_app_3", "twice", false, true)]})
}

#[test]
fn the_form_takes_an_address_and_nothing_else() {
    let server = |url: Option<&str>| McpServer { url: url.map(str::to_owned), ..Default::default() };
    let headers = McpServer { headers: [("A".to_owned(), "b".to_owned())].into(), ..server(Some(URL)) };
    for (server, expected) in [
        (Some(server(Some(URL))), Ok(URL)),
        (None, Err("server_required")),
        (Some(server(None)), Err("only_url_servers_supported")),
        (Some(headers), Err("headers_not_supported")),
        (Some(server(Some("https://"))), Err("server_needs_url_or_command")),
    ] {
        assert_eq!(server_url(&change(server)), expected);
    }
}

#[test]
fn a_step_without_its_control_names_the_part_of_the_page() {
    assert_eq!(seen(json!({"pressed":true})), Ok(json!({"pressed":true})));
    for (missing, code) in [
        ("plugin_list", "chatgpt_plugin_list_not_loaded"),
        ("plugin_page", "chatgpt_plugin_page_not_loaded"),
        ("delete_item", "chatgpt_plugin_menu_not_recognized"),
        ("delete_question", "chatgpt_delete_question_not_recognized"),
        ("custom_mcp_item", "chatgpt_add_menu_not_recognized"),
        ("connect_button", "chatgpt_connect_button_not_found"),
        ("risk_checkbox", "chatgpt_mcp_form_not_recognized"),
    ] {
        assert_eq!(seen(json!({"missing":missing})), Err(code), "{missing}");
    }
}

#[test]
fn a_listing_with_an_odd_id_is_not_used() {
    assert_eq!(listing(answer(true)).unwrap().plugins.len(), 3);
    for id in ["", "../settings", "a/b", "a?b"] {
        let mut odd = answer(true);
        odd["plugins"][0]["id"] = json!(id);
        assert_eq!(listing(odd), None, "{id:?}");
    }
    assert_eq!(listing(json!({"plugins":[]})), None);
    assert_eq!(plugin_path("plugin_1"), "/plugins/plugin_1");
}

#[test]
fn only_one_exact_name_is_found() {
    let whole = listing(answer(true)).unwrap();
    assert_eq!(named(&whole, "docs").unwrap().unwrap().id, "plugin_asdk_app_1");
    assert_eq!(named(&whole, "Docs"), Ok(None));
    assert_eq!(named(&whole, "twice"), Err("name_is_not_unique"));
    let cut = listing(answer(false)).unwrap();
    for name in ["docs", "other"] {
        assert_eq!(named(&cut, name), Err("chatgpt_plugin_list_is_not_complete"));
    }
}

#[test]
fn enable_can_only_use_a_recognized_saved_app() {
    let list = listing(answer(true)).unwrap();
    let app = named(&list, "docs").unwrap().unwrap();
    let disabled = Plugin { enabled: false, ..app.clone() };
    let unrecognized = Plugin { app: None, ..app.clone() };
    for (app, expected) in [
        (Some(app), Ok(app)),
        (None, Err("not_found_in_scope")),
        (Some(&disabled), Err("chatgpt_saved_app_disabled")),
        (Some(&unrecognized), Err("chatgpt_saved_app_not_recognized")),
    ] {
        assert_eq!(saved_app(app), expected);
    }
}

#[test]
fn saved_account_link_is_reused_and_only_a_visible_connect_control_is_used() {
    use SavedConnection::{Connect, Report};
    use ExtensionOutcome::{NotConfirmed, NotConnected, Working};
    for (links, connect, expected) in [
        (json!(["ACTIVE"]), false, Report(Working)),
        (json!(["ACTIVE"]), true, Report(Working)),
        (json!([]), true, Connect),
        (json!([]), false, Report(NotConnected)),
        (json!(["EXPIRED"]), true, Connect),
        (json!(null), false, Report(NotConfirmed)),
        (json!(null), true, Report(NotConfirmed)),
    ] {
        // App-page observations never need to include the server's URL for enable.
        let page: AppPage = serde_json::from_value(json!({"links": links, "connect": connect})).unwrap();
        assert_eq!(saved_connection(&page), expected);
    }
}

#[test]
fn the_connection_receipt_counts_the_effect_and_pins_the_saved_app() {
    let list = listing(answer(true)).unwrap();
    let app = named(&list, "docs").unwrap().unwrap();
    let replacement = Plugin { id: "another".into(), ..app.clone() };
    let new_connector = Plugin { app: Some("asdk_app_2".into()), ..app.clone() };
    for (effect, without_link, with_link, accepts_replacement) in [
        (ConnectEffect::Created, true, true, true),
        (ConnectEffect::Existing, false, false, true),
        (ConnectEffect::Saved(app), false, true, false),
    ] {
        assert_eq!(effect.changed(false), without_link);
        assert_eq!(effect.changed(true), with_link);
        assert!(effect.accepts(app));
        assert_eq!(effect.accepts(&replacement), accepts_replacement);
        assert_eq!(effect.accepts(&new_connector), accepts_replacement);
    }
}

#[test]
fn only_a_whole_list_proves_a_deletion() {
    for (complete, id, expected) in [
        (true, "plugin_asdk_app_9", true),
        (true, "plugin_asdk_app_1", false),
        (false, "plugin_asdk_app_9", false),
    ] {
        assert_eq!(gone(&listing(answer(complete)).unwrap(), id), expected, "{complete} {id}");
    }
}

#[test]
fn rows_say_what_the_list_shows() {
    let rows = rows(&listing(answer(true)).unwrap());
    let statuses: Vec<_> = rows.iter().map(|row| (row.name.as_str(), row.status.as_str())).collect();
    assert_eq!(statuses, [("docs", "installed"), ("twice", "not_installed"), ("twice", "disabled")]);
    assert!(rows.iter().all(|row| row.scope == ExtensionScope::Global && row.transport.as_deref() == Some("http")));
}

#[test]
fn a_taken_name_is_replaced_only_by_force() {
    let page = |url: Option<&str>| AppPage { url: url.map(str::to_owned), ..Default::default() };
    for (shown, force, expected) in [
        (Some(URL), false, Ok(Existing::Same)),
        (Some("https://MCP.example.com:443/mcp"), true, Ok(Existing::Same)),
        (Some("https://other.example.com/mcp"), false, Err("name_taken")),
        (Some("https://other.example.com/mcp"), true, Ok(Existing::Replace)),
        (None, false, Err("name_taken_by_an_unread_server")),
        (None, true, Ok(Existing::Replace)),
    ] {
        assert_eq!(existing(&page(shown), URL, force), expected, "{shown:?} {force}");
    }
}

#[test]
fn an_active_login_is_a_connection() {
    let page = |links: Option<&[&str]>, connect| AppPage {
        url: None,
        links: links.map(|links| links.iter().map(|&state| state.to_owned()).collect()),
        connect,
    };
    for (links, connect, expected) in [
        (Some(&["EXPIRED", "ACTIVE"][..]), true, Some(true)),
        (Some(&["EXPIRED"][..]), false, Some(false)),
        (Some(&[][..]), false, Some(false)),
        (None, true, Some(false)),
        (None, false, None),
    ] {
        assert_eq!(connected(&page(links, connect)), expected, "{links:?} {connect}");
    }
}

#[test]
fn a_login_page_is_named_without_its_query() {
    for (href, expected) in [
        ("https://chatgpt.com/plugins", Place::ChatGpt),
        ("https://chatgpt.com/connector/oauth/abc?code=secret", Place::Between),
        ("", Place::Between),
        ("about:blank", Place::Between),
        ("chrome-error://chromewebdata/", Place::Between),
        ("https://u:p@mcp.example.com/oauth/authorize?state=secret#x", Place::Login("https://mcp.example.com/oauth/authorize".into())),
        ("https://chatgpt.com.example.com/login", Place::Login("https://chatgpt.com.example.com/login".into())),
    ] {
        assert_eq!(place(href), expected, "{href}");
    }
}

#[test]
fn a_receipt_that_waits_for_a_login_names_the_tab() {
    let waiting = json!(login_receipt(true, "https://mcp.example.com/login".into(), "browser", "bezbrowser-tab-104"));
    assert_eq!(waiting, json!({"outcome":"needs_login","changed":true,"scope":"global",
        "login":{"url":"https://mcp.example.com/login","browserId":"browser","tabId":104}}));
    assert!(login_receipt(true, "u".into(), "b", "odd").login.is_none());
    assert_eq!(receipt(ExtensionOutcome::Removed, false).login, None);
}

#[test]
fn a_refusal_is_one_line_of_the_provider() {
    assert_eq!(refusal_text(&json!({"error":"Unsafe\n URL","status":400})), "Unsafe URL");
    assert_eq!(refusal_text(&json!({"error":null,"status":502})), "ChatGPT answered with status 502");
}

#[test]
fn a_submitted_form_is_judged_by_the_answers_of_the_site() {
    let refused = |text: &str| Submitted::Refused(text.into());
    for (created, discovered, expected) in [
        (json!({"ok":true,"status":200}), json!({"ok":true,"status":200}), Submitted::Created { connect: true }),
        (json!({"ok":false,"status":400,"error":"Unsafe"}), Value::Null, refused("Unsafe")),
        // The request broke off: the app may exist.
        (json!({"ok":false,"status":0}), Value::Null, Submitted::Unanswered),
        (Value::Null, json!({"ok":false,"status":404}), Submitted::WithoutLogin),
        (Value::Null, json!({"ok":false,"status":502}), refused("ChatGPT answered with status 502")),
        (Value::Null, json!({"ok":true,"status":200}), Submitted::Waiting),
        (Value::Null, Value::Null, Submitted::Waiting),
    ] {
        let answer = json!({"created":created,"discovered":discovered,"connect":true});
        assert_eq!(submitted(&answer), expected, "{answer}");
    }
}
