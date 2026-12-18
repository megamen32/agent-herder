use super::*;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyRecoveryHandoff {
    #[serde(default, deserialize_with = "explicit_cohort")]
    pub(in crate::application::scoped_stop) native_sessions: Option<BTreeSet<String>>,
    #[serde(default, deserialize_with = "explicit_workspaces")]
    pub(in crate::application::scoped_stop) workspaces: BTreeSet<WorkspaceChannel>,
    // Wait status receives a clone of this profile before recovery is composed.
    // Both consumers use the same instance-bound reader.
    #[serde(skip)]
    pub(in crate::application::scoped_stop) workspace_probe:
        Arc<OnceLock<Arc<dyn RecoveryWorkspaceProbe>>>,
    #[serde(default)]
    pub(in crate::application::scoped_stop) instance_wide: bool,
    pub(in crate::application::scoped_stop) activation_file: PathBuf,
    pub(in crate::application::scoped_stop) human_stops: PathBuf,
    pub(in crate::application::scoped_stop) human_requests: PathBuf,
    pub(in crate::application::scoped_stop) choices: PathBuf,
    pub(in crate::application::scoped_stop) unfinished_sessions: PathBuf,
}

#[derive(Clone, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceChannel {
    pub(in crate::application::scoped_stop) cwd: String,
    pub(in crate::application::scoped_stop) provider: String,
}

impl WorkspaceChannel {
    pub(in crate::application::scoped_stop) fn valid(&self) -> bool {
        super::super::registration::canonical_nested_workspace_path(&self.cwd).as_deref()
            == Some(&self.cwd)
            && super::super::session_recovery::route_id(&self.provider)
    }
}

/// Metadata from the same addressed owner. A missing or incomplete observation
/// cannot identify the workspace to the compatibility writer.
pub trait RecoveryWorkspaceProbe: RecoveryControl {
    fn read_workspace(&self, _target: &SessionAddress) -> Result<WorkspaceChannel, ReadError> {
        Err(ReadError("native workspace probe unavailable".into()))
    }
}

pub(in crate::application::scoped_stop) fn explicit_workspaces<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<BTreeSet<WorkspaceChannel>, D::Error> {
    use serde::de::Error;
    let entries = Vec::<WorkspaceChannel>::deserialize(de)?;
    if entries.is_empty() {
        return Err(D::Error::custom("empty workspace transfer"));
    }
    let mut workspaces = BTreeSet::new();
    for entry in entries {
        if !entry.valid() || !workspaces.insert(entry) {
            return Err(D::Error::custom("invalid or duplicate workspace channel"));
        }
    }
    Ok(workspaces)
}

pub(in crate::application::scoped_stop) fn explicit_cohort<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<BTreeSet<String>>, D::Error> {
    // A missing cohort selects the explicit scope. JSON null is not a cohort.
    BTreeSet::deserialize(de).map(Some)
}

pub(in crate::application::scoped_stop) fn valid_native_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
}
