//! The artifact is data, never a source of commands. Only the configured
//! report workflow can attest a successful scan on an exact main commit.
use super::{conditions::sha, model::Report};
use serde::Deserialize;
use std::{collections::BTreeMap, io::Write, process::Stdio, time::Duration};

const MAX_JSON: usize = 524_288;
const MAX_REPORT: usize = 2_097_152;
const ZIP_READ: &str = r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    info = z.getinfo('report.json')
    if info.file_size > 2097152: raise ValueError('report exceeds size limit')
    sys.stdout.buffer.write(z.read(info))
"#;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Repo {
    pub repository: String,
    pub topic: String,
    #[serde(default = "default_workflow")]
    pub report_workflow: String,
    pub future_workflow: Option<String>,
}

fn default_workflow() -> String {
    "ci-marks-report.yml".into()
}

impl Repo {
    pub fn valid(&self) -> bool {
        let safe = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        };
        self.repository
            .split_once('/')
            .is_some_and(|(owner, name)| safe(owner) && safe(name))
            && super::conditions::slug(&self.topic)
            && safe(&self.report_workflow)
            && self.future_workflow.as_deref().is_none_or(safe)
    }

    fn name(&self) -> &str {
        self.repository.rsplit('/').next().unwrap_or_default()
    }
}

async fn output(mut cmd: tokio::process::Command, bound: usize) -> Result<Vec<u8>, String> {
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let result = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "Истекло время чтения отчёта CI")?
        .map_err(|_| "Не удалось запустить чтение отчёта CI")?;
    if !result.status.success() || result.stdout.len() > bound {
        return Err("Не удалось прочитать отчёт CI".into());
    }
    Ok(result.stdout)
}

async fn get<T: serde::de::DeserializeOwned>(endpoint: &str, bound: usize) -> Result<T, String> {
    let mut cmd = tokio::process::Command::new("gh");
    cmd.args(["api", endpoint]);
    serde_json::from_slice(&output(cmd, bound).await?)
        .map_err(|_| "Некорректный ответ GitHub".into())
}

#[derive(Deserialize)]
struct GitCommit {
    sha: String,
    parents: Vec<Parent>,
}
#[derive(Deserialize)]
struct Parent {
    sha: String,
}
#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}
#[derive(Deserialize)]
struct Run {
    id: u64,
    head_sha: String,
    head_branch: String,
    event: String,
    conclusion: Option<String>,
}
#[derive(Deserialize)]
struct Artifacts {
    artifacts: Vec<Artifact>,
}
#[derive(Deserialize)]
struct Artifact {
    id: u64,
    name: String,
    expired: bool,
    size_in_bytes: usize,
}

pub(super) async fn head(repo: &Repo) -> Result<String, String> {
    let head: GitCommit = get(&format!("repos/{}/commits/main", repo.repository), MAX_JSON).await?;
    if sha(&head.sha) {
        Ok(head.sha)
    } else {
        Err("GitHub не подтвердил SHA main".into())
    }
}

#[derive(Deserialize)]
struct Bundle {
    #[serde(flatten)]
    head: Report,
    #[serde(default)]
    history: Vec<Report>,
}

async fn read(repo: &Repo, commit: &str, workflow: &str) -> Result<Option<Bundle>, String> {
    if !sha(commit) {
        return Err("Некорректный SHA отчёта".into());
    }
    let base = format!("repos/{}", repo.repository);
    let list: Runs = get(&format!("{base}/actions/workflows/{workflow}/runs?branch=main&status=success&head_sha={commit}&per_page=20"), MAX_JSON).await?;
    let run = list.workflow_runs.into_iter().find(|r| {
        r.head_sha == commit
            && r.head_branch == "main"
            && matches!(r.event.as_str(), "push" | "schedule")
            && r.conclusion.as_deref() == Some("success")
    });
    let Some(run) = run else { return Ok(None) };
    let list: Artifacts = get(
        &format!(
            "{base}/actions/runs/{}/artifacts?name=ci-marks-report",
            run.id
        ),
        MAX_JSON,
    )
    .await?;
    let Some(artifact) = list
        .artifacts
        .into_iter()
        .find(|a| a.name == "ci-marks-report" && !a.expired && a.size_in_bytes <= MAX_REPORT)
    else {
        return Ok(None);
    };
    let mut cmd = tokio::process::Command::new("gh");
    cmd.args([
        "api",
        &format!("{base}/actions/artifacts/{}/zip", artifact.id),
    ]);
    let archive = output(cmd, MAX_REPORT).await?;
    let mut tmp = tempfile::NamedTempFile::new().map_err(|_| "Не удалось открыть временный ZIP")?;
    tmp.write_all(&archive)
        .map_err(|_| "Не удалось записать временный ZIP")?;
    let mut cmd = tokio::process::Command::new("python3");
    cmd.args(["-c", ZIP_READ]).arg(tmp.path());
    let mut bundle: Bundle = serde_json::from_slice(&output(cmd, MAX_REPORT).await?)
        .map_err(|_| "Некорректный отчёт сканера")?;
    if bundle.head.repo != repo.name() || bundle.head.commit != commit {
        return Err("Отчёт не совпадает с коммитом main".into());
    }
    let meta: GitCommit = get(&format!("{base}/commits/{commit}"), MAX_JSON).await?;
    if meta.sha != commit || meta.parents.first().is_some_and(|p| !sha(&p.sha)) {
        return Err("Не подтверждён родитель коммита".into());
    }
    bundle.head.parent = meta.parents.into_iter().next().map(|p| p.sha);
    // Only the owner host can evaluate its probes. Never trust a CI value for one.
    bundle.head.probes.clear();
    let mut parent = bundle.head.parent.as_deref();
    for report in &mut bundle.history {
        report.probes.clear();
        if report.repo != repo.name()
            || !sha(&report.commit)
            || Some(report.commit.as_str()) != parent
            || !report.parent.as_deref().is_none_or(sha)
        {
            return Err("Не подтверждена история отчёта main".into());
        }
        parent = report.parent.as_deref();
    }
    Ok(Some(bundle))
}

pub(super) async fn snapshots(
    repo: &Repo,
    latest: Option<&Report>,
    push: bool,
) -> Result<Vec<Report>, String> {
    let commit = head(repo).await?;
    let same = latest.filter(|r| r.commit == commit);
    let mut current = read(repo, &commit, &repo.report_workflow).await?;
    // The webhook normally arrives before the scanner-only CI job.
    if push && same.is_none() {
        for _ in 0..10 {
            if current.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
            current = read(repo, &commit, &repo.report_workflow).await?;
        }
    }
    let Some(mut current) = current else {
        return Ok(same.cloned().into_iter().collect());
    };
    if let Some(workflow) = &repo.future_workflow {
        if let Ok(Some(future)) = read(repo, &commit, workflow).await {
            current.head.future_tests.extend(future.head.future_tests);
        } else if let Some(previous) = same {
            current
                .head
                .future_tests
                .extend(previous.future_tests.clone());
        }
    }
    let mut found = vec![current.head];
    if let Some(previous) = latest.filter(|_| same.is_none()) {
        let mut history: BTreeMap<_, _> = current
            .history
            .into_iter()
            .map(|r| (r.commit.clone(), r))
            .collect();
        for _ in 0..10 {
            let Some(parent) = found.last().and_then(|r| r.parent.as_deref()) else {
                break;
            };
            if parent == previous.commit {
                break;
            }
            if let Some(report) = history.remove(parent) {
                found.push(report);
            } else {
                let Some(bundle) = read(repo, parent, &repo.report_workflow).await? else {
                    break;
                };
                history.extend(bundle.history.into_iter().map(|r| (r.commit.clone(), r)));
                found.push(bundle.head);
            }
        }
        // Do not replay older snapshots on a gap or main rewrite.
        if found.last().and_then(|r| r.parent.as_deref()) != Some(previous.commit.as_str()) {
            found.truncate(1);
        }
    }
    found.reverse();
    Ok(found)
}
