//! Model catalog, quota, and observed-model data types.

use crate::domain::address::InstanceRef;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: Option<String>,
    /// Provider-reported token limits; `None` means the source did not report it.
    pub context_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCatalog {
    pub instance: InstanceRef,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCatalogError {
    Source(String),
    InstanceMismatch {
        expected: InstanceRef,
        observed: InstanceRef,
    },
    EmptyModelId,
    DuplicateModelId(String),
}

impl std::fmt::Display for ModelCatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source(message) => write!(f, "model catalog source failed: {message}"),
            Self::InstanceMismatch { .. } => {
                f.write_str("model catalog belongs to a different instance")
            }
            Self::EmptyModelId => f.write_str("model catalog contains an empty model ID"),
            Self::DuplicateModelId(id) => {
                write!(f, "model catalog contains duplicate model ID {id:?}")
            }
        }
    }
}

impl std::error::Error for ModelCatalogError {}

/// The legacy quota reader reports these states; absence of telemetry is not
/// a zero allowance and does not establish an unlimited allowance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuotaState {
    Reported,
    Exhausted,
    Unknown,
}

/// A numeric allowance or unlimited status must be explicitly reported by the
/// source. The legacy state alone does not establish either value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuotaAllowance {
    Unknown,
    Limited(u64),
    Unlimited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderQuota {
    pub provider: String,
    pub state: QuotaState,
    pub allowance: QuotaAllowance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaSnapshot {
    pub instance: InstanceRef,
    pub providers: Vec<ProviderQuota>,
    /// Milliseconds since the Unix epoch, supplied by the source.
    pub checked_at_ms: u64,
    /// Provider deadline, distinct from the local cache freshness window.
    pub valid_until_ms: Option<u64>,
}

/// Consumer-facing model fields. Only provider observations populate optional fields.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing)]
    pub is_default: bool,
}

impl ObservedModel {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.trim().into(),
            context_tokens: None,
            output_tokens: None,
            is_default: false,
        }
    }
}
