use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExpiryDecision {
    Current,
    Expired,
}

pub(super) type ExpiryError = io::Error;

/// Preserve the claim timestamp parser's second precision, including rounded
/// down fractional deadlines, without reading a clock or multiplying expiry.
pub(super) fn declaration_expiry(
    expires_at: &str,
    now_ms: u128,
) -> Result<ExpiryDecision, ExpiryError> {
    let expires_at_seconds = claim::parse_expiry_seconds(expires_at)?;
    Ok(if u128::from(expires_at_seconds) <= now_ms / 1_000 {
        ExpiryDecision::Expired
    } else {
        ExpiryDecision::Current
    })
}

/// Advisory coordination only. Expiry marks a declaration stale for readers;
/// it does not acquire, renew, release or authorize any authoritative lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AdvisoryDeclaration {
    pub(super) declaration_ref: String,
    pub(super) resource_ref: ResourceRef,
    pub(super) principal_ref: String,
    pub(super) worktree: String,
    pub(super) scope: String,
    pub(super) purpose: String,
    pub(super) expires_at: String,
}

/// A validated Set record or an exact declaration reference to remove.
pub(super) enum PreparedDeclaration {
    Set(AdvisoryDeclaration),
    Remove { declaration_ref: String },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeclarationDecision {
    Insert(AdvisoryDeclaration),
    Replace {
        index: usize,
        record: AdvisoryDeclaration,
    },
    Remove {
        index: usize,
        declaration_ref: String,
    },
    RejectOtherPrincipal,
    NotFound,
}

/// Select the advisory mutation from data; canonical ownership is not a grant.
pub(super) fn decide_declaration(
    principal: &PrincipalId,
    operation: PreparedDeclaration,
    existing: &[AdvisoryDeclaration],
) -> DeclarationDecision {
    match operation {
        PreparedDeclaration::Set(record) => match existing
            .iter()
            .position(|item| item.declaration_ref == record.declaration_ref)
        {
            Some(index) => DeclarationDecision::Replace { index, record },
            None => DeclarationDecision::Insert(record),
        },
        PreparedDeclaration::Remove { declaration_ref } => match existing
            .iter()
            .position(|item| item.declaration_ref == declaration_ref)
        {
            None => DeclarationDecision::NotFound,
            Some(index) if existing[index].principal_ref != principal.0 => {
                DeclarationDecision::RejectOtherPrincipal
            }
            Some(index) => DeclarationDecision::Remove {
                index,
                declaration_ref,
            },
        },
    }
}

pub(super) fn write_declarations(dir: &Path, records: &[AdvisoryDeclaration]) -> io::Result<()> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let temp = dir.join(format!(
        ".declarations-{}-{}.tmp",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&serde_json::to_vec(records).map_err(invalid)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join("declarations.json"))?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(super) fn declaration_unavailable(error: impl std::fmt::Display) -> Value {
    json!({"status":"unavailable","advisory":true,"reason":error.to_string()})
}

pub(super) fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}
