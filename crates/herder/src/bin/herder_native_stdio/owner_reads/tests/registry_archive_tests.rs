use super::super::super::{registry_archive, registry_cleanup};
use super::*;

fn list(archived: Option<bool>) -> catalog::Request {
    list_at(archived, None)
}

fn list_at(archived: Option<bool>, cursor: Option<&str>) -> catalog::Request {
    catalog::Request::Sessions(catalog::Sessions::List {
        project_ref: None,
        node_ref: None,
        instance_ref: None,
        cursor: cursor.map(str::to_owned),
        scope: None,
        archived,
        parent: None,
        limit: None,
        status: None,
        panel_snapshot: false, main_session_recent: false, cost_days: None,
    })
}

/// The registry record of `reference` was created `hours` ago.
fn aged(f: &Fixture, reference: &str, hours: i64) {
    let db = Connection::open(&f.policy.db).unwrap();
    db.create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8,
        |_| Ok(3),
    )
    .unwrap();
    let at = (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
    db.execute(
        "UPDATE lineage SET created_at=?1 WHERE session_ref=?2",
        params![at, reference],
    )
    .unwrap();
}

/// The browser adapter's rows: an unconfirmed draft has no activity and no route.
fn drafts(now: i64) -> impl Fn(&str, Value) -> Result<Value, ReadError> {
    move |method, _| {
        assert_eq!(method, "listSessions");
        Ok(json!([
            {"id":"native-stale","title":"Herder","status":"idle","meta":{"pendingRemoteCreation":true}},
            {"id":"native-fresh","title":"Herder","status":"idle","meta":{"pendingRemoteCreation":true}},
            {"id":"native-active","title":"Herder","status":"idle","lastActivity":now,"meta":{"pendingRemoteCreation":true}},
        ]))
    }
}

fn listing(f: &Fixture, archived: Option<bool>) -> Value {
    payload(f.invoke(list(archived), drafts(registry_cleanup::now_ms())))
}

/// Session references of a listing page, sorted: the registry picks the row order.
fn shown(value: &Value) -> Vec<&str> {
    let mut references: Vec<&str> = value["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["session_ref"].as_str().unwrap())
        .collect();
    references.sort_unstable();
    references
}

fn stored(f: &Fixture, reference: &str) -> Option<Value> {
    let db = Connection::open(&f.policy.db).unwrap();
    db.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
        params![json!(["registry-archive-v1", "alice"]).to_string(), reference],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .and_then(|raw| serde_json::from_str(&raw).ok())
}

/// Archive or unarchive through the authority with one registry write as the effect.
fn set(f: &Fixture, reference: &str, key: &str, archived: bool) -> Value {
    let authority = ScopedAuthority::new(
        f.policy.db.clone(),
        f.policy.gate.clone(),
        f.policy.generation.clone(),
    )
    .unwrap();
    let session = SessionRef(reference.into());
    let grants = [
        f.policy
            .session_read_grant(&f.policy.principal, &f.policy.instance, &session)
            .unwrap()
            .unwrap(),
        f.policy
            .session_write_grant(&f.policy.principal, &f.policy.instance, &session)
            .unwrap()
            .unwrap(),
    ];
    // No adapter call exists on this path: the effect is one registry write under the gate.
    authority
        .set_archived_with(
            &identity("alice"),
            &grants,
            &SessionRef(reference.into()),
            &f.policy.instance,
            key,
            archived,
            |writer, id| {
                registry_archive::store(
                    writer,
                    "alice",
                    &[(
                        reference.to_owned(),
                        registry_archive::marker(archived, registry_archive::OPERATOR),
                    )],
                )
                .map(|_| json!({"ok":true,"sessionId":id}))
            },
        )
        .unwrap()
}

#[test]
fn stale_unconfirmed_drafts_are_hidden_in_the_registry_with_a_reason() {
    let f = Fixture::new();
    f.create("alice", "stale", &f.policy.instance, "native-stale");
    f.create("alice", "fresh", &f.policy.instance, "native-fresh");
    f.create("alice", "active", &f.policy.instance, "native-active");
    aged(&f, "stale", 48);
    aged(&f, "fresh", 1);
    aged(&f, "active", 48);

    // The rule hides by fields: no activity, creation unconfirmed, record older than the cutoff.
    let first = listing(&f, None);
    assert_eq!(shown(&first), ["active", "fresh"], "{first}");
    assert!(
        first["archive_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("1 stale")),
        "{first}"
    );
    assert_eq!(
        stored(&f, "stale"),
        Some(json!({"archived":true,"reason":"stale_draft"}))
    );
    assert_eq!(stored(&f, "fresh"), None);
    // The hide is reversible and named: the archived listing keeps the row with its reason.
    let archived = listing(&f, Some(true));
    assert_eq!(shown(&archived), ["stale"], "{archived}");
    assert_eq!(archived["sessions"][0]["archived"], true);
    assert_eq!(archived["sessions"][0]["archive_reason"], "stale_draft");
    // A later listing reports the stored state, not a new hide.
    let later = listing(&f, None);
    assert_eq!(shown(&later), ["active", "fresh"], "{later}");
    assert!(later["archive_warning"].is_null(), "{later}");
    // An explicit unarchive restores the row, and the rule does not hide it again.
    assert_eq!(
        set(&f, "stale", "unarchive-stale", false),
        json!({"session_ref":"stale","archived":false,"effect":"confirmed"})
    );
    assert_eq!(
        stored(&f, "stale"),
        Some(json!({"archived":false,"reason":"operator"}))
    );
    assert_eq!(shown(&listing(&f, None)), ["active", "fresh", "stale"]);
    assert_eq!(shown(&listing(&f, None)), ["active", "fresh", "stale"]);
}

#[test]
fn explicit_registry_archive_hides_the_row_and_unarchive_restores_it() {
    let f = Fixture::new();
    f.create("alice", "draft", &f.policy.instance, "native-fresh");
    f.create("alice", "fresh", &f.policy.instance, "native-stale");
    aged(&f, "draft", 1);
    aged(&f, "fresh", 1);
    assert_eq!(
        set(&f, "fresh", "archive-fresh", true),
        json!({"session_ref":"fresh","archived":true,"effect":"confirmed"})
    );
    assert_eq!(shown(&listing(&f, None)), ["draft"]);
    // The same request key replays its receipt and writes nothing new.
    assert_eq!(set(&f, "fresh", "archive-fresh", true)["effect"], "confirmed");
    assert_eq!(shown(&listing(&f, None)), ["draft"]);
    assert_eq!(
        set(&f, "fresh", "unarchive-fresh", false),
        json!({"session_ref":"fresh","archived":false,"effect":"confirmed"})
    );
    assert_eq!(shown(&listing(&f, None)), ["draft", "fresh"]);
}

#[test]
fn a_hide_on_the_first_page_keeps_the_page_cursor_valid() {
    let f = Fixture::new();
    let mut rows = Vec::new();
    for index in 0..54 {
        let reference = format!("s{index:02}");
        f.create("alice", &reference, &f.policy.instance, &format!("native-{reference}"));
        aged(&f, &reference, if index < 2 { 48 } else { 1 });
        rows.push(json!({"id":format!("native-{reference}"),"title":"Herder","status":"idle",
            "meta":{"pendingRemoteCreation":true}}));
    }
    let native = |method: &str, _: Value| {
        assert_eq!(method, "listSessions");
        Ok(json!(rows))
    };
    let first = payload(f.invoke(list(None), native));
    assert_eq!(first["sessions"].as_array().unwrap().len(), 50, "{first}");
    let next = first["next_cursor"].as_str().unwrap().to_owned();
    let rest = payload(f.invoke(list_at(None, Some(&next)), native));
    assert_eq!(rest["sessions"].as_array().unwrap().len(), 2, "{rest}");
    let mut references: Vec<String> = shown(&first)
        .into_iter()
        .chain(shown(&rest))
        .map(str::to_owned)
        .collect();
    references.sort();
    assert_eq!(references.len(), 52);
    assert!(
        references.iter().all(|reference| reference.as_str() > "s01"),
        "{references:?}"
    );
}
