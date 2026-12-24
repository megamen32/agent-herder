use super::declarations::*;
use super::*;
use crate::application::lease_queue;

impl ProcessResourceApplication {
    pub(super) fn snapshot(
        &self,
        descriptor: ResourceDescriptor,
        now: impl FnOnce() -> Result<u128, ()>,
    ) -> io::Result<Value> {
        let authority = &self.config.resources;
        let resource_ref = descriptor.resource_ref();
        let owner = claim::read_current(authority, resource_ref, Authorization::Authorized)?;
        let live = match &owner {
            Some(owner) => match claim::read_live_by_claim_id(
                authority,
                resource_ref,
                Authorization::Authorized,
                &owner.claim_id,
            ) {
                Ok(current) => current.is_some(),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    false
                }
                Err(error) => return Err(error),
            },
            None => false,
        };
        let migration = crate::ownership::migration_hold::read(
            authority,
            resource_ref,
            Authorization::Authorized,
        )?;
        let occupancy =
            claim::read_execution_binding(authority, resource_ref, Authorization::Authorized)?;
        let (dir, _) =
            authority.read_local_resource_marker(resource_ref, Authorization::Authorized)?;
        let declarations = (|| {
            let now_ms = now().map_err(|_| io::Error::other("system clock unavailable"))?;
            self.read_declarations(&dir, resource_ref)?
                .into_iter()
                .map(|record| {
                    let expired =
                        declaration_expiry(&record.expires_at, now_ms)? == ExpiryDecision::Expired;
                    Ok(json!({"declaration":record,"expired":expired,"advisory":true}))
                })
                .collect::<io::Result<Vec<_>>>()
        })();
        let mut snapshot = json!({"resource":descriptor,"claim":owner,"claim_live":live,
            "execution_binding":occupancy,"migration_occupancy":migration,"declarations":[]});
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        if let Some(lease) = lease_queue::peek(
            &lease_queue::directory(),
            &resource_ref.0,
            seconds.map_or(0, |now| now.as_secs()),
        ) {
            snapshot["lease"] = lease;
        }
        // Optional coordination metadata must not hide canonical ownership or
        // make one unavailable declaration store fail the entire resource list.
        match declarations {
            Ok(records) => snapshot["declarations"] = json!(records),
            Err(error) => {
                snapshot["declarations_unavailable"] = json!(true);
                snapshot["declarations_error"] = json!(error.to_string());
            }
        }
        Ok(snapshot)
    }
}
