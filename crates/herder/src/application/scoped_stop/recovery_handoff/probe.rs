use super::*;

impl<T: RecoveryControl + super::super::session_recovery::RecoveryListing> RecoveryWorkspaceProbe
    for T
{
}

impl RecoveryWorkspaceProbe for CodexControl {
    fn read_workspace(&self, target: &SessionAddress) -> Result<WorkspaceChannel, ReadError> {
        let thread = self.read_snapshot_thread(target)?;
        let cwd = thread["cwd"]
            .as_str()
            .ok_or_else(|| ReadError("missing native cwd".into()))?;
        let provider = thread["modelProvider"]
            .as_str()
            .ok_or_else(|| ReadError("missing native provider".into()))?;
        Ok(WorkspaceChannel {
            cwd: cwd.into(),
            provider: provider.into(),
        })
    }
}
