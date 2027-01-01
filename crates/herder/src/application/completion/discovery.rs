//! Narrow read-only hints for callback discovery. Decoding the record and
//! proving both addresses remain the caller's responsibility.
use rusqlite::{Connection, params};

// These half-open ranges cover the canonical JSON scope prefixes: '-' is
// the byte immediately after the final ','. The join still checks exact scope.
macro_rules! attributed {
    () => {
        "settings.scope >= '[\"attribution\",' AND settings.scope < '[\"attribution\"-'
         AND settings.setting_key='created_by'
         AND CASE WHEN json_valid(settings.value_json) THEN
            json_type(settings.value_json,'$.created_by_session')='object'
            AND json_extract(settings.value_json,'$.callback_disabled') IS NOT 1 ELSE 0 END"
    };
}

macro_rules! joined {
    () => {
        "FROM settings
         CROSS JOIN session_bindings b ON b.session_ref=
             CASE WHEN json_valid(settings.scope) THEN json_extract(settings.scope,'$[1]') END
         JOIN lineage l ON l.session_ref=b.session_ref
         JOIN humanstop_sessions h ON h.session_ref=b.session_ref
         WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4"
    };
}

const TRACKED: &str = concat!(
    "SELECT b.session_ref,settings.value_json,b.native_session_id,0,settings.setting_key ", joined!(),
    " AND settings.scope=json_array('attribution',b.session_ref) AND ", attributed!(),
    " UNION ALL SELECT b.session_ref,settings.value_json,b.native_session_id,1,settings.setting_key ", joined!(),
    " AND settings.scope=json_array('cloud-completion',b.session_ref)
      AND settings.scope >= '[\"cloud-completion\",' AND settings.scope < '[\"cloud-completion\"-'
      ORDER BY 3,4,5"
);

pub(crate) fn index_callback_discovery(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(concat!(
        "CREATE INDEX IF NOT EXISTS sqliteHerder_callback_attribution ON settings(scope) WHERE ",
        attributed!()
    ))
}

pub type CallbackHint = (String, String, String, bool);

pub fn tracked_callback_rows(
    db: &Connection,
    principal: &str,
    node: &str,
    instance: &str,
    generation: &str,
) -> rusqlite::Result<Vec<CallbackHint>> {
    let mut statement = db.prepare(TRACKED)?;
    statement.query_map(params![principal, node, instance, generation], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?.collect()
}

#[test]
fn discovery_skips_unattributed_roots_without_losing_explicit_or_attributed_children() {
    let db = crate::store::unfenced_schema();
    db.execute_batch(
        r#"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2000)
        INSERT INTO session_bindings SELECT 'root-'||i,'n','i','root-'||i FROM n;
        INSERT INTO session_bindings VALUES
            ('child','n','i','child'),('foreign','n','other','foreign'),
            ('explicit','n','i','explicit'),('disabled','n','i','disabled');
        INSERT INTO lineage SELECT session_ref,'owner',NULL,NULL,'' FROM session_bindings;
        INSERT INTO humanstop_sessions SELECT session_ref,'g',session_ref,'' FROM session_bindings;
        INSERT INTO settings SELECT json_array('attribution',session_ref),'created_by',
            CASE WHEN session_ref IN ('child','foreign') THEN '{"created_by_session":{}}'
                 WHEN session_ref='disabled' THEN '{"created_by_session":{},"callback_disabled":true}'
                 ELSE '{}' END,1,'0' FROM session_bindings;
        INSERT INTO settings VALUES ('["cloud-completion","explicit"]','turn','{}',1,'0');"#,
    ).unwrap();
    let steps = crate::store::count_steps(&db);
    let hints = || tracked_callback_rows(&db, "owner", "n", "i", "g").unwrap();
    let before = hints();
    assert_eq!(before.iter().map(|r| (r.0.as_str(), r.3)).collect::<Vec<_>>(),
        [("child", false), ("explicit", true)]);
    index_callback_discovery(&db).unwrap();
    steps.store(0, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(hints(), before);
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(steps < 1_000, "{steps} steps over all registrations");
}
