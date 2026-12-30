use super::declarations::*;
use super::*;
use crate::{application::lease_queue, domain::resource::ResourceKind};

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

    /// What agents share: registered resources but for release records, and all
    /// that is held now. What cannot be read is named; the rest is still shown.
    pub(super) fn overview(&self, leases: &Path, now: u64) -> Value {
        let registered = registry::list(&self.config.resources, Authorization::Authorized);
        let held = lease_queue::resources(leases).or_else(|error| match error.kind() {
            io::ErrorKind::NotFound => Ok(Vec::new()),
            _ => Err(error),
        });
        let mut warnings: Vec<_> = [("registered resources", registered.as_ref().err()), ("who holds what", held.as_ref().err())]
            .into_iter()
            .filter_map(|(what, error)| error.map(|error| format!("{what}: unreadable, {error}")))
            .collect();
        let known = registered
            .unwrap_or_default()
            .into_iter()
            .filter(|resource| resource.kind != ResourceKind::Deployment && !resource.resource_ref().0.starts_with("build:"))
            .map(|resource| (resource.resource_ref().0.clone(), resource.external_ref))
            .collect();
        let live = held
            .unwrap_or_default()
            .into_iter()
            // Older wrappers announced advisory leases; for builds only the book is authoritative.
            .filter(|resource| !resource.starts_with("build:"))
            .filter_map(|resource| lease_queue::peek(leases, &resource, now).map(|lease| (resource, lease)))
            .collect();
        let mut resources = lease_queue::overview(known, live);
        match super::build_lease::read(&self.build_book, Path::new("/proc")) {
            Ok(builds) => resources.extend(builds),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => warnings.push(format!("build book: unreadable, {error}")),
        }
        let mut answer = json!({"resources": resources});
        if !warnings.is_empty() {
            answer["warnings"] = json!(warnings);
        }
        answer
    }
}
