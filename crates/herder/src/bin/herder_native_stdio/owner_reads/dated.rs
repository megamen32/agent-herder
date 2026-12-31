//! What agents did in a span of time. A harness that keeps its history on this machine is read there,
//! so sessions herder has never opened answer as well; any other one answers by the messages herder
//! has read. Neither opens a page nor fills the index.
use super::*;
use super::super::owner_rag::{QUERY_LIMIT, Stages};
use herder::{
    adapters::profiles::{AdapterProfile, profile},
    mcp::catalog::{IndexedSearch, SearchMode},
    rag,
    search::history::{self, Found, History, Meta, Query, Store, Window, iso},
};
use std::{collections::BTreeSet, path::PathBuf, time::Instant};

/// The newest registrations tell whether a store is this instance's own.
const KNOWN_SAMPLE: usize = 50;

/// Pure: where this harness keeps its history, if it keeps one here.
pub(super) fn local_store(profile: &AdapterProfile, env: impl Fn(&str) -> Option<PathBuf>) -> Option<Store> {
    let place = |name: &str, default: &str| env(name).or_else(|| Some(env("HOME")?.join(default)));
    match profile.sqlite {
        Some((name, default)) => place(name, default).map(Store::Sqlite),
        None if profile.rollout => place("CODEX_HOME", ".codex").map(Store::Rollouts),
        None => None,
    }
}

pub(super) fn from_environment(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// The caller has checked that the identity is the owner of this instance.
pub(super) fn answer<E>(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    input: &IndexedSearch,
    window: Window,
    store: Option<Store>,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
    search_metadata: &impl Fn(&Corpus) -> ReadResult<SearchMetadata>,
) -> ReadResult<Value> {
    let started = Instant::now();
    let limit = history::result_limit(&input.query, input.limit)?;
    if input.query.chars().count() > QUERY_LIMIT {
        return Err("search_query_limit_exceeded");
    }
    let asked = input.harnesses.as_ref().is_none_or(|names| names.is_empty() || names.contains(&policy.harness));
    let corpus = if asked {
        registered_corpus_with_limit(identity, policy, instance, REGISTRY_LIMIT, None)?
    } else {
        Corpus { sessions: Vec::new(), truncated: false }
    };
    let references: BTreeMap<&str, &SessionRef> =
        corpus.sessions.iter().map(|(session, address)| (address.native_session_id.as_str(), session)).collect();
    let newest: Vec<_> = corpus.sessions.iter().take(KNOWN_SAMPLE).map(|(_, address)| address.native_session_id.clone()).collect();
    let own = store.filter(|store| store.knows(&newest)).map(|store| store.read(window));
    let (own, failure) = chosen(own);
    let from_store = own.is_some();
    let mut source = if from_store { Source::Store } else { Source::Index };
    // The list of a web account costs no page and tells when every session lived. Without it more
    // sessions stay unknown, and a search by project, which needs it, fails below.
    let listed = if !from_store && (input.project.is_some() || profile(&policy.harness).web_inventory) {
        search_metadata(&corpus)
    } else {
        Ok(SearchMetadata { rows: BTreeMap::new(), complete: true })
    };
    let metadata_incomplete = listed.as_ref().is_ok_and(|metadata| !metadata.complete);
    let listed = listed.map(|metadata| metadata.rows);
    let elsewhere = elsewhere(listed.as_ref().ok(), window);
    let mut history = match own {
        Some(history) => history,
        None => history::indexed(&*read_store(policy)?, &index_keys(&corpus)?, &elsewhere, window).map_err(|_| "search_index_unavailable")?,
    };
    if from_store {
        let foreign = registered_to_others(&*read_store(policy)?, &policy.principal.0, instance, history.sessions.keys().map(String::as_str))?;
        history.entries.retain(|entry| !foreign.contains(&entry.session));
    } else {
        let listed = if input.project.is_some() { listed? } else { listed.unwrap_or_default() };
        // Sessions of an account that could have worked then are few, so they are asked themselves.
        let alive: BTreeSet<_> = listed.keys().filter(|id| !elsewhere.contains(*id)).cloned().collect();
        if profile(&policy.harness).web_inventory && live::fits(window, chrono::Utc::now().timestamp_millis()) {
            source = live::read(&mut history, &alive, window, started, native);
        }
        history.sessions.extend(listed.iter().map(|(id, row)| (id.clone(), observed_meta(row))));
    }
    if let Some(wanted) = &input.project {
        let db = read_store(policy)?;
        let matching: BTreeSet<_> = history
            .sessions
            .iter()
            .filter(|(id, meta)| {
                let workspace = references.get(id.as_str()).and_then(|session| registration::read_workspace(&db, session).ok());
                registration::nested_project_matches(wanted, workspace.as_ref().and_then(|w| w.workspace.as_ref()), meta.cwd.as_deref())
            })
            .map(|(id, _)| id.clone())
            .collect();
        history.entries.retain(|entry| matching.contains(&entry.session));
    }
    let query = Query::parse(&input.query);
    let found = history::pick(&history.entries, query.as_ref());
    let exact_ms = started.elapsed().as_millis();
    let mut value = page(&found, &history, &references, &policy.harness, limit);
    describe(&mut value, &history, window, source, corpus.truncated, failure, metadata_incomplete);
    value["mode"] = json!(input.mode);
    value["authorized_sessions"] = json!(corpus.sessions.len());
    let started = Instant::now();
    if asked && query.is_some() && input.mode != SearchMode::Exact {
        by_meaning(&mut value, policy, input, window, limit, &corpus, from_store)?;
    }
    let semantic_ms = started.elapsed().as_millis();
    value["timings"] = json!({"exactMs":exact_ms,"semanticMs":semantic_ms,"totalMs":exact_ms+semantic_ms});
    Ok(value)
}

/// Whose word an answer is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Source {
    /// The harness's store on this machine.
    Store,
    /// The account, asked for these hours.
    Account,
    /// The messages herder has read.
    Index,
}

/// Pure: the harness's own history if it was read; otherwise nothing, which leaves the index, and why.
fn chosen(own: Option<Result<History, &'static str>>) -> (Option<History>, Option<&'static str>) {
    match own {
        Some(Ok(history)) => (Some(history), None),
        Some(Err(code)) => (None, Some(code)),
        None => (None, None),
    }
}

fn index_keys(corpus: &Corpus) -> ReadResult<BTreeMap<String, String>> {
    corpus
        .sessions
        .iter()
        .map(|(_, address)| Ok((serde_json::to_string(address).map_err(|_| "scope_unavailable")?, address.native_session_id.clone())))
        .collect()
}

/// Sessions of the store that another principal has registered. Those of nobody are the owner's:
/// the store lies in the owner's home.
fn registered_to_others<'a>(db: &rusqlite::Connection, principal: &str, instance: &InstanceRef, ids: impl Iterator<Item = &'a str>) -> ReadResult<BTreeSet<String>> {
    let ids = json!(ids.collect::<Vec<_>>()).to_string();
    db.prepare(
        "SELECT b.native_session_id FROM session_bindings b JOIN lineage l ON l.session_ref=b.session_ref \
         WHERE b.node_ref=?1 AND b.instance_id=?2 AND l.creator_ref<>?3 AND b.native_session_id IN (SELECT value FROM json_each(?4))",
    )
    .and_then(|mut statement| {
        statement.query_map(params![instance.node.0, instance.instance_id, principal, ids], |row| row.get(0))?.collect()
    })
    .map_err(|_| "scope_unavailable")
}

/// Pure: the listed sessions that ended before the span or began after it.
fn elsewhere(listed: Option<&BTreeMap<String, Value>>, window: Window) -> BTreeSet<String> {
    let rows = listed.into_iter().flatten();
    rows.filter(|(_, row)| !window.may_touch(row["meta"]["createdAt"].as_str(), row["lastActivity"].as_str()))
        .map(|(id, _)| id.clone())
        .collect()
}

fn observed_meta(row: &Value) -> Meta {
    let title = ["title", "name"].iter().find_map(|key| row[*key].as_str());
    Meta { title: title.map(str::to_owned), cwd: project(row).map(str::to_owned) }
}

/// Pure: the first `limit` sessions as rows of the answer.
fn page(found: &[Found], history: &History, references: &BTreeMap<&str, &SessionRef>, harness: &str, limit: usize) -> Value {
    let rows: Vec<_> = found
        .iter()
        .take(limit)
        .map(|found| {
            let meta = history.sessions.get(&found.session);
            let quotes: Vec<_> = found.quotes.iter().map(|q| json!({"at":iso(q.at_ms),"role":q.role,"text":q.text})).collect();
            json!({"session_id":found.session,"session_ref":references.get(found.session.as_str()).map(|session| &session.0),
                "harness":harness,"source":"exact",
                "title":meta.and_then(|meta| meta.title.as_deref()).map(rag::scrub),"directory":meta.and_then(|meta| meta.cwd.as_deref()),
                "timestamp":iso(found.first_ms),"first_at":iso(found.first_ms),"last_at":iso(found.last_ms),
                "messages":found.messages,"tools":found.tools,"matched":found.matched,
                "text":found.quotes.first().map(|quote| &quote.text),"quotes":quotes})
        })
        .collect();
    json!({"results":rows,"total_hits":found.len(),"has_more":found.len()>limit,"next_cursor":null,
        "continue_from":found.get(limit).and_then(|next| iso(next.first_ms))})
}

/// Pure: what the answer covers, and what it could not see. Herder may have read only a part of any
/// chat, so an answer from its index is never complete.
fn describe(
    value: &mut Value, history: &History, window: Window, source: Source, truncated: bool,
    failure: Option<&str>, metadata_incomplete: bool,
) {
    let from_store = source == Source::Store;
    let mut limitations = Vec::new();
    if metadata_incomplete {
        limitations.push(SEARCH_METADATA_LIMITATION.to_owned());
    }
    if let Some(code) = failure {
        limitations.push(format!("The harness's own history could not be read ({code}); only messages herder has read were searched."));
    }
    if history.unread > 0 && from_store {
        limitations.push(format!("{} sessions of this span have no readable record left.", history.unread));
    } else if history.unread > history.reading {
        limitations.push(format!(
            "{} sessions were not read for these hours: what they did in this span is unknown. An account is asked for spans of up to three days.",
            history.unread - history.reading
        ));
    }
    if history.reading > 0 {
        limitations.push(format!("{} sessions are being read right now: ask again in half a minute.", history.reading));
    }
    // The sessions of another time, named below, take nothing from an answer.
    let covered = source != Source::Index && limitations.is_empty() && history.stopped_at_ms.is_none() && (from_store || !truncated);
    if history.elsewhere > 0 {
        limitations.push(format!("{} sessions were not looked at: by their account's list they ended before this span or began after it.", history.elsewhere));
    }
    if !from_store && truncated {
        limitations.push("Only the newest registered sessions were searched.".to_owned());
    }
    if history.stopped_at_ms.is_some() {
        limitations.push("Reading stopped for lack of time at read_up_to; ask for the rest separately or narrow the span.".to_owned());
    }
    value["source"] = json!(if source == Source::Index { "herder_index" } else { "harness_history" });
    value["window"] = json!({"from":iso(window.from_ms),"to":iso(window.to_ms)});
    value["coverage"] = json!(if covered { "complete" } else { "partial" });
    value["complete"] = json!(covered && value["has_more"] == false);
    value["unread_sessions"] = json!(history.unread);
    value["read_up_to"] = json!(history.stopped_at_ms.and_then(iso));
    value["limitations"] = json!(limitations);
}

/// Adds the sessions the vector index finds by meaning, after those found by the words.
fn by_meaning(value: &mut Value, policy: &OwnerPolicy, input: &IndexedSearch, window: Window, limit: usize, corpus: &Corpus, from_store: bool) -> ReadResult<()> {
    let ids = corpus.sessions.iter().map(|(_, address)| address.native_session_id.as_str()).collect();
    let mut stages = Stages::fetch(input, policy, ids, Some(window), limit.min(Stages::MAX_LIMIT))?;
    let db = read_store(policy)?;
    // The query can take minutes. Rebuild the same registered visibility
    // from this fresh read transaction, then intersect exact bindings with
    // the original date corpus. Revoked/rebound sessions cannot surface.
    let revalidate = input.mode != SearchMode::Exact
        && rag::scope::supports_semantic(&policy.harness);
    let current = if revalidate {
        match rag::scope::registered_visible(
            &db, &policy.principal.0, &policy.instance, &policy.generation,
            &policy.harness, REGISTRY_LIMIT,
        ) {
            Ok((current, _)) => current,
            Err(_) => {
                stages.semantic = Err("semantic scope unavailable".into());
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let only_meaning = input.mode == SearchMode::Semantic && stages.semantic.is_ok();
    let visible: BTreeMap<_, _> = corpus.sessions.iter()
        .filter(|binding| current.contains(binding))
        .map(|(session, address)| (address.native_session_id.as_str(), (session, address)))
        .collect();
    // Exact fallback was computed before vector I/O. Preserve the existing
    // owner-local native history, including sessions never registered, only
    // after the same foreign-registration check on this fresh transaction.
    // A registered row must still have its original exact visible binding.
    if revalidate {
        let foreign = if from_store {
            registered_to_others(&db, &policy.principal.0, &policy.instance,
                value["results"].as_array().into_iter().flatten()
                    .filter_map(|row| row["session_id"].as_str()))?
        } else { BTreeSet::new() };
        if let Some(rows) = value["results"].as_array_mut() {
            let before = rows.len();
            rows.retain(|row| retained_lexical(row, from_store, &foreign, |id, reference| {
                visible.get(id).is_some_and(|(session, _)| session.0 == reference)
            }));
            if rows.len() != before || visible.len() != corpus.sessions.len() {
                let count = rows.len();
                value["total_hits"] = json!(count);
                value["has_more"] = json!(false);
                value["continue_from"] = Value::Null;
                value["complete"] = json!(false);
                value["coverage"] = json!("partial");
            }
        }
    }
    let bindings = visible.iter().map(|(id, (session, _))| (*id, session.0.as_str())).collect();
    let mut meaning = json!({"hits":[]});
    stages.combine(&mut meaning, bindings, &policy.harness, 0, 0, |id, row| {
        visible.get(id).is_some_and(|(session, address)| super::super::owner_rag::scoped_payload(&db, session, address, policy, row))
    });
    join(value, &meaning, only_meaning);
    Ok(())
}

/// Only already-authorized native history rows may carry a null reference.
/// Never manufacture an unregistered row from a lost/revoked binding.
fn retained_lexical(row: &Value, from_store: bool, foreign: &BTreeSet<String>,
    visible: impl Fn(&str, &str) -> bool) -> bool {
    let Some(id) = row["session_id"].as_str() else { return false; };
    if foreign.contains(id) { return false; }
    if let Some(reference) = row["session_ref"].as_str() {
        visible(id, reference)
    } else {
        from_store && row.get("session_ref").is_some_and(Value::is_null)
    }
}

/// Pure: the answer by words with the one by meaning after it.
fn join(value: &mut Value, meaning: &Value, only_meaning: bool) {
    for key in ["semantic", "searchError"] {
        if let Some(said) = meaning.get(key) {
            value[key] = said.clone();
        }
    }
    let words = if only_meaning { Vec::new() } else { value["results"].as_array().cloned().unwrap_or_default() };
    let more: Vec<_> = meaning["results"].as_array().cloned().unwrap_or_default();
    let new = more.iter().filter(|row| words.iter().all(|word| word["session_id"] != row["session_id"])).count();
    if only_meaning {
        value["total_hits"] = json!(more.len());
        value["has_more"] = json!(false);
        value["continue_from"] = Value::Null;
    } else {
        value["total_hits"] = json!(value["total_hits"].as_u64().unwrap_or(0) + new as u64);
    }
    // The nearest by meaning are never all there is.
    if meaning["semantic"] == "available" {
        value["complete"] = json!(false);
        value["coverage"] = json!("partial");
    }
    value["results"] = json!(words.into_iter().chain(more).collect::<Vec<_>>());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_and_semantic_fallback_keep_only_original_local_or_fresh_registered_words() {
        use herder::domain::address::NodeRef;
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE lineage(session_ref TEXT, creator_ref TEXT);
            CREATE TABLE session_bindings(session_ref TEXT, node_ref TEXT, instance_id TEXT, native_session_id TEXT);
            INSERT INTO lineage VALUES ('foreign-ref','other'), ('other-node-ref','other');
            INSERT INTO session_bindings VALUES ('foreign-ref','node','instance','newly-foreign'),
            ('other-node-ref','elsewhere','instance','local-only');").unwrap();
        let instance = InstanceRef { node: NodeRef("node".into()), instance_id: "instance".into() };
        let rows = vec![
            json!({"session_id":"local-only","session_ref":null,"text":"local words"}),
            json!({"session_id":"newly-foreign","session_ref":null,"text":"foreign words"}),
            json!({"session_id":"owned","session_ref":"own-ref","text":"owned words"}),
            json!({"session_id":"revoked","session_ref":"old-ref","text":"revoked words"}),
            json!({"session_id":"malformed","text":"missing ref"}),
        ];
        let foreign = registered_to_others(&db, "owner", &instance,
            rows.iter().filter_map(|row| row["session_id"].as_str())).unwrap();
        assert_eq!(foreign, BTreeSet::from(["newly-foreign".to_string()]));
        let visible = |id: &str, reference: &str| id == "owned" && reference == "own-ref";
        let permitted: Vec<_> = rows.iter().filter(|row|
            retained_lexical(row, true, &foreign, visible)).cloned().collect();
        assert_eq!(permitted, vec![rows[0].clone(), rows[2].clone()]);
        // Indexed/web history cannot gain unregistered local rows while
        // sharing this recheck with the verified local history branch.
        assert!(!retained_lexical(&rows[0], false, &foreign, visible));
        let base = json!({"results":permitted,"total_hits":2,"complete":false,"coverage":"partial"});
        let mut hybrid = base.clone();
        join(&mut hybrid, &json!({"semantic":"available","results":[
            {"session_id":"another-owned","session_ref":"another-ref","text":"meaning"}
        ]}), false);
        assert_eq!(hybrid["results"].as_array().unwrap().len(), 3);
        let mut fallback = base;
        join(&mut fallback, &json!({"semantic":"unavailable","results":[]}), false);
        assert_eq!(fallback["results"], json!([rows[0], rows[2]]));
        for result in [hybrid, fallback] {
            assert!(!result.to_string().contains("foreign words"));
            assert!(!result.to_string().contains("revoked words"));
        }
    }

    #[test]
    fn table_a_store_is_where_the_profile_says() {
        let home = |name: &str| (name == "HOME").then(|| PathBuf::from("/home/owner"));
        let moved = |name: &str| Some(PathBuf::from("/moved").join(name));
        for (harness, default, named) in [
            ("opencode", Some(Store::Sqlite("/home/owner/.local/share/opencode/opencode.db".into())), Some(Store::Sqlite("/moved/OPENCODE_DB_PATH".into()))),
            ("codex", Some(Store::Rollouts("/home/owner/.codex".into())), Some(Store::Rollouts("/moved/CODEX_HOME".into()))),
            ("chatgpt", None, None),
        ] {
            assert_eq!(local_store(&profile(harness), home), default, "{harness}");
            assert_eq!(local_store(&profile(harness), moved), named, "{harness}");
        }
        assert_eq!(local_store(&profile("opencode"), |_| None), None);
    }

    #[test]
    fn table_the_index_answers_when_the_own_history_does_not() {
        for (own, expected) in [
            (None, (None, None)),
            (Some(Err("history_unreadable")), (None, Some("history_unreadable"))),
            (Some(Ok(History::default())), (Some(History::default()), None)),
        ] {
            assert_eq!(chosen(own), expected);
        }
    }

    #[test]
    fn table_only_the_listed_dates_put_a_session_elsewhere() {
        let day = Window { from_ms: 1_797_120_000_000, to_ms: 1_797_206_400_000 }; // 2026-12-13, UTC
        for (row, expected) in [
            (json!({"lastActivity":"2026-12-12T20:00:00Z"}), true),
            (json!({"lastActivity":"2026-12-20T20:00:00Z","meta":{"createdAt":"2026-12-14T00:00:00Z"}}), true),
            (json!({"lastActivity":"2026-12-20T20:00:00Z","meta":{"createdAt":"2026-12-10T00:00:00Z"}}), false),
            (json!({"meta":{"createdAt":null}}), false),
        ] {
            let listed = BTreeMap::from([("id".to_owned(), row)]);
            assert_eq!(elsewhere(Some(&listed), day).contains("id"), expected, "{listed:?}");
        }
        assert!(elsewhere(None, day).is_empty());
    }

    #[test]
    fn table_an_answer_by_meaning_is_counted_with_the_words() {
        let words = json!({"results":[{"session_id":"a"}],"total_hits":5,"has_more":true,"continue_from":"later","complete":true,"coverage":"complete"});
        let found = json!({"semantic":"available","results":[{"session_id":"a"},{"session_id":"b"}]});
        let none = json!({"semantic":"unavailable","searchError":"down","results":[]});
        for (meaning, only, rows, total, more, next, complete) in [
            (&found, false, 3, 6, true, json!("later"), false),
            (&found, true, 2, 2, false, Value::Null, false),
            (&none, false, 1, 5, true, json!("later"), true),
        ] {
            let mut value = words.clone();
            join(&mut value, meaning, only);
            assert_eq!(value["results"].as_array().unwrap().len(), rows, "{value}");
            assert_eq!((&value["total_hits"], &value["has_more"], &value["continue_from"]), (&json!(total), &json!(more), &next), "{value}");
            assert_eq!((&value["complete"], &value["coverage"]), (&json!(complete), &json!(if complete { "complete" } else { "partial" })), "{value}");
        }
    }

    #[test]
    fn table_an_answer_says_what_it_did_not_see() {
        let window = Window { from_ms: 0, to_ms: 1000 };
        let whole = History::default;
        for (history, source, truncated, failure, complete, notes) in [
            (whole(), Source::Store, true, None, true, 0),
            (whole(), Source::Index, false, None, false, 0),
            (whole(), Source::Index, true, None, false, 1),
            (whole(), Source::Index, false, Some("history_unreadable"), false, 1),
            (History { unread: 2, ..whole() }, Source::Store, false, None, false, 1),
            (History { stopped_at_ms: Some(500), ..whole() }, Source::Store, false, None, false, 1),
            (whole(), Source::Account, false, None, true, 0),
            (whole(), Source::Account, true, None, false, 1),
            (History { elsewhere: 9, ..whole() }, Source::Account, false, None, true, 1),
            (History { unread: 2, reading: 1, ..whole() }, Source::Account, false, None, false, 2),
        ] {
            let mut value = json!({"has_more":false});
            describe(&mut value, &history, window, source, truncated, failure, false);
            assert_eq!(value["complete"], complete, "{value}");
            assert_eq!(value["limitations"].as_array().unwrap().len(), notes, "{value}");
        }
    }
}
