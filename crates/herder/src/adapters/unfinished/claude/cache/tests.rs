use super::*;
use serde_json::json;

#[test]
fn period_is_live_bounded_and_due_at_the_boundary() {
    assert_eq!(seconds(&Value::Null), 300);
    assert_eq!(seconds(&json!({"periodSeconds":5})), 300);
    assert_eq!(seconds(&json!({"periodSeconds":3601})), 300);
    assert_eq!(seconds(&json!({"periodSeconds":120})), 120);
    let now = Instant::now();
    let period = Duration::from_secs(60);
    assert!(due(None, now, period, false));
    assert!(!due(Some(now), now + period / 2, period, false));
    assert!(due(Some(now), now + period / 2, period, true));
    assert!(due(Some(now), now + period, period, false));
}

fn revision(i: u64) -> Revision {
    Revision {
        modified: SystemTime::UNIX_EPOCH + Duration::from_secs(i),
        len: 10,
        dev: 1,
        ino: i,
        ctime: (0, 0),
    }
}

#[test]
fn keeps_newest_and_distinguishes_revisions_and_deletions() {
    let all: Inventory = (0..400)
        .map(|i| (PathBuf::from(i.to_string()), revision(i)))
        .collect();
    let recent = newest(all.iter().map(|(p, rev)| (p, *rev)));
    assert_eq!(recent.len(), 300);
    assert!(recent.contains_key(Path::new("100")));
    assert!(!recent.contains_key(Path::new("99")));
    let key = PathBuf::from("99");
    let rows = Rows::from([(
        key.clone(),
        Cached {
            revision: revision(99),
            evidence: None,
        },
    )]);
    assert!(!differs(&rows, &key, revision(99)));
    assert!(differs(&rows, &key, revision(100)));
    assert_eq!(disappeared(&rows, &all), 0);
    assert_eq!(disappeared(&rows, &Inventory::new()), 1);
}

#[test]
fn hooks_refresh_one_transcript_and_reconciliation_counts_only_misses() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let project = home.join(".claude/projects/project");
    fs::create_dir_all(&project).unwrap();
    let signalled = project.join("a.jsonl");
    let missed = project.join("b.jsonl");
    let write = |path: &Path, id: &str, name: &str| {
        let row = json!({"type":"assistant","sessionId":id,"cwd":"/work", "message":{"content":[
            {"type":"tool_use","id":"tool","name":"TodoWrite","input":{"todos":[{"content":name,"status":"pending"}]}}
        ]}});
        fs::write(path, format!("{row}\n")).unwrap();
    };
    write(&signalled, "a", "initial");
    write(&missed, "b", "initial");
    let mut cache = Cache::default();
    let at = Instant::now();
    let every = Duration::from_secs(60);
    cache.refresh(home, at, SystemTime::now(), every).unwrap();
    assert_eq!(cache.last_run.as_ref().unwrap().missed_changes, None);
    assert_eq!(cache.last_run.as_ref().unwrap().transcripts_read, 2);

    write(&signalled, "a", "reported update");
    write(&missed, "b", "unreported update");
    let hint = json!({"hook_event_name":"PostToolUse","tool_name":"TodoWrite","session_id":"a","transcript_path":signalled});
    events::record_hook(home, &hint);
    events::record_hook(home, &hint);
    let wall = SystemTime::now() + Duration::from_secs(3);
    cache.refresh(home, at + every / 2, wall, every).unwrap();
    assert_eq!(cache.event_changes, 1);
    let todo = |cache: &Cache, path: &Path| {
        cache.rows[path].evidence.as_ref().unwrap().todos[0]
            .text
            .clone()
    };
    assert_eq!(todo(&cache, &signalled), "reported update");
    assert_eq!(todo(&cache, &missed), "initial");

    cache.refresh(home, at + every, wall, every).unwrap();
    assert_eq!(todo(&cache, &missed), "unreported update");
    assert_eq!(cache.last_run.as_ref().unwrap().missed_changes, Some(1));
    assert_eq!(cache.last_run.as_ref().unwrap().transcripts_read, 1);

    cache.refresh(home, at + 2 * every, wall, every).unwrap();
    assert_eq!(cache.last_run.as_ref().unwrap().missed_changes, Some(0));
    assert_eq!(cache.last_run.as_ref().unwrap().bytes_read, 0);
}
