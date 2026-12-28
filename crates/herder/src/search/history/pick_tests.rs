use super::*;

fn entry(session: &str, at_ms: i64, role: &str, text: &str) -> Entry {
    Entry { session: session.into(), at_ms, role: role.into(), text: text.into() }
}

fn day() -> Vec<Entry> {
    vec![
        entry("b", 30, "assistant", "Готово: Webmin закрыт"),
        entry("b", 20, TOOL, r#"bash {"command":"ufw deny 10000"}"#),
        entry("b", 10, "user", "закрой порт webmin"),
        entry("a", 25, "user", "почини сборку"),
        entry("a", 26, "assistant", "сборка зелёная"),
    ]
}

fn names(query: &str) -> Vec<String> {
    pick(&day(), Query::parse(query).as_ref()).into_iter().map(|found| found.session).collect()
}

#[test]
fn table_which_sessions_answer() {
    for (query, expected) in [
        ("", vec!["b", "a"]),
        ("webmin", vec!["b"]),
        ("WEBMIN 10000", vec!["b"]),
        ("webmin сборку", vec![]),
        ("webmin OR сборку", vec!["b", "a"]),
        ("сборку NOT webmin", vec!["a"]),
        ("\"порт webmin\"", vec!["b"]),
        ("\"webmin порт\"", vec![]),
        ("NEAR(закрой webmin, 5)", vec!["b"]),
        ("сбор*", vec!["a"]),
        ("deny:10000", vec![]),
        ("(webmin", vec![]),
    ] {
        assert_eq!(names(query), expected, "{query}");
    }
}

#[test]
fn text_that_is_no_syntax_is_looked_for_as_it_stands() {
    let entries = [entry("a", 1, TOOL, "curl http://10.0.0.1:10000/session_login.cgi")];
    for query in ["10.0.0.1:10000", "http://10.0.0.1:10000/", "a\"b"] {
        assert_eq!(pick(&entries, Query::parse(query).as_ref()).len(), usize::from(query != "a\"b"), "{query}");
    }
}

#[test]
fn a_session_says_when_it_worked_and_shows_the_words() {
    let found = pick(&day(), Query::parse("webmin").as_ref()).remove(0);
    assert_eq!((found.first_ms, found.last_ms, found.messages, found.tools, found.matched), (10, 30, 2, 1, 2));
    assert_eq!(found.quotes.iter().map(|quote| (quote.at_ms, quote.role.as_str())).collect::<Vec<_>>(), [(10, "user"), (30, "assistant")]);
    assert!(found.quotes[0].text.contains("webmin"), "{:?}", found.quotes);
}

#[test]
fn without_a_question_a_session_is_shown_by_its_request_and_its_answer() {
    let found = pick(&day(), None).remove(0);
    assert_eq!(found.quotes.iter().map(|quote| quote.text.as_str()).collect::<Vec<_>>(), ["закрой порт webmin", "Готово: Webmin закрыт"]);
}

#[test]
fn a_secret_is_not_quoted() {
    let entries = [entry("a", 1, TOOL, "bash export password=hunter2 webmin")];
    for query in ["webmin", "hunter2"] {
        let found = pick(&entries, Query::parse(query).as_ref()).remove(0);
        assert!(!found.quotes[0].text.contains("hunter2"), "{:?}", found.quotes);
    }
}

#[test]
fn table_how_many_sessions_are_answered() {
    for (query, limit, expected) in [
        ("webmin", None, Ok(12)),
        (" ", None, Ok(50)),
        ("webmin", Some(200), Ok(200)),
        ("", Some(0), Err("invalid_limit")),
        ("", Some(201), Err("invalid_limit")),
    ] {
        assert_eq!(result_limit(query, limit), expected);
    }
}
