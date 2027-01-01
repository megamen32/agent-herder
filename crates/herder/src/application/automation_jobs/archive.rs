//! Finished jobs beside the live store.
//!
//! The live store is one JSON file, read and replaced as a whole by every
//! change. Finished jobs move out of it into an append-only file with one
//! record per line, so a change costs what the live jobs weigh. Nothing is
//! deleted: a job found in both files is the one in the live store, and the
//! last line of a job wins among its lines.
use super::types::{JobRecord, JobState};
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

/// A finished job stays in the live store this long. Whoever asks for it later
/// reads one line of the history; every change of a live job pays for each
/// record that is still here.
const KEEP_MS: u64 = 2 * 60 * 1000;
/// Jobs move in batches, so most writes touch the live store only.
const BATCH: usize = 16;

/// Which finished jobs the owner never consults again to admit or stop another.
pub(crate) type Archivable = fn(&JobRecord) -> bool;

pub(super) fn path(store: &Path) -> PathBuf {
    store.with_extension("history.jsonl")
}

fn cold(job: &JobRecord, now: u64, archivable: Archivable) -> bool {
    matches!(job.state, JobState::Completed | JobState::Failed | JobState::Cancelled)
        && now.saturating_sub(job.updated_at_ms) > KEEP_MS
        && archivable(job)
}

/// Whether a job in this state can be in the history. A listing of runs that
/// wait or run need not open it at all.
pub(crate) fn may_be_archived(state: Option<&str>) -> bool {
    state.is_none_or(|state| matches!(state, "completed" | "failed" | "cancelled"))
}

/// `(live, finished)` when enough jobs are finished to move them.
pub(super) fn split(jobs: &[Arc<JobRecord>], now: u64, archivable: Archivable) -> Option<(Vec<Arc<JobRecord>>, Vec<Arc<JobRecord>>)> {
    if jobs.iter().filter(|job| cold(job, now, archivable)).count() < BATCH {
        return None;
    }
    let (finished, live) = jobs.iter().cloned().partition(|job| cold(job, now, archivable));
    Some((live, finished))
}

/// The whole history in the order of the files: archived jobs, then live ones.
pub(super) fn merge(archived: Vec<JobRecord>, live: Vec<JobRecord>) -> Vec<JobRecord> {
    let mut seen: HashSet<String> = live.iter().map(|job| job.id.clone()).collect();
    let mut all: Vec<_> = archived.into_iter().rev().filter(|job| seen.insert(job.id.clone())).collect();
    all.reverse();
    all.extend(live);
    all
}

/// The caller holds the store lock, drops the jobs from the live store only
/// after this returned, and syncs this file once the lock is free.
pub(super) fn append(store: &Path, jobs: &[Arc<JobRecord>]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path(store))?;
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::End(0))? > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            // The previous owner died inside a line; end it so it spoils nothing else.
            bytes.push(b'\n');
        }
    }
    for job in jobs {
        serde_json::to_writer(&mut bytes, job)?;
        bytes.push(b'\n');
    }
    file.write_all(&bytes)
}

/// Complete lines from `from` on, as `(offset, line)`. A line without its end
/// is still being written, or never will be: it is not read.
fn lines(file: File, from: u64, mut each: impl FnMut(u64, &[u8])) -> io::Result<u64> {
    let mut reader = BufReader::with_capacity(1 << 16, file);
    reader.seek(SeekFrom::Start(from))?;
    let (mut offset, mut line) = (from, Vec::new());
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(offset);
        }
        each(offset, &line);
        offset += read as u64;
    }
}

fn open(store: &Path) -> io::Result<Option<File>> {
    match File::open(path(store)) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub(super) fn read_all(store: &Path) -> io::Result<Vec<JobRecord>> {
    let mut jobs = Vec::new();
    if let Some(file) = open(store)? {
        lines(file, 0, |_, line| jobs.extend(serde_json::from_slice::<JobRecord>(line)))?;
    }
    Ok(jobs)
}

/// Where each archived job is. The file only grows, so a refresh reads the new
/// lines, and a lookup reads the lines it returns.
#[derive(Default)]
pub(super) struct Index {
    end: u64,
    at: HashMap<String, Place>,
}

#[derive(Clone)]
struct Place {
    offset: u64,
    length: usize,
    request_key: String,
    created_at_ms: u64,
    updated_at_ms: u64,
    state: Option<String>,
    workflow: Option<String>,
}

/// What a listing filters by. Read apart from [`Identity`], so that a record of
/// an odd shape stays in the index and is judged when it is read.
#[derive(serde::Deserialize)]
struct Filing {
    state: Option<String>,
    metadata: Option<Named>,
}

#[derive(serde::Deserialize)]
struct Named {
    workflow: Option<String>,
}

#[derive(serde::Deserialize)]
struct Identity {
    id: String,
    request_key: String,
    #[serde(default)]
    created_at_ms: u64,
    #[serde(default)]
    updated_at_ms: u64,
}

/// What a listing asks for that the index can answer without reading a run.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Listed<'a> {
    pub(crate) workflow: Option<&'a str>,
    pub(crate) state: Option<&'a str>,
}

impl Listed<'_> {
    /// Whether a run filed like this can be one of the listing. What the index
    /// does not know never rules a run out.
    pub(super) fn may(self, state: Option<&str>, workflow: Option<&str>, request_key: &str) -> bool {
        let filed = workflow.or_else(|| request_key.split_once(':').map(|(saved, _)| saved));
        self.state.zip(state).is_none_or(|(wanted, state)| wanted == state)
            && self.workflow.is_none_or(|wanted| filed == Some(wanted))
    }
}

/// Which time makes a job the newest.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Newest {
    Created,
    Updated,
}

impl Newest {
    pub(super) fn of(self, created_at_ms: u64, updated_at_ms: u64) -> u64 {
        match self {
            Self::Created => created_at_ms,
            Self::Updated => updated_at_ms,
        }
    }
}

/// The places of the archived jobs that are not in `live`, newest first; of two
/// equally new ones, the one archived later.
fn newest_places(
    at: &HashMap<String, Place>,
    by: Newest,
    live: &HashSet<&str>,
    matches: impl Fn(&Place) -> bool,
) -> Vec<Place> {
    let mut places: Vec<_> = at.iter().filter(|(id, place)| {
        !live.contains(id.as_str()) && matches(place)
    }).map(|(_, place)| place.clone()).collect();
    places.sort_by_key(|place| std::cmp::Reverse((by.of(place.created_at_ms, place.updated_at_ms), place.offset)));
    places
}

/// The first `limit` kept items, newest first, of a listing whose items are costly to read.
fn first_kept<T>(mut read: impl Iterator<Item = io::Result<Option<T>>>, limit: usize) -> io::Result<Vec<T>> {
    let mut kept = Vec::new();
    while kept.len() < limit {
        let Some(item) = read.next() else { break };
        kept.extend(item?);
    }
    Ok(kept)
}

fn read_line(file: &mut File, place: &Place) -> io::Result<Vec<u8>> {
    let mut line = vec![0; place.length];
    file.seek(SeekFrom::Start(place.offset))?;
    file.read_exact(&mut line)?;
    Ok(line)
}

impl Index {
    /// The history file with every complete line of it known, if there is one.
    fn refresh(&mut self, store: &Path) -> io::Result<Option<File>> {
        let Some(file) = open(store)? else { return Ok(None) };
        let length = file.metadata()?.len();
        if length < self.end {
            *self = Self::default();
        }
        if length > self.end {
            let at = &mut self.at;
            self.end = lines(file.try_clone()?, self.end, |offset, line| {
                if let Ok(Identity { id, request_key, created_at_ms, updated_at_ms }) = serde_json::from_slice(line) {
                    let (state, workflow) = serde_json::from_slice::<Filing>(line)
                        .map_or((None, None), |filing| (filing.state, filing.metadata.and_then(|named| named.workflow)));
                    at.insert(id, Place { offset, length: line.len(), request_key, created_at_ms, updated_at_ms, state, workflow });
                }
            })?;
        }
        Ok(Some(file))
    }

    pub(super) fn find(&mut self, store: &Path, id: &str) -> io::Result<Option<JobRecord>> {
        let Some(mut file) = self.refresh(store)? else { return Ok(None) };
        let Some(place) = self.at.get(id) else { return Ok(None) };
        serde_json::from_slice(&read_line(&mut file, place)?).map(Some).map_err(super::helpers::invalid_store)
    }

    /// The archived jobs whose request key is `wanted`, in the order of the file.
    pub(super) fn keyed(&mut self, store: &Path, wanted: impl Fn(&str) -> bool) -> io::Result<Vec<JobRecord>> {
        let Some(mut file) = self.refresh(store)? else { return Ok(Vec::new()) };
        let mut places: Vec<_> = self.at.values().filter(|place| wanted(&place.request_key)).collect();
        places.sort_by_key(|place| place.offset);
        let mut jobs = Vec::new();
        for place in places {
            // As in `read_all`: a record of another shape is left out, a failed read is an error.
            jobs.extend(serde_json::from_slice::<JobRecord>(&read_line(&mut file, place)?));
        }
        Ok(jobs)
    }

    /// Where the archived jobs are, newest first, without those of `live`.
    pub(super) fn newest(
        &mut self,
        store: &Path,
        by: Newest,
        live: &HashSet<&str>,
        time_matches: impl Fn(u64, u64) -> bool,
        listed: Listed<'_>,
    ) -> io::Result<Option<Places>> {
        let Some(file) = self.refresh(store)? else { return Ok(None) };
        let places = newest_places(&self.at, by, live, |place| {
            time_matches(place.created_at_ms, place.updated_at_ms)
                && listed.may(place.state.as_deref(), place.workflow.as_deref(), &place.request_key)
        });
        Ok(Some(Places { file, places }))
    }
}

/// Archived jobs to read one by one, so that a listing holds only what it returns.
pub(super) struct Places {
    file: File,
    places: Vec<Place>,
}

impl Places {
    pub(super) fn read(self, limit: usize, keep: impl Fn(&JobRecord) -> bool) -> io::Result<Vec<JobRecord>> {
        let Self { mut file, places } = self;
        first_kept(
            places.iter().map(|place| {
                let line = read_line(&mut file, place)?;
                Ok(serde_json::from_slice::<JobRecord>(&line).ok().filter(|job| keep(job)))
            }),
            limit,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, state: JobState, updated_at_ms: u64) -> JobRecord {
        JobRecord {
            id: id.into(), kind: "workflow".into(), request_key: id.into(), state,
            created_at_ms: 0, updated_at_ms, owner_session_id: None, progress: 0,
            status_message: None, result: None, metadata: None, error: None,
        }
    }

    #[test]
    fn table_a_listing_rules_out_only_what_is_surely_filed_elsewhere() {
        for (wanted, state, workflow, key, expected) in [
            ((None, None), Some("failed"), None, "a:1", true),
            ((None, Some("failed")), Some("failed"), None, "a:1", true),
            ((None, Some("failed")), Some("completed"), None, "a:1", false),
            ((None, Some("failed")), None, None, "a:1", true),
            ((Some("a"), None), None, Some("a"), "b:1", true),
            ((Some("a"), None), None, Some("b"), "a:1", false),
            ((Some("a"), None), None, None, "a:1", true),
            ((Some("a"), None), None, None, "a", false),
        ] {
            let listed = Listed { workflow: wanted.0, state: wanted.1 };
            assert_eq!(listed.may(state, workflow, key), expected, "{wanted:?} {state:?} {workflow:?} {key}");
        }
    }

    #[test]
    fn only_finished_states_may_be_in_the_history() {
        for (state, expected) in [
            (None, true),
            (Some("completed"), true),
            (Some("failed"), true),
            (Some("cancelled"), true),
            (Some("queued"), false),
            (Some("running"), false),
            (Some("waiting"), false),
            (Some("interrupted"), false),
            (Some("nonsense"), false),
        ] {
            assert_eq!(may_be_archived(state), expected, "{state:?}");
        }
    }

    #[test]
    fn only_old_finished_archivable_jobs_are_cold() {
        let now = 2 * KEEP_MS;
        for (state, updated, archivable, expected) in [
            (JobState::Completed, 0, (|_| true) as Archivable, true),
            (JobState::Failed, 0, |_| true, true),
            (JobState::Cancelled, 0, |_| true, true),
            (JobState::Interrupted, 0, |_| true, false),
            (JobState::Waiting, 0, |_| true, false),
            (JobState::Running, 0, |_| true, false),
            (JobState::Completed, KEEP_MS, |_| true, false),
            (JobState::Completed, 0, |_| false, false),
        ] {
            assert_eq!(cold(&job("a", state.clone(), updated), now, archivable), expected, "{state:?} {updated}");
        }
    }

    #[test]
    fn archived_places_go_newest_first_without_live_jobs() {
        // (id, offset, created, updated)
        let at: HashMap<_, _> = [("a", 0, 3, 5), ("b", 10, 1, 9), ("c", 20, 3, 5), ("d", 30, 2, 7)]
            .into_iter()
            .map(|(id, offset, created_at_ms, updated_at_ms)| {
                (id.to_owned(), Place { offset, length: 1, request_key: id.into(), created_at_ms, updated_at_ms, state: None, workflow: None })
            })
            .collect();
        for (by, live, expected) in [
            (Newest::Created, vec![], vec![20, 0, 30, 10]),
            (Newest::Updated, vec![], vec![10, 30, 20, 0]),
            (Newest::Created, vec!["c", "x"], vec![0, 30, 10]),
            (Newest::Updated, vec!["a", "b", "c", "d"], vec![]),
        ] {
            let places = newest_places(&at, by, &live.iter().copied().collect(), |_| true);
            assert_eq!(places.iter().map(|place| place.offset).collect::<Vec<_>>(), expected, "{by:?} {live:?}");
        }
        let filtered = newest_places(&at, Newest::Updated, &HashSet::new(), |place| {
            place.created_at_ms >= 2 && place.updated_at_ms <= 7
        });
        assert_eq!(filtered.iter().map(|place| place.offset).collect::<Vec<_>>(), [30, 20, 0]);
    }

    #[test]
    fn a_listing_reads_no_further_than_its_limit() {
        let items = |read: &std::cell::Cell<usize>, limit| {
            first_kept([Some(1), None, Some(3), Some(4)].into_iter().map(|item| { read.set(read.get() + 1); Ok(item) }), limit).unwrap()
        };
        for (limit, kept, reads) in [(0, vec![], 0), (1, vec![1], 1), (2, vec![1, 3], 3), (9, vec![1, 3, 4], 4)] {
            let read = std::cell::Cell::new(0);
            assert_eq!(items(&read, limit), kept);
            assert_eq!(read.get(), reads, "limit {limit}");
        }
        assert!(first_kept([Err::<Option<u8>, _>(io::Error::other("disk"))].into_iter(), 1).is_err());
    }

    #[test]
    fn jobs_move_in_batches() {
        let mut jobs: Vec<_> = (1..BATCH).map(|n| Arc::new(job(&n.to_string(), JobState::Completed, 0))).collect();
        jobs.push(Arc::new(job("live", JobState::Waiting, 0)));
        assert!(split(&jobs, 2 * KEEP_MS, |_| true).is_none());
        jobs.push(Arc::new(job("last", JobState::Completed, 0)));
        let (live, finished) = split(&jobs, 2 * KEEP_MS, |_| true).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(finished.len(), BATCH);
    }

    #[test]
    fn the_live_record_wins_then_the_last_archived_line() {
        let archived = vec![job("a", JobState::Completed, 1), job("b", JobState::Completed, 1), job("a", JobState::Failed, 2)];
        let all = merge(archived, vec![job("b", JobState::Waiting, 3)]);
        assert_eq!(all, [job("a", JobState::Failed, 2), job("b", JobState::Waiting, 3)]);
    }
}
