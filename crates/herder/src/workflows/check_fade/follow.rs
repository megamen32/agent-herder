//! Pure classification of observations made while following a stopped check.
use super::{Green, Job, Stop};
use serde::Deserialize;

pub(super) type FollowResult = Option<(Option<Green>, bool)>;
pub(super) type Lookup = (String, FollowResult);

#[derive(Debug, Deserialize)]
pub(super) struct PullHead {
    pub(super) state: String,
    pub(super) head: Sha,
}
#[derive(Debug, Deserialize)]
pub(super) struct Sha {
    pub(super) sha: String,
}
#[derive(Debug, Deserialize)]
pub(super) struct CheckRuns {
    pub(super) total_count: usize,
    pub(super) check_runs: Vec<CheckRun>,
}
#[derive(Debug, Deserialize)]
pub(super) struct CheckRun {
    pub(super) conclusion: Option<String>,
    pub(super) details_url: Option<String>,
    pub(super) completed_at: Option<String>,
}
#[derive(Debug, Deserialize)]
pub(super) struct RunHead {
    pub(super) workflow_id: u64,
    pub(super) head_sha: String,
}
#[derive(Debug, Deserialize)]
pub(super) struct Comparison {
    status: String,
    total_commits: usize,
    commits: Vec<Commit>,
    files: Option<Vec<ChangedFile>>,
}
#[derive(Debug, Deserialize)]
struct Commit {
    parents: Vec<serde_json::Value>,
}
#[derive(Debug, Deserialize)]
struct ChangedFile {
    filename: String,
    previous_filename: Option<String>,
}

pub(super) enum FollowObservation {
    Start,
    Pull(Option<PullHead>),
    Checks {
        head: String,
        result: Option<CheckRuns>,
    },
    Run {
        green: Green,
        result: Option<RunHead>,
    },
    Comparison {
        green: Green,
        result: Option<Comparison>,
    },
}

pub(super) enum FollowRequest {
    Pull {
        pr: u64,
    },
    Checks {
        head: String,
        name: String,
    },
    Run {
        green: Green,
    },
    Compare {
        green: Green,
        base: String,
        head: String,
    },
    Done(FollowResult),
}

pub(super) fn advance(stop: &Stop, observation: FollowObservation) -> FollowRequest {
    match observation {
        FollowObservation::Start => {
            if !valid_sha(&stop.head) {
                FollowRequest::Done(None)
            } else if let Some(green) = stop.green.clone() {
                after_green(stop, green)
            } else {
                FollowRequest::Pull { pr: stop.pr }
            }
        }
        FollowObservation::Pull(None) => FollowRequest::Done(None),
        FollowObservation::Pull(Some(pr)) => {
            if pr.state == "closed" && pr.head.sha == stop.head {
                return FollowRequest::Done(Some((None, false)));
            }
            if !valid_sha(&pr.head.sha) {
                return FollowRequest::Done(None);
            }
            FollowRequest::Checks {
                head: pr.head.sha,
                name: stop.job.name.clone(),
            }
        }
        FollowObservation::Checks { head, result } => {
            let Some(head) = valid_sha(&head).then_some(head) else {
                return FollowRequest::Done(None);
            };
            let Some(green) = result.and_then(|checks| verified_green(checks, &head, stop)) else {
                return FollowRequest::Done(None);
            };
            FollowRequest::Run { green }
        }
        FollowObservation::Run { green, result } => {
            if result.is_some_and(|run| {
                run.workflow_id == stop.job.workflow && run.head_sha == green.head
            }) {
                after_green(stop, green)
            } else {
                FollowRequest::Done(None)
            }
        }
        FollowObservation::Comparison { green, result } => {
            let Some(changed) = result.and_then(|comparison| product_change(&comparison)) else {
                return FollowRequest::Done(None);
            };
            FollowRequest::Done(Some((Some(green), changed)))
        }
    }
}

fn after_green(stop: &Stop, green: Green) -> FollowRequest {
    if !valid_sha(&green.head) {
        FollowRequest::Done(None)
    } else if green.head == stop.head {
        FollowRequest::Done(Some((Some(green), false)))
    } else {
        FollowRequest::Compare {
            base: stop.head.clone(),
            head: green.head.clone(),
            green,
        }
    }
}

pub(super) fn valid_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn verified_green(checks: CheckRuns, head: &str, stop: &Stop) -> Option<Green> {
    if checks.total_count != checks.check_runs.len() {
        return None;
    }
    let prefix = format!("https://github.com/{}/actions/runs/", super::REPO);
    checks
        .check_runs
        .into_iter()
        .filter_map(|job| {
            if job.conclusion.as_deref() != Some("success") {
                return None;
            }
            let end = u64::try_from(
                chrono::DateTime::parse_from_rfc3339(&job.completed_at?)
                    .ok()?
                    .timestamp_millis(),
            )
            .ok()?;
            if end <= stop.job.end {
                return None;
            }
            let (run, job) = job
                .details_url?
                .strip_prefix(&prefix)?
                .split_once("/job/")
                .and_then(|(r, j)| Some((r.parse().ok()?, j.parse::<u64>().ok()?)))?;
            if job == stop.job.id {
                return None;
            }
            Some(Green {
                head: head.to_owned(),
                run,
                end,
            })
        })
        .min_by_key(|green| green.end)
}

pub(super) fn product_change(comparison: &Comparison) -> Option<bool> {
    let files = comparison.files.as_ref()?;
    // A rebase, a merge from the base, or a truncated compare is not evidence of a fix.
    if comparison.status != "ahead"
        || comparison.total_commits == 0
        || comparison.commits.len() != comparison.total_commits
        || comparison
            .commits
            .iter()
            .any(|commit| commit.parents.len() != 1)
        || files.len() >= 300
    {
        return None;
    }
    let mut product = false;
    for path in files.iter().flat_map(|file| {
        std::iter::once(file.filename.as_str()).chain(file.previous_filename.as_deref())
    }) {
        if (path.starts_with("crates/")
            && path.contains("/src/")
            && path.ends_with(".rs")
            && !rust_test_path(path))
            || path.starts_with("src/web-ui/")
        {
            product = true;
        } else if !(rust_test_path(path)
            || path.starts_with(".github/")
            || path.starts_with("docs/")
            || path.starts_with("tests/")
            || path.ends_with(".md"))
        {
            return None;
        }
    }
    Some(product)
}

fn rust_test_path(path: &str) -> bool {
    if !path.ends_with(".rs") {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    path.split('/').any(|part| part == "tests")
        || matches!(name, "test.rs" | "tests.rs")
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const FIX: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn stop() -> Stop {
        Stop {
            pr: 1,
            head: HEAD.to_owned(),
            job: Job {
                id: 8,
                run: 2,
                workflow: 4,
                name: "check".to_owned(),
                state: "FAILURE".to_owned(),
                start: 100,
                end: 1000,
            },
            seen: 1000,
            green: None,
            changed: None,
            last_lookup: 0,
        }
    }

    fn checks() -> CheckRuns {
        CheckRuns {
            total_count: 1,
            check_runs: vec![CheckRun {
                conclusion: Some("success".to_owned()),
                completed_at: Some("1970-01-01T00:00:02Z".to_owned()),
                details_url: Some(format!(
                    "https://github.com/{}/actions/runs/3/job/9",
                    super::super::REPO
                )),
            }],
        }
    }

    #[test]
    fn readback_requires_a_later_success_with_a_complete_job_id() {
        let stop = stop();
        for (total, state, date, href, expected) in [
            (1, "success", "1970-01-01T00:00:02Z", "/job/9", Some(3)),
            (2, "success", "1970-01-01T00:00:02Z", "/job/9", None),
            (1, "success", "1970-01-01T00:00:00Z", "/job/9", None),
            (1, "failure", "1970-01-01T00:00:02Z", "/job/9", None),
            (1, "success", "1970-01-01T00:00:02Z", "/job/8", None),
            (1, "success", "1970-01-01T00:00:02Z", "/attempts/2", None),
        ] {
            let jobs = CheckRuns {
                total_count: total,
                check_runs: vec![CheckRun {
                    conclusion: Some(state.to_owned()),
                    completed_at: Some(date.to_owned()),
                    details_url: Some(format!(
                        "https://github.com/{}/actions/runs/3{href}",
                        super::super::REPO
                    )),
                }],
            };
            assert_eq!(
                verified_green(jobs, &stop.head, &stop).map(|g| g.run),
                expected
            );
        }
    }

    #[test]
    fn state_machine_classifies_closed_and_changed_pull_heads_without_io() {
        let stop = stop();
        assert!(matches!(
            advance(&stop, FollowObservation::Start),
            FollowRequest::Pull { pr: 1 }
        ));
        assert!(matches!(
            advance(
                &stop,
                FollowObservation::Pull(Some(PullHead {
                    state: "closed".to_owned(),
                    head: Sha {
                        sha: HEAD.to_owned()
                    },
                }))
            ),
            FollowRequest::Done(Some((None, false)))
        ));
        assert!(matches!(
            advance(
                &stop,
                FollowObservation::Pull(Some(PullHead {
                    state: "closed".to_owned(),
                    head: Sha { sha: FIX.to_owned() },
                }))
            ),
            FollowRequest::Checks { head, name } if head == FIX && name == "check"
        ));
        assert!(matches!(
            advance(&stop, FollowObservation::Pull(None)),
            FollowRequest::Done(None)
        ));
    }

    #[test]
    fn state_machine_verifies_green_run_then_requests_a_commit_comparison() {
        let stop = stop();
        let FollowRequest::Run { green } = advance(
            &stop,
            FollowObservation::Checks {
                head: FIX.to_owned(),
                result: Some(checks()),
            },
        ) else {
            panic!("a complete, later success should request its Actions run");
        };
        let FollowRequest::Compare {
            green: verified,
            base,
            head,
        } = advance(
            &stop,
            FollowObservation::Run {
                green: green.clone(),
                result: Some(RunHead {
                    workflow_id: stop.job.workflow,
                    head_sha: FIX.to_owned(),
                }),
            },
        )
        else {
            panic!("a verified success on a new head should request a comparison");
        };
        assert_eq!(verified.head, green.head);
        assert_eq!(base, HEAD);
        assert_eq!(head, FIX);

        let comparison: Comparison = serde_json::from_value(json!({
            "status":"ahead",
            "total_commits":1,
            "commits":[{"parents":[{}]}],
            "files":[{"filename":"crates/herder/src/lib.rs"}]
        }))
        .unwrap();
        assert!(matches!(
            advance(
                &stop,
                FollowObservation::Comparison {
                    green,
                    result: Some(comparison)
                }
            ),
            FollowRequest::Done(Some((Some(_), true)))
        ));
    }

    #[test]
    fn state_machine_does_not_confirm_unverified_or_test_only_comparisons() {
        let stop = stop();
        let green = Green {
            head: FIX.to_owned(),
            run: 3,
            end: 2000,
        };
        assert!(matches!(
            advance(
                &stop,
                FollowObservation::Run {
                    green: green.clone(),
                    result: Some(RunHead {
                        workflow_id: 99,
                        head_sha: FIX.to_owned(),
                    }),
                }
            ),
            FollowRequest::Done(None)
        ));
        assert!(matches!(
            advance(
                &stop,
                FollowObservation::Checks {
                    head: FIX.to_owned(),
                    result: Some(CheckRuns {
                        total_count: 2,
                        check_runs: checks().check_runs,
                    }),
                }
            ),
            FollowRequest::Done(None)
        ));
        let test_change: Comparison = serde_json::from_value(json!({
            "status":"ahead",
            "total_commits":1,
            "commits":[{"parents":[{}]}],
            "files":[{"filename":"crates/work-graph/src/tests.rs"}]
        }))
        .unwrap();
        assert!(matches!(
            advance(
                &stop,
                FollowObservation::Comparison {
                    green,
                    result: Some(test_change)
                }
            ),
            FollowRequest::Done(Some((Some(_), false)))
        ));
    }

    #[test]
    fn same_head_success_is_a_rerun_not_a_product_change() {
        let mut stop = stop();
        stop.green = Some(Green {
            head: HEAD.to_owned(),
            run: 3,
            end: 2000,
        });
        assert!(matches!(
            advance(&stop, FollowObservation::Start),
            FollowRequest::Done(Some((Some(_), false)))
        ));
    }

    #[test]
    fn sha_validation_and_known_rust_test_path_classification_are_strict() {
        assert!(valid_sha(HEAD));
        assert!(!valid_sha("../../main"));
        assert!(!valid_sha(&"g".repeat(40)));
        assert_eq!(
            product_change(
                &serde_json::from_value(json!({
                    "status":"ahead",
                    "total_commits":1,
                    "commits":[{"parents":[{}]}],
                    "files":[{"filename":"crates/herder/src/workflows/tests/daily_check.rs"}]
                }))
                .unwrap()
            ),
            Some(false)
        );
        assert_eq!(
            product_change(
                &serde_json::from_value(json!({
                    "status":"ahead",
                    "total_commits":1,
                    "commits":[{"parents":[{}]}],
                    "files":[
                        {"filename":"crates/work-graph/src/tests.rs"},
                        {"filename":"crates/work-graph/src/lib.rs"}
                    ]
                }))
                .unwrap()
            ),
            Some(true)
        );
    }
}
