//! Workflow kinds at the MCP boundary, with a clock the test moves:
//! a one-off script leaves the list after 14 unused days and a manual run brings it back;
//! an archived cron does not fire and does not fire late; permanent and old ones stay.
use super::*;
use std::sync::atomic::AtomicU64;

const DAY: u64 = 86_400_000;
const START: u64 = 1_900_000_000_000;

fn clocked(directory: &Path, clock: Arc<AtomicU64>) -> Arc<WorkflowApplication> {
    let deliver: Arc<dyn ApplicationPort> = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let mut app = WorkflowApplication::open(&directory.join("owner.db")).unwrap();
    app.workflows = app.workflows.with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    Arc::new(app.with_host(WorkflowHost {
        identity: principal(),
        create: deliver.clone(),
        create_resolver: None,
        deliver,
        mcp: RelayLink::off(RelayOffReason::NoPin),
        callback: None,
        reader: Arc::new(NoCompletion),
        instance_ref: "test-instance".into(),
        cwd: directory.to_string_lossy().into_owned(),
        reads: OnceLock::new(),
    }))
}

fn save(name: &str, source: Option<&str>, keep_days: Option<u64>, expected_revision: Option<u64>) -> catalog::Request {
    catalog::Request::Workflow(catalog::Workflow::Save {
        instance_ref: None, name: name.into(), source: source.map(str::to_owned), triggers: None,
        expected_revision, keep_days,
    })
}

fn list(archived: Option<bool>) -> catalog::Request {
    catalog::Request::Workflow(catalog::Workflow::List { instance_ref: None, archived })
}

fn run(name: &str) -> catalog::Request {
    catalog::Request::Workflow(catalog::Workflow::Run {
        instance_ref: None, name: name.into(), args: json!({}), limits: None, leader: None, request_key: None,
    })
}

async fn call(app: &WorkflowApplication, request: catalog::Request) -> Value {
    let result = app.call(&principal(), request).await.unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    result.structured_content.unwrap()
}

async fn refused(app: &WorkflowApplication, request: catalog::Request) -> String {
    let result = app.call(&principal(), request).await.unwrap();
    assert_eq!(result.is_error, Some(true), "{result:?}");
    result.structured_content.unwrap()["code"].as_str().unwrap().to_owned()
}

fn names(answer: &Value) -> Vec<String> {
    answer["workflows"].as_array().unwrap().iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .filter(|name| !WorkflowRepository::is_builtin_name(name))
        .collect()
}

#[tokio::test]
async fn a_one_off_script_leaves_the_list_after_14_unused_days_and_a_manual_run_brings_it_back() {
    let directory = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(START));
    let app = clocked(directory.path(), clock.clone());
    let saved = call(&app, save("once", Some("async function main() { return 1; }"), None, Some(0))).await;
    assert_eq!((saved["kind"].as_str(), saved["expires_at_ms"].as_u64()), (Some("temporary"), Some(START + 14 * DAY)));
    assert!(saved["note"].as_str().unwrap().contains("keep_days 0"), "{saved}");
    assert_eq!(names(&call(&app, list(None)).await), ["once"]);

    clock.store(START + 14 * DAY, Ordering::SeqCst);
    let live = call(&app, list(None)).await;
    assert_eq!((names(&live), live["archived"].as_u64()), (Vec::<String>::new(), Some(1)));
    let archived = call(&app, list(Some(true))).await;
    assert_eq!(names(&archived), ["once"]);
    assert_eq!(archived["workflows"][0]["kind"], "temporary");
    let got = call(&app, catalog::Request::Workflow(catalog::Workflow::Get { instance_ref: None, name: "once".into() })).await;
    assert_eq!(got["workflow"]["name"], "once");

    let started = call(&app, run("once")).await;
    assert_eq!(started["revived"], true, "{started}");
    assert_eq!(terminal(&app, started["run_id"].as_str().unwrap()).await.result, Some(json!(1)));
    let back = call(&app, list(None)).await;
    assert_eq!((names(&back), back["archived"].as_u64()), (vec!["once".to_owned()], Some(0)));
    assert_eq!(back["workflows"].as_array().unwrap().iter().find(|row| row["name"] == "once").unwrap()["expires_at_ms"],
        json!(START + 28 * DAY));
    let again = call(&app, run("once")).await;
    assert!(again.get("revived").is_none(), "{again}");
}

#[tokio::test]
async fn an_archived_cron_does_not_fire_and_does_not_fire_late_after_coming_back() {
    let directory = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(START));
    let app = clocked(directory.path(), clock.clone());
    let source = "export const on = {cron: '* * * * *'}; async function main() { return 2; }";
    let saved = call(&app, save("tick", Some(source), Some(1), Some(0))).await;
    assert_eq!(saved["kind"], "temporary");
    let automation = || app.workflows.list_automations(Some("tick")).unwrap().remove(0);
    let first = automation().next_fire_at_ms.unwrap();
    assert!(first > START && first <= START + 60_000, "{first}");

    let later = START + 2 * DAY;
    clock.store(later, Ordering::SeqCst);
    app.tick_cron_automations_at(later);
    assert!(app.jobs.list().unwrap().is_empty(), "an archived cron fired");
    let automations = call(&app, catalog::Request::Workflow(catalog::Workflow::Automations { instance_ref: None, name: Some("tick".into()) })).await;
    assert_eq!(automations["automations"][0]["archived"], true, "{automations}");

    let back = call(&app, save("tick", None, Some(1), None)).await;
    assert_eq!((back["kind"].as_str(), back["expires_at_ms"].as_u64()), (Some("temporary"), Some(later + DAY)));
    assert_eq!(back["workflow"]["revision"], saved["workflow"]["revision"], "a change of kind is not a revision");
    let next = automation().next_fire_at_ms.unwrap();
    assert!(next > later, "missed time {next} kept");
    app.tick_cron_automations_at(later);
    assert!(app.jobs.list().unwrap().is_empty(), "the missed cron fired late");
    clock.store(next, Ordering::SeqCst);
    app.tick_cron_automations_at(next);
    assert_eq!(app.jobs.list().unwrap().len(), 1);
}

#[tokio::test]
async fn permanent_and_old_definitions_stay_listed_and_keep_firing() {
    let directory = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(START));
    let app = clocked(directory.path(), clock.clone());
    let lasting = call(&app, save("lasting", Some("async function main() { return 3; }"), Some(0), Some(0))).await;
    assert_eq!((lasting["kind"].as_str(), lasting["expires_at_ms"].is_null()), (Some("permanent"), true));
    let cron = app.workflows.save_source("old-cron", "export const on = {cron: '* * * * *'}; async function main() {}", Some(0)).unwrap();
    assert_eq!(cron.keep_days, Some(0), "a new workflow with a trigger is permanent");
    app.workflows.save_source("old-script", "async function main() {}", Some(0)).unwrap();
    // Definitions saved by an older herder carry no kind.
    let mut file = app.workflows.read_to_change().unwrap();
    for workflow in file.workflows.iter_mut().filter(|workflow| workflow.name.starts_with("old-")) {
        workflow.keep_days = None;
        workflow.updated_at_ms = 1;
    }
    app.workflows.write(&file).unwrap();

    let far = START + 1000 * DAY;
    clock.store(far, Ordering::SeqCst);
    let live = call(&app, list(None)).await;
    assert_eq!((names(&live), live["archived"].as_u64()), (vec!["lasting".to_owned(), "old-cron".into(), "old-script".into()], Some(0)));
    assert!(live["workflows"].as_array().unwrap().iter().all(|row| row["kind"] == "permanent"), "{live}");
    app.tick_cron_automations_at(far);
    assert_eq!(app.jobs.list().unwrap().len(), 1, "an old cron keeps firing");
}

#[tokio::test]
async fn a_change_of_kind_alone_checks_name_revision_and_arguments() {
    let directory = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(START));
    let app = clocked(directory.path(), clock.clone());
    assert_eq!(refused(&app, save("missing", None, Some(0), None)).await, "workflow_not_found");
    assert_eq!(refused(&app, save("x", None, None, None)).await, "workflow_source_required");
    assert_eq!(refused(&app, save("x", Some("async function main() {}"), Some(366), None)).await, "workflow_invalid_keep_days");
    let saved = call(&app, save("x", Some("async function main() {}"), None, Some(0))).await;
    let revision = saved["workflow"]["revision"].as_u64().unwrap();
    assert_eq!(refused(&app, save("x", None, Some(0), Some(revision + 5))).await, "workflow_revision_conflict");
    let kept = call(&app, save("x", None, Some(0), Some(revision))).await;
    assert_eq!((kept["kind"].as_str(), kept["workflow"]["revision"].as_u64()), (Some("permanent"), Some(revision)));
    assert_eq!(app.workflows.revisions("x").unwrap().len(), 1);
    // An old definition set temporary is not used by that change: it is archived at once.
    clock.store(START + 30 * DAY, Ordering::SeqCst);
    let temporary = call(&app, save("x", None, Some(7), None)).await;
    assert_eq!(temporary["expires_at_ms"], json!(START + 7 * DAY));
    assert_eq!(call(&app, list(None)).await["archived"], 1);
    // Saved again without keep_days, an existing workflow keeps its kind.
    let edited = call(&app, save("x", Some("async function main() { return 9; }"), None, None)).await;
    assert_eq!((edited["kind"].as_str(), edited["expires_at_ms"].as_u64()), (Some("temporary"), Some(START + 37 * DAY)));
}
