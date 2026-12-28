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
}
impl BoundedFreshRootCreate for FixtureNative {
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
    let native = FixtureNative {instance, creates:AtomicUsize::new(0), refuse:false};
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
                &json!({"code":"create_not_sent","effect":"none"})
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
