use super::*;

impl PageConnection {
    pub(crate) fn identity(&self) -> &CdpTargetIdentity {
        match self {
            Self::Direct(connection) => connection.identity(),
            Self::Extension { identity, .. } => identity,
            Self::Bezbrowser { identity, .. } => identity,
        }
    }

    pub(crate) fn owns_target(&self) -> bool {
        match self {
            Self::Direct(connection) => connection.owns_target(),
            Self::Extension { created, .. } => *created,
            Self::Bezbrowser { created, .. } => *created,
        }
    }
    pub(in crate::adapters::browser) fn mark_reusable(&mut self) {
        if let Self::Bezbrowser { reusable, .. } = self {
            *reusable = true;
        }
    }
    pub(in crate::adapters::browser) fn reusable(&self) -> bool {
        matches!(self, Self::Bezbrowser { reusable: true, .. })
    }
    /// Only expose an existing lease for a tab this connection created. This
    /// read never claims a borrowed tab or renews a lease for an optional hint.
    pub(crate) fn owned_hint_lease(&self, now: Instant) -> Option<Lease> {
        let Self::Bezbrowser {
            browser_id,
            tab,
            lease,
            created,
            ..
        } = self
        else {
            return None;
        };
        let remaining = lease.expires_at.saturating_duration_since(now).as_millis();
        crate::adapters::chatgpt::answer_ready::owned_hint_allowed(
            *created,
            u64::try_from(remaining).unwrap_or(u64::MAX),
        )
        .then(|| Lease {
            browser_id: browser_id.clone(),
            tab_id: *tab,
            lease_id: lease.id.clone(),
        })
    }

    pub(crate) fn is_extension(&self) -> bool {
        matches!(self, Self::Extension { .. })
    }

    pub(crate) fn is_bezbrowser(&self) -> bool {
        matches!(self, Self::Bezbrowser { .. })
    }
}
