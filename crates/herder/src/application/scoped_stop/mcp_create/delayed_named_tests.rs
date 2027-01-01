//! Synthetic named-create boundary: a delayed request is not a durable refusal.
use super::ScopedCreateApplication;
use crate::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, CodexCreateOptions,
            ScopeGenerationIssuer, ScopedAuthority, create_prompt::NoAdditionalGrant,
        },
        target::{RegistryUnavailable, SessionRefIssuer},
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SessionSnapshot, SubmitError,
        },
        address::{InstanceRef, NodeRef, SessionAddress, SessionRef},
    },
    mcp::{
        catalog::{self, Request},
        transport::ApplicationPort,
    },
    store::{slow_disk::owner_store, v4_fixture},
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct FixtureNative {
    instance: InstanceRef,
    creates: AtomicUsize,
    refuse: bool,
    models: Vec<String>,
    catalog_probe: Option<Box<dyn Fn() + Send + Sync>>,
}
impl BoundedFreshRootCreate for FixtureNative {
    fn account_create_models(&self) -> Vec<String> {
        if let Some(probe) = &self.catalog_probe { probe(); }
        self.models.clone()
    }

    fn supports_child_create(&self) -> bool { !self.refuse }
    fn create_child(&self, parent: &str, _: &str, prompt: &str) -> Result<NativeReceipt, SubmitError> {
        assert_eq!((parent, prompt), ("fixture-native", "start"));
        self.creates.fetch_add(1, Ordering::SeqCst);
        Ok(NativeReceipt {
            target: SessionAddress {instance:self.instance.clone(), native_session_id:"replies".into()},
            native_id:"root-message".into(),
        })
    }
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        unreachable!("named create must use its exact options")
    }
    fn create_root_with_options(
        &self,
        _: &str,
        specification: &str,
        options: &CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        assert_eq!(specification, "fixture-child");
        assert_eq!(options.name.as_deref(), Some("fixture-child"));
        assert_eq!(options.model.as_deref(), self.models.last().map(String::as_str));
        self.creates.fetch_add(1, Ordering::SeqCst);
        if self.refuse {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "fixture refusal".into(),
            });
        }
        Ok(SessionAddress {
            instance: self.instance.clone(),
            native_session_id: "fixture-native".into(),
        })
    }
}
impl SessionRefIssuer for FixtureNative {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef(if self.creates.load(Ordering::SeqCst) == 0 { "fixture-issued" } else { "child" }.into()))
    }
}
impl ScopeGenerationIssuer for FixtureNative {
    fn issue(&self) -> Result<String, ()> {
        Ok(format!("scope-{}", self.creates.load(Ordering::SeqCst)))
    }
}
impl BoundedNativeHandoff for FixtureNative {
    fn submit_bounded(
        &self,
        _: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        panic!("named create must not send a prompt")
    }
}
impl NativeSessionReader for FixtureNative {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        panic!("recovery must use stored receipt")
    }
    async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
        panic!("recovery must use stored receipt")
    }
}
fn named(recover_only: bool) -> Request {
    Request::Create(catalog::Create::Named {
        instance_ref: "fixture-instance".into(),
        name: "fixture-child".into(),
        title: None,
        recover_only,
        cwd: "/tmp".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
    })
}

#[tokio::test]
async fn child_create_recovers_the_first_post_without_a_second_send() {
    use crate::application::{scoped_stop::create_prompt::{create_with_options, CreatePromptOutcome}, target::CreateRequest};
    let (_root, path, gate) = v4_fixture();
    drop(gate);
    owner_store(&path);
    let authority = ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into()).unwrap();
    let instance = InstanceRef {node:NodeRef("fixture-node".into()), instance_id:"fixture-instance".into()};
    let principal = PrincipalId("fixture-owner".into());
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {id:principal.clone()}), None);
    let mut grants = vec![Grant {principal:principal.clone(), action:Action::Write,
        resource:PrivateResource::Resource(format!("instance:{}",serde_json::to_string(&instance).unwrap()))}];
    for (id, action) in [("fixture-issued", Action::Read), ("fixture-issued", Action::Write), ("child", Action::Write)] {
        grants.push(Grant {principal:principal.clone(), action, resource:PrivateResource::Session(SessionRef(id.into()))});
    }
    let native = FixtureNative {instance, creates:AtomicUsize::new(0), refuse:false, models: vec![], catalog_probe: None};
    let parent = CreateRequest {intent_id:"parent",task_id:"parent-task",request_key:"room",specification:"fixture-child",now:"now",retain_until:"later"};
    authority.create_bound_root(&identity,&grants,&native,&native,&native,&parent.into_payload_request(),
        &CodexCreateOptions {name:Some("fixture-child".into()),..Default::default()}).unwrap();
    let options = CodexCreateOptions {parent:Some("fixture-issued".into()),..Default::default()};
    for replay in [false,true] {
        let request = CreateRequest {intent_id:"inside",task_id:"child-task",request_key:"inside",specification:"start",now:"now",retain_until:"later"};
        let outcome = create_with_options(&authority,&identity,&grants,&native,&native,&native,&native,&native,&NoAdditionalGrant,request,&options,true,None).await.unwrap();
        assert!(matches!(&outcome, CreatePromptOutcome::Admitted {session,receipt,recovered} if session.0=="child" && receipt.native_id=="root-message" && *recovered==replay), "{outcome:?}");
    }
    assert_eq!(native.creates.load(Ordering::SeqCst),2);
}

/// Server-100, 30.12 06:22: a project that refuses the account looked like an unknown outcome, was
/// asked for five times and ended as "attempt limit reached", and no other place was tried.
#[tokio::test]
async fn a_named_create_says_that_the_project_refuses_the_account() {
    use crate::application::coordination::channel_store::ChannelStore;
    let (_root, path, gate) = v4_fixture();
    drop(gate);
    owner_store(&path);
    let settings = tempfile::tempdir().unwrap();
    std::fs::write(settings.path().join("worker-models.json"), json!({
        "accountPlaces": {"gpt/one": ["fixture-instance"]}, "projects": {"tmp": {"exceptAccounts": ["gpt/one"]}},
    }).to_string()).unwrap();
    let authority = ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into()).unwrap()
        .with_account_limits(Some(ChannelStore::new(settings.path())));
    let instance = InstanceRef {node:NodeRef("fixture-node".into()), instance_id:"fixture-instance".into()};
    let principal = PrincipalId("fixture-owner".into());
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {id:principal.clone()}), None);
    let grants = vec![Grant {principal, action:Action::Write,
        resource:PrivateResource::Resource(format!("instance:{}",serde_json::to_string(&instance).unwrap()))}];
    let native = Arc::new(FixtureNative {instance, creates:AtomicUsize::new(0), refuse:false, models: vec![], catalog_probe: None});
    let app = ScopedCreateApplication::new(Arc::new(authority),"fixture-instance".into(),grants,native.clone(),native.clone(),
        native.clone(),native.clone(),native.clone(),Arc::new(NoAdditionalGrant),"later".into()).ok().unwrap();
    let body = app.call(&identity, named(false)).await.unwrap().structured_content.unwrap();
    assert_eq!((&body["code"], &body["effect"]), (&json!("create_not_sent"), &json!("none")), "{body}");
    assert!(body["message"].as_str().unwrap().starts_with("account_not_allowed: project tmp"), "{body}");
    assert_eq!(native.creates.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn delayed_named_create_missing_is_not_a_terminal_refusal() {
    for refuse in [false, true] {
        let (_root, path, gate) = v4_fixture();
        drop(gate);
        owner_store(&path);
        let authority = Arc::new(
            ScopedAuthority::new(
                path.clone(),
                path.with_file_name("gate"),
                "v5-fixture".into(),
            )
            .unwrap(),
        );
        let instance = InstanceRef {
            node: NodeRef("fixture-node".into()),
            instance_id: "fixture-instance".into(),
        };
        let principal = PrincipalId("fixture-owner".into());
        let identity = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: principal.clone(),
            }),
            None,
        );
        let grants = vec![Grant {
            principal,
            resource: PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(&instance).unwrap()
            )),
            action: Action::Write,
        }];
        let native = Arc::new(FixtureNative {
            instance,
            creates: AtomicUsize::new(0),
            refuse,
            models: vec![],
            catalog_probe: None,
        });
        let app = Arc::new(
            ScopedCreateApplication::new(
                authority,
                "fixture-instance".into(),
                grants,
                native.clone(),
                native.clone(),
                native.clone(),
                native.clone(),
                native.clone(),
                Arc::new(NoAdditionalGrant),
                "later".into(),
            )
            .ok()
            .unwrap(),
        );
        // The original request is delayed before reaching durable authority.
        // Cancel first asks recover-only on the identical owner/name/cwd.
        let (release, delayed) = tokio::sync::oneshot::channel();
        let late_app = app.clone();
        let late_identity = identity.clone();
        let late = tokio::spawn(async move {
            delayed.await.unwrap();
            late_app.call(&late_identity, named(false)).await.unwrap()
        });
        let missing = app.call(&identity, named(true)).await.unwrap();
        assert_eq!(native.creates.load(Ordering::SeqCst), 0);
        release.send(()).unwrap();
        let original = late.await.unwrap();
        let observed = app.call(&identity, named(true)).await.unwrap();
        assert_eq!(
            native.creates.load(Ordering::SeqCst),
            1,
            "recovery never creates"
        );
        if refuse {
            assert_eq!(
                observed.structured_content.as_ref().unwrap(),
                &json!({"code":"create_not_sent","effect":"none","message":"fixture refusal"})
            );
        } else {
            assert_eq!(
                observed.structured_content.as_ref().unwrap()["session_ref"],
                "fixture-issued"
            );
            assert_eq!(
                original.structured_content.as_ref().unwrap()["session_ref"],
                "fixture-issued"
            );
        }
        assert_eq!(missing.is_error, Some(true));
        let absent = missing.structured_content.unwrap();
        assert_eq!(
            absent["effect"], "unknown",
            "a missing read cannot terminate cancellation before the delayed create settles"
        );
        assert_eq!(absent["code"], "create_outcome_unknown");
    }
}

#[tokio::test]
async fn named_start_must_resolve_an_account_in_every_harness() {
    use crate::application::coordination::channel_store::ChannelStore;

    let harnesses = ["opencode", "fast-agent", "codex", "chatgpt", "claude-code"];
    let settings = tempfile::tempdir().unwrap();
    let project = settings.path().join("restricted");
    let free = settings.path().join("free");
    for folder in [&project, &free] {
        std::fs::create_dir(folder).unwrap();
    }
    let places = |model| harnesses.map(|harness| format!("{harness}/{model}"));
    let config = settings.path().join("worker-models.json");
    let rules = json!({
        "accountPlaces": {"gpt/allowed": places("pool/allowed"), "gpt/denied": places("pool/denied")},
        "projects": {"restricted": {"folder": project, "onlyAccounts": ["gpt/allowed"]}},
    });
    let principal = PrincipalId("fixture-owner".into());
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: principal.clone() }), None);
    for harness in harnesses {
        for (can_bind_model, during_catalog) in [(false, "none"), (true, "none"), (true, "policy"), (true, "unreadable"), (true, "stop")] {
            std::fs::write(&config, rules.to_string()).unwrap();
            let (_root, path, gate) = v4_fixture();
            drop(gate);
            owner_store(&path);
            let authority = Arc::new(
                ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into())
                    .unwrap()
                    .with_account_limits(Some(ChannelStore::new(settings.path()))),
            );
            let instance = InstanceRef { node: NodeRef("fixture-node".into()), instance_id: harness.into() };
            let resource = PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&instance).unwrap()));
            let grants = vec![Grant { principal: principal.clone(), action: Action::Write, resource }];
            let models = if can_bind_model {
                ["pool/unmapped", "pool/denied", "pool/allowed"].map(str::to_owned).to_vec()
            } else {
                vec![]
            };
            let catalog_reads = Arc::new(AtomicUsize::new(0));
            let reads = catalog_reads.clone();
            let independent_write = authority.clone();
            let mut changed_rules = rules.clone();
            changed_rules["projects"]["restricted"]["onlyAccounts"] = json!(["gpt/unavailable"]);
            let path = config.clone();
            let stop_identity = identity.clone();
            let stop_grants = vec![Grant {
                principal: principal.clone(),
                action: Action::Write,
                resource: PrivateResource::Resource("humanstop:global".into()),
            }];
            // A real unrelated authority operation must be able to acquire the
            // gate while the adapter is still obtaining its model catalog.
            let catalog_probe = Box::new(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                let other = independent_write.lock_bounded(std::time::Duration::ZERO);
                assert!(other.is_ok(), "a catalog read must not hold the canonical write gate");
                drop(other);
                match during_catalog {
                    "policy" => std::fs::write(&path, changed_rules.to_string()).unwrap(),
                    "unreadable" => std::fs::write(&path, "{").unwrap(),
                    "stop" => {
                        independent_write.stop(
                            &stop_identity, &stop_grants, "global", "fixture owner stop", "now",
                        ).unwrap();
                    }
                    _ => {}
                }
            });
            let native = Arc::new(FixtureNative { instance, creates: AtomicUsize::new(0), refuse: false, models, catalog_probe: Some(catalog_probe) });
            let app = ScopedCreateApplication::new(
                authority, harness.into(), grants, native.clone(), native.clone(),
                native.clone(), native.clone(), native.clone(), Arc::new(NoAdditionalGrant), "later".into(),
            ).unwrap();
            let request = |cwd: &std::path::Path| Request::Create(catalog::Create::Named {
                instance_ref: harness.into(), cwd: cwd.to_str().unwrap().into(), name: "fixture-child".into(),
                title: None, recover_only: false, model: None, reasoning_effort: None, service_tier: None,
            });
            let start = async |cwd: &std::path::Path| {
                app.call(&identity, request(cwd)).await.unwrap().structured_content.unwrap()
            };
            let reply = start(&project).await;
            if during_catalog != "none" {
                if during_catalog == "stop" {
                    assert!(reply.get("session_ref").is_none(), "{harness}: {reply}");
                } else {
                    assert_eq!((&reply["code"], &reply["effect"]), (&json!("create_not_sent"), &json!("none")), "{harness}: {reply}");
                }
                assert_eq!(native.creates.load(Ordering::SeqCst), 0);
                assert_eq!(catalog_reads.load(Ordering::SeqCst), 1);
                continue;
            }
            if can_bind_model {
                // The fixture asserts that the allowed model was sent, not just planned.
                assert_eq!(reply["session_ref"], "fixture-issued", "{harness}: {reply}");
                let replay = start(&project).await;
                assert_eq!(replay["session_ref"], reply["session_ref"], "{harness}: {replay}");
            } else {
                assert_eq!((&reply["code"], &reply["effect"]), (&json!("create_not_sent"), &json!("none")), "{harness}: {reply}");
                let message = reply["message"].as_str().unwrap();
                assert!(message.contains("account_not_allowed: project restricted"), "{harness}: {reply}");
                assert!(message.contains("account could not be determined"), "{harness}: {reply}");
                assert_eq!(native.creates.load(Ordering::SeqCst), 0);
                assert_eq!(start(&free).await["session_ref"], "fixture-issued", "{harness}");
            }
            assert_eq!(native.creates.load(Ordering::SeqCst), 1, "{harness}");
            assert_eq!(catalog_reads.load(Ordering::SeqCst), 1, "{harness}: replay or unrestricted launch must not read catalog");
        }
    }
}
