//! The account limit of a project at the outer boundary: a create and a
//! further turn are refused before the adapter is asked to do anything.
use super::*;
use crate::{
    application::{
        coordination::channel_store::ChannelStore,
        target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
    },
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::{
        adapter::{NativeReceipt, SendMode},
        address::{InstanceRef, NodeRef, SessionAddress},
    },
    store::{slow_disk::owner_store, v4_fixture},
};
use std::cell::Cell;

fn address() -> SessionAddress {
    SessionAddress {
        instance: InstanceRef { node: NodeRef("node".into()), instance_id: "any-harness".into() },
        native_session_id: "native".into(),
    }
}

struct Native<'a> {
    instance: InstanceRef,
    folder: Option<String>,
    calls: Cell<usize>,
    catalog: Option<&'a dyn Fn() -> Vec<String>>,
}
impl BoundedFreshRootCreate for Native<'_> {
    fn account_create_models(&self) -> Vec<String> {
        self.catalog.map_or_else(Vec::new, |catalog| catalog())
    }
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn create_root_with_options(&self, key: &str, text: &str, _: &CodexCreateOptions) -> Result<SessionAddress, SubmitError> {
        self.create_root_bounded(key, text)
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        self.calls.set(self.calls.get() + 1);
        Ok(address())
    }
}
impl BoundedNativeHandoff for Native<'_> {
    fn session_place(&self, _: &SessionAddress) -> SessionPlace {
        SessionPlace { folder: self.folder.clone(), model: None }
    }
    fn submit_bounded(&self, plan: DispatchPlan, _: &str, _: &RequestKey) -> Result<Admission, SubmitError> {
        self.calls.set(self.calls.get() + 1);
        Ok(Admission::from(NativeReceipt { target: plan.target, native_id: "receipt".into() }))
    }
}
impl SessionRefIssuer for Native<'_> {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef("session".into()))
    }
}
impl ScopeGenerationIssuer for Native<'_> {
    fn issue(&self) -> Result<String, ()> {
        Ok("scope".into())
    }
}

#[test]
fn a_project_refuses_a_foreign_account_at_create_and_at_every_turn() {
    let (_root, path, gate) = v4_fixture();
    drop(gate);
    owner_store(&path);
    let dir = tempfile::tempdir().unwrap();
    // A worktree elsewhere belongs to the project of its repository.
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(tree.join("src")).unwrap();
    std::fs::write(tree.join(".git"), "gitdir: /w/films/.git/worktrees/tree\n").unwrap();
    let inside = tree.join("src").to_string_lossy().into_owned();
    // Git may store linked-worktree gitdir paths relative to the worktree.
    // Both worktrees have unrelated names and live outside the main project.
    let repo = dir.path().join("films");
    let relative_tree = |name: &str| {
        let worktree = dir.path().join(name);
        std::fs::create_dir_all(repo.join(".git/worktrees").join(name)).unwrap();
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(worktree.join(".git"), format!("gitdir: ../films/.git/worktrees/{name}\n")).unwrap();
        worktree.join("src").to_string_lossy().into_owned()
    };
    let relative_one = relative_tree("other-one");
    let relative_two = relative_tree("other-two");
    std::fs::write(dir.path().join("worker-models.json"), serde_json::json!({
        "accountPlaces": {"gpt/one": ["any-harness"], "gpt/two": ["other"]},
        "projects": {"films": {"onlyAccounts": ["gpt/two"]}},
    }).to_string()).unwrap();

    let authority = ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into())
        .unwrap()
        .with_account_limits(Some(ChannelStore::new(dir.path())));
    let alice = PrincipalId("alice".into());
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: alice.clone() }), None);
    let instance = serde_json::to_string(&address().instance).unwrap();
    let grant = |resource| Grant { principal: alice.clone(), resource, action: Action::Write };
    let grants = [
        grant(PrivateResource::Session(SessionRef("session".into()))),
        grant(PrivateResource::Resource(format!("instance:{instance}"))),
    ];
    let native = |folder: Option<&str>| Native {
        instance: address().instance,
        folder: folder.map(str::to_owned),
        calls: Cell::new(0),
        catalog: None,
    };
    let expected = "account_not_allowed: project films takes only gpt two, this session runs on gpt one";

    let create = |key: &str, folder: &str, control: &Native<'_>| {
        let intent = format!("create-{key}");
        let task = format!("task-{key}");
        let request = CreateRequest { intent_id: &intent, task_id: &task, request_key: key, specification: "text", now: "now", retain_until: "later" };
        let options = CodexCreateOptions { cwd: Some(folder.into()), ..Default::default() };
        authority.create_bound_root(&identity, &grants, control, control, control, &request.into_payload_request(), &options).unwrap()
    };
    let control = native(None);
    assert!(matches!(create("a", &inside, &control), CreateResult::DefinitelyNotSent { reason } if reason == expected));
    for (key, folder) in [("relative-one", &relative_one), ("relative-two", &relative_two)] {
        assert!(matches!(create(key, folder, &control), CreateResult::DefinitelyNotSent { reason } if reason == expected), "{folder}");
    }
    assert_eq!(control.calls.get(), 0, "nothing reaches the adapter");
    assert!(matches!(create("b", "/w/free", &control), CreateResult::Created(_)));

    let turn = |key: &str, control: &Native<'_>| {
        let target = address();
        let plan = || DispatchPlan { target: address(), mode: SendMode::Start, expected_turn: None };
        let binding = ReceiptBinding { intent_id: key, principal: "alice", target_ref: "session", request_key: key, address: &target };
        authority.prepare(&identity, &grants, &binding, "scope", &plan(), "message", &format!("turn-{key}"), "now", "later").unwrap().unwrap();
        assert!(authority.claim(&identity, &grants, &binding, "scope", &plan(), "message", "now").unwrap());
        let result = authority.handoff(&identity, &grants, &binding, "scope", plan(), "message", "now", control).unwrap();
        (result, control.calls.get())
    };
    let (refused, calls) = turn("t1", &native(Some(&inside)));
    assert!(matches!(&refused, DurableDispatch::DefinitelyNotSent(Some(reason)) if reason == expected), "{refused:?}");
    assert_eq!(calls, 0);
    for (key, folder) in [("turn-relative-one", &relative_one), ("turn-relative-two", &relative_two)] {
        let (refused, calls) = turn(key, &native(Some(folder)));
        assert!(matches!(&refused, DurableDispatch::DefinitelyNotSent(Some(reason)) if reason == expected), "{refused:?}");
        assert_eq!(calls, 0, "{folder}");
    }
    // Another project and a folder nobody can tell go on.
    assert_eq!(turn("t2", &native(Some("/w/free"))).1, 1);
    assert_eq!(turn("t3", &native(None)).1, 1);
}

#[test]
fn an_account_mapping_removed_during_catalog_lookup_cannot_admit_a_start() {
    use serde_json::json;

    let (_root, path, gate) = v4_fixture();
    drop(gate);
    owner_store(&path);
    let settings = tempfile::tempdir().unwrap();
    let project = settings.path().join("films");
    std::fs::create_dir(&project).unwrap();
    let write_settings = |places| {
        std::fs::write(
            settings.path().join("worker-models.json"),
            json!({
                "accountPlaces": places,
                "projects": {"films": {"folder": project, "onlyAccounts": ["gpt/allowed"]}},
            })
            .to_string(),
        )
        .unwrap();
    };
    write_settings(json!({"gpt/allowed": ["any-harness/pool/model"]}));

    let authority = ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into())
        .unwrap()
        .with_account_limits(Some(ChannelStore::new(settings.path())));
    let lookups = Cell::new(0);
    let list_catalog = || {
        lookups.set(lookups.get() + 1);
        let (gate, writer) = authority
            .lock_bounded(std::time::Duration::ZERO)
            .expect("catalog lookup must leave the canonical gate free");
        drop(writer);
        drop(gate);
        write_settings(json!({}));
        vec!["pool/model".into()]
    };
    let control = Native {
        instance: address().instance,
        folder: None,
        calls: Cell::new(0),
        catalog: Some(&list_catalog),
    };
    let principal = PrincipalId("alice".into());
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal { id: principal.clone() }),
        None,
    );
    let instance = serde_json::to_string(&control.instance).unwrap();
    let grants = [Grant {
        principal,
        resource: PrivateResource::Resource(format!("instance:{instance}")),
        action: Action::Write,
    }];
    let request = CreateRequest {
        intent_id: "create-a",
        task_id: "task-a",
        request_key: "a",
        specification: "text",
        now: "now",
        retain_until: "later",
    };
    let options = CodexCreateOptions {
        cwd: Some(project.to_str().unwrap().into()),
        ..Default::default()
    };
    let result = authority
        .create_bound_root(
            &identity,
            &grants,
            &control,
            &control,
            &control,
            &request.into_payload_request(),
            &options,
        )
        .unwrap();
    assert!(
        matches!(&result, CreateResult::DefinitelyNotSent { reason }
            if reason.starts_with("account_not_allowed: project films ")
                && reason.contains("account could not be determined")),
        "{result:?}"
    );
    assert_eq!(lookups.get(), 1, "evaluate the result of one catalog lookup");
    assert_eq!(control.calls.get(), 0, "no native create may use the stale mapping");
}
