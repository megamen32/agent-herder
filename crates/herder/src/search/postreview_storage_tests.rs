//! Concrete post-publication regressions. All corpus data is synthetic.
use super::*;

fn item(id: &str, number: u64, text: &str) -> IndexedMessage {
    IndexedMessage { message_id:id.into(), message_no:number, role:"assistant".into(),
        text:text.into(), finished_at:None, timestamp_ms:None, is_final:true }
}

#[test]
fn confirmed_empty_normalized_history_rejects_opaque_overwrite() {
    let mut connection = test_connection();
    upsert_complete_messages(&mut connection, "own", &[]).unwrap();
    let before = observation_revision(&connection, "own").unwrap();
    assert_eq!(update_legacy_snapshot_outcome(&mut connection,"own","opaque-source","stale opaque text",false).unwrap(), super::super::index::IndexOutcome::Skipped);
    assert_eq!(observation_revision(&connection,"own").unwrap(),before);
    let rows: i64 = connection.query_row("SELECT count(*) FROM session_search_messages WHERE session_ref='own'",[],|r|r.get(0)).unwrap();
    assert_eq!(rows,0);
    assert_eq!(update_legacy_snapshot_outcome(&mut connection,"unobserved","opaque-source","first observation",false).unwrap(), super::super::index::IndexOutcome::Updated);
}

#[test]
fn opaque_aba_does_not_restore_an_old_compare_revision() {
    let mut connection = test_connection();
    update_legacy_snapshot_outcome(&mut connection,"own","source-a","body a",false).unwrap();
    let before = observation_revision(&connection,"own").unwrap();
    update_legacy_snapshot_outcome(&mut connection,"own","source-b","body b",false).unwrap();
    update_legacy_snapshot_outcome(&mut connection,"own","source-a","body a",false).unwrap();
    assert!(matches!(check_observation_revision(&connection,"own",&before),Err(Error::StaleObservation)));
    let current = observation_revision(&connection,"own").unwrap();
    assert_eq!(update_legacy_snapshot_outcome(&mut connection,"own","source-a","body a",false).unwrap(),super::super::index::IndexOutcome::Unchanged);
    assert_eq!(observation_revision(&connection,"own").unwrap(),current);
    update_legacy_snapshot_outcome(&mut connection,"own","source-a","body a",true).unwrap();
    assert_ne!(observation_revision(&connection,"own").unwrap(),current,"coverage is part of the write revision");
}

#[test]
fn opaque_revision_and_replacement_policy_are_explicit() {
    use super::super::index::IndexOutcome::*;
    for (rows,complete,same,expected) in [
        (false,false,false,Updated),(false,false,true,Unchanged),
        (false,true,false,Skipped),(false,true,true,Skipped),
        (true,false,false,Skipped),(true,true,true,Skipped),
    ] { assert_eq!(legacy_update_action(rows,complete,same),expected); }
    let first=encode_opaque_revision("source-a","token-1");
    let second=encode_opaque_revision("source-a","token-2");
    assert_ne!(first,second);
    for (saved,source,expected) in [
        ("legacy-raw".to_owned(),"legacy-raw",true),("legacy-raw".to_owned(),"other",false),
        (first,"source-a",true),(second,"other",false),
        ("opaque:v1:malformed".to_owned(),"opaque:v1:malformed",true),
    ] { assert_eq!(opaque_source_matches(&saved,source),expected); }
}

#[test]
fn session_search_scores_and_order_ignore_foreign_corpus() {
    let mut connection=test_connection();
    upsert_complete_messages(&mut connection,"own",&[
        item("a",1,"alpha short"),item("b",2,"alpha alpha alpha with more words"),
        item("c",3,"filler without match"),
    ]).unwrap();
    let before=search(&connection,"own","alpha",20,1).unwrap();
    assert_eq!(before.len(),2);
    let foreign=(1..=64).map(|n| item(&format!("foreign-{n}"),n,&format!("alpha {}", "unrelated ".repeat(n as usize)))).collect::<Vec<_>>();
    upsert_complete_messages(&mut connection,"foreign",&foreign).unwrap();
    assert_eq!(search(&connection,"own","alpha",20,1).unwrap(),before);
    upsert_complete_messages(&mut connection,"foreign",&[item("replacement",1,"completely different corpus")]).unwrap();
    assert_eq!(search(&connection,"own","alpha",20,1).unwrap(),before);
}

#[test]
fn session_local_rank_expression_is_corpus_independent() {
    for kind in [Tokenizer::Words,Tokenizer::Trigrams] {
        let expression=message_rank_expression(kind.table());
        assert!(!expression.contains("bm25"),"ranking may not depend on corpus statistics");
        assert!(expression.contains("m.content"),"rank must use this message's evidence");
    }
}

#[test]
fn global_limits_count_unique_terms_and_keep_the_error_kind() {
    let repeated=vec!["sample";33].join(" ");
    let plan=global_plan(&repeated).expect("duplicate terms cannot exhaust the unique-term budget");
    assert_eq!(plan.terms,["\"sample\""]);
    let queries=[
        (0..33).map(|n| format!("term{n}")).collect::<Vec<_>>().join(" "),
        "x".repeat(1025),"^a ".repeat(129),format!("{}a{}","(".repeat(65),")".repeat(65)),
    ];
    for query in queries {
        assert!(matches!(global_plan(&query),Err(rusqlite::Error::InvalidParameterName(code)) if code==QUERY_LIMIT_CODE),"{query}");
    }
    assert!(matches!(global_plan("alpha AND"),Err(rusqlite::Error::InvalidQuery)));
}

#[test]
fn global_duplicate_terms_still_match_a_single_native_message() {
    let repeated=vec!["sample";33].join(" ");
    let mut connection=test_connection();
    upsert_complete_messages(&mut connection,"own",&[item("a",1,"sample")]).unwrap();
    assert_eq!(global_page(&connection,&repeated,&["own".into()],0,20,||{}).unwrap().1,1);
}

#[test]
fn ordered_window_repairs_sparse_positions_without_losing_existing_rows() {
    let mut connection=test_connection();
    upsert_messages(&mut connection,"own",&[item("a1",100,"first answer"),item("a2",101,"second answer")]).unwrap();
    let before=observation_revision(&connection,"own").unwrap();
    let rows=[item("u2",100,"user followup"),item("a2",101,"second answer")];
    assert!(upsert_ordered_observation(&mut connection,"own",&rows,false,false,Some(&before)).is_ok(),"ordered native window must repair a sparse slot collision");
    let mut statement=connection.prepare("SELECT message_id,message_no FROM session_search_messages WHERE session_ref='own' AND message_no>0 ORDER BY message_no").unwrap();
    let saved=statement.query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(saved,[("a1".into(),100),("u2".into(),101),("a2".into(),102)]);
    assert_eq!(search(&connection,"own","followup",5,0).unwrap().len(),1);
    assert_eq!(last_assistant(&connection,"own").unwrap().unwrap().message_no,102);
}
