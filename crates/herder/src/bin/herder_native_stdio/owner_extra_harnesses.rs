//! Compose message and model readers from the same selected owner profile.
use super::owner_policy::models::{Reader, Source};
use herder::domain::address::InstanceRef;
use std::time::Duration;

#[path = "owner_extra_harnesses/ports.rs"]
mod ports;
pub use ports::{BoundMessages, Profile};

pub struct Mounted {
    pub models: Reader,
    pub messages: Result<Option<BoundMessages>, ()>,
}

impl Mounted {
    pub fn from_owner(
        owner: &super::scoped_profile::OwnerProfile,
        instance: InstanceRef,
    ) -> Option<Self> {
        use std::{path::PathBuf, process::Command};
        let home = &owner.code_home;
        let timeout = Duration::from_secs(10);
        use super::owner_enroll::profiles::{Reader as Binding, profile};
        let profile = match profile(&owner.kind).reader {
            Binding::Archive => Profile::QoderArchive {
                directory: home.join(".qoder"),
            },
            Binding::Yaml => Profile::FastAgent {
                home: owner
                    .ahap_env
                    .get("FAST_AGENT_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".fast-agent")),
            },
            Binding::Store => Profile::MiniMaxStore {
                sessions: home.join(".minimax/v2/sessions"),
            },
            reader @ (Binding::Mcp | Binding::Acp) => {
                let mut command = Command::new(&owner.executable);
                command
                    .current_dir(&owner.cwd)
                    .env_clear()
                    .env("HOME", home)
                    .env("PATH", "/usr/local/bin:/usr/bin:/bin");
                if reader == Binding::Mcp {
                    command
                        .env("HERMES_HOME", home.join(".hermes"))
                        .args(["mcp", "serve"]);
                    Profile::Hermes { command }
                } else {
                    Profile::Acp {
                        profile: owner.instance.clone(),
                        cwd: owner.cwd.clone(),
                        command,
                    }
                }
            }
            Binding::External => Profile::External(herder::adapters::ahap::AhapConfig {
                instance_id: instance.instance_id.clone(),
                harness: owner
                    .ahap_env
                    .get("AHAP_HARNESS")
                    .cloned()
                    .unwrap_or_else(|| owner.kind.clone()),
                executable: owner.executable.clone(),
                cwd: owner.cwd.clone(),
                args: owner
                    .ahap_script
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                env: vec![("HOME".into(), home.to_string_lossy().into_owned())],
                timeout,
            }),
            _ => return None,
        };
        Some(Self::open(instance, Some(profile), timeout))
    }

    pub fn open(instance: InstanceRef, profile: Option<Profile>, timeout: Duration) -> Self {
        let source = match profile.as_ref() {
            Some(Profile::FastAgent { home }) => Source::FastAgent(home.join("fast-agent.yaml")),
            _ => Source::Unavailable,
        };
        Self {
            models: Reader::new(source),
            messages: BoundMessages::open(instance, profile, timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::owner_policy::OwnerPolicy;
    use super::{Mounted, Profile};
    use herder::{
        auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
        domain::address::{InstanceRef, NodeRef},
        mcp::catalog::{Discover, Request},
    };
    use std::fs;
    #[tokio::test]
    async fn selected_profile_models() {
        let home = std::env::temp_dir().join(format!("extra-owner-models-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        std::fs::write(home.join("fast-agent.yaml"), "default_model: qa-selected\n").unwrap();
        for (profile, expected) in [
            (
                Profile::FastAgent { home: home.clone() },
                Some("qa-selected"),
            ),
            (
                Profile::QoderArchive {
                    directory: home.clone(),
                },
                None,
            ),
        ] {
            let instance = InstanceRef {
                node: NodeRef("local".into()),
                instance_id: "qa".into(),
            };
            let mounted = Mounted::open(
                instance.clone(),
                Some(profile),
                std::time::Duration::from_secs(1),
            );
            assert!(matches!(mounted.messages, Ok(Some(_))));
            let reader = mounted.models;
            let principal = PrincipalId("qa-owner".into());
            let policy = OwnerPolicy {
                callback_cache: Default::default(),
                principal: principal.clone(),
                instance,
                harness: if expected.is_some() {
                    "fast-agent"
                } else {
                    "qoder"
                }
                .into(),
                generation: "qa".into(),
                db: home.join("unused.db"),
                gate: home.join("unused.gate"),
                semantic_profile: None,
                existing_sessions: vec![],
            };
            let who = ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal { id: principal }),
                None,
            );
            let req = Request::Discover(Discover::Models {
                instance_ref: Some("qa".into()),
                name: None, include_all: None, limit: None, cursor: None,
            });
            let reply = reader
                .call(&who, &req, &policy)
                .await
                .unwrap()
                .structured_content
                .unwrap();
            assert_eq!(reply["models"][0]["id"].as_str(), expected);
            assert_eq!(
                reply["source"],
                if expected.is_some() {
                    "config"
                } else {
                    "unavailable"
                }
            );
        }
        fs::remove_dir_all(home).unwrap();
    }
}
