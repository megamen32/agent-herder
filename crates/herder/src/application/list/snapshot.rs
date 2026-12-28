use super::*;
/// Project references are stable identifiers, not display names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedSession {
    pub project_ref: Option<String>,
    pub snapshot: SessionSnapshot,
    /// Time this cached record was observed, if known; it is not a live read.
    pub observed_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceCoverage {
    Complete,
    Incomplete,
    Unknown,
}

/// An independently supplied observation, not a property inferred from records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceAvailability {
    pub instance: InstanceRef,
    pub availability: Availability,
    pub observed_at: Option<String>,
    /// Coverage of the source enumeration, independently of cached records.
    pub coverage: SourceCoverage,
}

/// Owns one filtered view, so later cache changes cannot shift its offsets.
#[derive(Debug, Clone)]
pub struct SessionListSnapshot {
    sessions: Vec<CachedSession>,
    availability: Vec<InstanceAvailability>,
    missing_sources: Vec<InstanceRef>,
    coverage_complete: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SnapshotPage<'a> {
    pub sessions: Vec<&'a CachedSession>,
    pub availability: Vec<&'a InstanceAvailability>,
    pub missing_sources: Vec<&'a InstanceRef>,
    pub coverage_complete: bool,
    pub next_offset: Option<usize>,
}

impl SessionListSnapshot {
    /// `expected_sources` must be the caller's authoritative source inventory.
    /// Coverage is conservative and applies to every page, not just its records.
    pub fn new(
        sessions: &[CachedSession],
        availability: &[InstanceAvailability],
        expected_sources: &[InstanceRef],
        project_ref: Option<&str>,
        instance: Option<&InstanceRef>,
    ) -> Self {
        let sessions: Vec<CachedSession> = sessions
            .iter()
            .filter(|record| {
                project_ref.is_none_or(|project| record.project_ref.as_deref() == Some(project))
                    && instance.is_none_or(|wanted| &record.snapshot.address.instance == wanted)
            })
            .cloned()
            .collect();
        let availability: Vec<_> = availability
            .iter()
            .filter(|o| instance.is_none_or(|wanted| &o.instance == wanted))
            .cloned()
            .collect();
        let expected: Vec<_> = expected_sources
            .iter()
            .filter(|s| instance.is_none_or(|wanted| *s == wanted))
            .collect();
        let missing_sources: Vec<_> = expected
            .iter()
            .filter(|source| !availability.iter().any(|o| &o.instance == **source))
            .map(|source| (*source).clone())
            .collect();
        let coverage_complete = !expected.is_empty()
            && missing_sources.is_empty()
            && sessions
                .iter()
                .all(|s| expected.contains(&&s.snapshot.address.instance))
            && availability.iter().all(|o| {
                expected.contains(&&o.instance)
                    && o.availability == Availability::Available
                    && o.coverage == SourceCoverage::Complete
                    && o.observed_at.is_some()
            });
        Self {
            sessions,
            availability,
            missing_sources,
            coverage_complete,
        }
    }

    pub fn page(&self, offset: usize, limit: NonZeroUsize) -> SnapshotPage<'_> {
        let mut remaining = self.sessions.iter().skip(offset);
        let sessions: Vec<_> = remaining.by_ref().take(limit.get()).collect();
        let next_offset = if remaining.next().is_some() {
            offset.checked_add(sessions.len())
        } else {
            None
        };
        SnapshotPage {
            sessions,
            availability: self.availability.iter().collect(),
            missing_sources: self.missing_sources.iter().collect(),
            coverage_complete: self.coverage_complete,
            next_offset,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SessionPage<'a> {
    pub sessions: Vec<&'a CachedSession>,
    /// Observations are independent of pagination and the project filter.
    pub availability: Vec<&'a InstanceAvailability>,
    pub next_offset: Option<usize>,
}

/// Filter exact project and complete node-scoped instance identities, then page
/// in input order. Offsets apply to that filtered sequence; callers must retain
/// the same cache view and filters between pages. No native state is accessed.
pub fn list_cached_sessions<'a>(
    sessions: &'a [CachedSession],
    availability: &'a [InstanceAvailability],
    project_ref: Option<&str>,
    instance: Option<&InstanceRef>,
    offset: usize,
    limit: NonZeroUsize,
) -> SessionPage<'a> {
    let mut matches = sessions
        .iter()
        .filter(|record| {
            project_ref.is_none_or(|project| record.project_ref.as_deref() == Some(project))
                && instance.is_none_or(|wanted| &record.snapshot.address.instance == wanted)
        })
        .skip(offset);
    let page: Vec<_> = matches.by_ref().take(limit.get()).collect();
    let next_offset = if matches.next().is_some() {
        offset.checked_add(page.len())
    } else {
        None
    };
    SessionPage {
        sessions: page,
        availability: availability
            .iter()
            .filter(|observation| instance.is_none_or(|wanted| &observation.instance == wanted))
            .collect(),
        next_offset,
    }
}
