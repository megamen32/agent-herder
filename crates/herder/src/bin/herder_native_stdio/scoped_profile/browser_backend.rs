use super::OwnerProfile;
use herder::adapters::external_registry::Backend;

impl OwnerProfile {
    pub(crate) fn canonical_chat_owner(&self) -> bool {
        super::adapter(&self.kind).browser_backend
            && self
                .ahap_env
                .get("AHAP_BROWSER_TRANSPORT")
                .is_some_and(|s| s == "bezbrowser")
    }
}

// An explicit backend must agree with the provisioned process. Never replace
// a running owner or reinterpret an existing native profile as a script.
pub(super) fn matches_binding(owner: &OwnerProfile) -> bool {
    match owner.adapter_backend {
        None => true,
        Some(_) if !super::adapter(&owner.kind).browser_backend => false,
        Some(Backend::Ts) => owner.ahap_script.is_some(),
        Some(Backend::Rust) => {
            owner.ahap_script.is_none()
                && owner
                    .ahap_env
                    .get("AHAP_BROWSER_TRANSPORT")
                    .is_some_and(|s| s == "bezbrowser")
        }
    }
}

#[test]
fn explicit_backend_does_not_fall_through_to_another_writer() {
    for kind in ["chatgpt", "zai"] {
        let mut profile = serde_json::json!({"kind":kind,"principal":"qa","node":"node",
            "instance":"qa","executable":"/runner","code_home":"/home","cwd":"/work",
            "ahap_env":{"AHAP_BROWSER_TRANSPORT":"bezbrowser"}});
        let valid =
            |v: &serde_json::Value| matches_binding(&serde_json::from_value(v.clone()).unwrap());
        assert!(valid(&profile));
        assert!(
            serde_json::from_value::<OwnerProfile>(profile.clone())
                .unwrap()
                .canonical_chat_owner()
        );
        profile["adapter_backend"] = "rust".into();
        assert!(valid(&profile));
        profile["ahap_env"]["AHAP_BROWSER_TRANSPORT"] = "direct-cdp".into();
        assert!(
            !serde_json::from_value::<OwnerProfile>(profile.clone())
                .unwrap()
                .canonical_chat_owner()
        );
        assert!(!valid(&profile));
        profile["ahap_env"]["AHAP_BROWSER_TRANSPORT"] = "bezbrowser".into();
        profile["ahap_script"] = "/runner.js".into();
        assert!(!valid(&profile));
        profile["adapter_backend"] = "ts".into();
        assert!(valid(&profile));
        profile["ahap_script"] = serde_json::Value::Null;
        assert!(!valid(&profile));
    }
}
