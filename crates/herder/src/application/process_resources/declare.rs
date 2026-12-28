use super::declarations::*;
use super::*;

impl ProcessResourceApplication {
    pub(super) fn declare(
        &self,
        principal: &PrincipalId,
        resource_ref: &ResourceRef,
        operation: Declaration,
        now: impl FnOnce() -> Result<u128, ()>,
    ) -> io::Result<Value> {
        let authority = &self.config.resources;
        registry::get(authority, resource_ref, Authorization::Authorized)?;
        let (dir, marker) =
            authority.read_local_resource_marker(resource_ref, Authorization::Authorized)?;
        if let Declaration::Set {
            worktree,
            scope,
            purpose,
            expires_at,
        } = &operation
            && (!Path::new(worktree).is_absolute()
                || [worktree.as_str(), scope.as_str(), purpose.as_str()]
                    .iter()
                    .any(|v| v.is_empty() || v.len() > 4096)
                || {
                    claim::parse_expiry_seconds(expires_at)?;
                    let now_ms = now().map_err(|_| io::Error::other("system clock unavailable"))?;
                    let expiry = declaration_expiry(expires_at, now_ms)?;
                    expiry == ExpiryDecision::Expired
                })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "declaration needs an absolute worktree, scope, purpose and future expiry",
            ));
        }
        let guard = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("declarations.lock"))
        {
            Ok(guard) => guard,
            Err(error) => return Ok(declaration_unavailable(error)),
        };
        // This advisory writer runs on the request path. Never wait for a competing writer (only the
        // blip of a forked child's copy of the lock, see `lock_blip`), and never report a skipped
        // declaration as recorded.
        if let Err(error) = crate::application::lock_blip::try_lock_within(&guard, std::time::Duration::from_millis(250)) {
            return Ok(declaration_unavailable(error));
        }
        let (current_dir, current_marker) =
            authority.read_local_resource_marker(resource_ref, Authorization::Authorized)?;
        if current_dir != dir || current_marker != marker {
            return Err(invalid("resource changed before declaration"));
        }
        let mut declarations = match self.read_declarations(&dir, resource_ref) {
            Ok(records) => records,
            Err(error) => return Ok(declaration_unavailable(error)),
        };
        let operation = match operation {
            Declaration::Set {
                worktree,
                scope,
                purpose,
                expires_at,
            } => {
                let declaration_ref =
                    self.declaration_ref(resource_ref, &principal.0, &worktree, &scope);
                PreparedDeclaration::Set(AdvisoryDeclaration {
                    declaration_ref,
                    resource_ref: resource_ref.clone(),
                    principal_ref: principal.0.clone(),
                    worktree,
                    scope,
                    purpose,
                    expires_at,
                })
            }
            Declaration::Remove { declaration_ref } => {
                PreparedDeclaration::Remove { declaration_ref }
            }
        };
        let result = match decide_declaration(principal, operation, &declarations) {
            DeclarationDecision::Insert(record) => {
                declarations.push(record.clone());
                json!({"status":"declared","advisory":true,"declaration":record})
            }
            DeclarationDecision::Replace { index, record } => {
                declarations[index] = record.clone();
                json!({"status":"declared","advisory":true,"declaration":record})
            }
            DeclarationDecision::Remove {
                index,
                declaration_ref,
            } => {
                declarations.remove(index);
                json!({"status":"removed","advisory":true,"declaration_ref":declaration_ref})
            }
            DeclarationDecision::RejectOtherPrincipal => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "declaration belongs to another principal",
                ));
            }
            DeclarationDecision::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "declaration not found",
                ));
            }
        };
        declarations.sort_by(|a, b| a.declaration_ref.cmp(&b.declaration_ref));
        if let Err(error) = write_declarations(&dir, &declarations) {
            return Ok(declaration_unavailable(error));
        }
        Ok(result)
    }

    fn declaration_ref(
        &self,
        resource_ref: &ResourceRef,
        principal: &str,
        worktree: &str,
        scope: &str,
    ) -> String {
        let mut hash = Sha256::new();
        for part in [
            self.config.resources.storage_id.0.as_str(),
            resource_ref.0.as_str(),
            principal,
            worktree,
            scope,
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!(
            "declaration-{}",
            hash.finalize()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        )
    }

    pub(super) fn read_declarations(
        &self,
        dir: &Path,
        resource_ref: &ResourceRef,
    ) -> io::Result<Vec<AdvisoryDeclaration>> {
        let path = dir.join("declarations.json");
        let records: Vec<AdvisoryDeclaration> = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
            Ok(metadata) if !metadata.file_type().is_file() => {
                return Err(invalid("declarations are not a regular file"));
            }
            Ok(_) => serde_json::from_slice(&fs::read(path)?).map_err(invalid)?,
        };
        let mut seen = std::collections::HashSet::new();
        for r in &records {
            if r.resource_ref != *resource_ref
                || r.principal_ref.is_empty()
                || !Path::new(&r.worktree).is_absolute()
                || [r.worktree.as_str(), r.scope.as_str(), r.purpose.as_str()]
                    .iter()
                    .any(|v| v.is_empty() || v.len() > 4096)
                || r.declaration_ref
                    != self.declaration_ref(resource_ref, &r.principal_ref, &r.worktree, &r.scope)
                || !seen.insert(&r.declaration_ref)
                || claim::parse_expiry_seconds(&r.expires_at).is_err()
            {
                return Err(invalid("declaration identity is invalid"));
            }
        }
        Ok(records)
    }
}
