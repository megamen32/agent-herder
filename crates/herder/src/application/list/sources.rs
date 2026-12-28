use super::*;
/// Trusted composition supplies an exhaustive inventory and exact opaque bindings.
/// An unavailable source stays in `sources` with no observation or an explicit
/// unavailable observation; cache contents do not establish availability.
#[derive(Clone)]
pub struct ListSource {
    pub node_ref: String,
    pub instance_ref: String,
    pub instance: InstanceRef,
    /// Exact server-issued ACL resource for this instance, never a request claim.
    pub acl_resource: String,
    pub observation: Option<InstanceAvailability>,
}

#[derive(Clone)]
pub struct ListRecord {
    pub session_ref: crate::domain::address::SessionRef,
    pub cached: CachedSession,
}

#[derive(Clone)]
pub struct ListInventory {
    pub sources: Vec<ListSource>,
    pub records: Vec<ListRecord>,
}

/// Opaque source bindings must be issued by the authoritative owner, not derived
/// from config IDs. Config IDs are used only to verify the native instance.
#[derive(Clone)]
pub struct ConfiguredSourceBinding {
    pub node_ref: String,
    pub instance_ref: String,
    pub instance: InstanceRef,
    pub acl_resource: String,
}

/// A native observation is separate from both configuration and ref binding.
#[derive(Clone)]
pub struct NativeListObservation {
    pub availability: InstanceAvailability,
    pub sessions: Vec<CachedSession>,
}

/// Read exactly one page from the existing OpenCode reader. A native cursor is
/// incomplete coverage; native project IDs are not opaque Herder project refs.
pub async fn collect_opencode_list(
    reader: &crate::adapters::opencode::read::OpenCodeSessionReader,
    observed_at: String,
    request_id: String,
) -> NativeListObservation {
    use crate::domain::adapter::SessionActivity;
    let instance = reader.instance().clone();
    match reader.list_sessions(request_id).await {
        Ok(page) => NativeListObservation {
            availability: InstanceAvailability {
                instance,
                availability: Availability::Available,
                observed_at: Some(observed_at.clone()),
                coverage: if page.next.is_some() {
                    SourceCoverage::Incomplete
                } else {
                    SourceCoverage::Complete
                },
            },
            sessions: page
                .sessions
                .into_iter()
                .map(|row| CachedSession {
                    project_ref: None,
                    snapshot: SessionSnapshot {
                        address: row.address,
                        human_stop: false,
                        activity: SessionActivity::Unknown,
                        capabilities: vec![],
                    },
                    observed_at: Some(observed_at.clone()),
                })
                .collect(),
        },
        Err(_) => NativeListObservation {
            availability: InstanceAvailability {
                instance,
                // Reader errors also include authorization, malformed data and
                // timeouts; they do not prove that the instance is offline.
                availability: Availability::Unknown,
                observed_at: Some(observed_at),
                coverage: SourceCoverage::Unknown,
            },
            sessions: vec![],
        },
    }
}
