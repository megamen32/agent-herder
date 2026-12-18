use super::*;

#[derive(Deserialize)]
pub(super) struct Envelope<T> {
    pub(super) data: T,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(super) enum ActiveDrain {
    Running,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(super) struct ModelRef {
    #[serde(rename = "providerID")]
    pub(super) provider: String,
    pub(super) id: String,
    pub(super) variant: Option<String>,
}

impl ModelRef {
    pub(super) fn matches(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.id == other.id
            && self.variant.as_deref().unwrap_or("default")
                == other.variant.as_deref().unwrap_or("default")
    }
}

#[derive(Deserialize, Eq, PartialEq)]
pub(super) struct SessionTime {
    pub(super) created: u64,
    pub(super) updated: u64,
    pub(super) busy: Option<u64>,
    pub(super) idle: Option<u64>,
    pub(super) archived: Option<u64>,
}

#[derive(Deserialize, Eq, PartialEq)]
pub(super) struct Location {
    pub(super) directory: String,
}

#[derive(Deserialize, Eq, PartialEq)]
pub(super) struct Session {
    pub(super) id: String,
    #[serde(rename = "projectID")]
    pub(super) project_id: String,
    #[serde(rename = "parentID")]
    pub(super) parent_id: Option<String>,
    pub(super) fork: Option<Value>,
    pub(super) revert: Option<Value>,
    pub(super) location: Location,
    pub(super) model: Option<ModelRef>,
    pub(super) outcome: Option<String>,
    pub(super) time: SessionTime,
}

pub(super) struct Observation {
    pub(super) boundary: RecoveryBoundary,
    pub(super) model: ModelRef,
    pub(super) idle_at: Option<u64>,
    pub(super) project_id: String,
}
