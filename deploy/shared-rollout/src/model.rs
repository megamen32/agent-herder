use serde::{Deserialize, Serialize};
use std::{cmp::Ordering, path::PathBuf, process::ExitStatus};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Carrier {
    Compose {
        file: PathBuf,
        service: String,
        image: String,
    },
    K3s {
        kubeconfig: PathBuf,
        context: String,
        namespace: String,
        deployment: String,
        container: String,
        image: String,
    },
    Folder {
        current: PathBuf,
        release: PathBuf,
        unit: String,
    },
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Job {
    pub seconds: u64,
    pub carrier: Carrier,
    pub check: Vec<String>,
    pub cwd: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub previous: String,
    pub candidate: String,
    // Compose project or Kubernetes Deployment UID; empty for a release link.
    pub scope: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    Restored,
    RestoreFailed,
    NotStarted,
}

impl Outcome {
    pub fn allows_next(self) -> bool {
        matches!(self, Self::Accepted | Self::Restored)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    Passed,
    Failed,
    TimedOut,
    Unavailable,
    SwitchFailed,
}

pub fn probe_attempt(result: Option<ExitStatus>, finished: Ordering) -> Attempt {
    match result {
        Some(status) if status.success() && finished != Ordering::Greater => Attempt::Passed,
        Some(status) if finished != Ordering::Less || matches!(status.code(), Some(124 | 137)) => {
            Attempt::TimedOut
        }
        _ => Attempt::Failed,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Finish(Outcome),
    Restore,
}

pub fn after_check(restoring: bool, result: Attempt) -> Next {
    match (restoring, result) {
        (false, Attempt::Passed) => Next::Finish(Outcome::Accepted),
        (true, Attempt::Passed) => Next::Finish(Outcome::Restored),
        (true, _) => Next::Finish(Outcome::RestoreFailed),
        (false, _) => Next::Restore,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Prepare,
    Recover,
    Block,
}

pub fn start(active: Option<&str>, this: &str, earlier: Option<Outcome>, recover: bool) -> Start {
    match active {
        Some(id) if id == this => Start::Recover,
        _ if recover => Start::Block,
        None => Start::Prepare,
        Some(_) if earlier.is_some_and(Outcome::allows_next) => Start::Prepare,
        Some(_) => Start::Block,
    }
}

// Compare-and-swap boundary: never overwrite an unrelated third release.
pub fn owns_slot(observed: &str, saved: &Snapshot) -> bool {
    observed == saved.previous || observed == saved.candidate
}

pub fn image_id(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub fn registry_digest(value: &str) -> bool {
    value.rsplit_once('@').is_some_and(|(repo, hash)| {
        !repo.is_empty()
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./_:-".contains(&b))
            && image_id(hash)
    })
}

pub fn name(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn kube_context(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn systemd_service(value: &str) -> bool {
    let Some(stem) = value.strip_suffix(".service") else {
        return false;
    };
    match stem.split_once('@') {
        Some((template, instance)) => name(template) && name(instance),
        None => name(stem),
    }
}

pub fn parse(args: &[String], cwd: PathBuf) -> Option<Job> {
    let (release, check) = args.split_at(args.iter().position(|a| a == "--")?);
    let [_, executable, ..] = check else {
        return None;
    };
    if !PathBuf::from(executable).is_absolute() {
        return None;
    }
    let [seconds, kind, fields @ ..] = release else {
        return None;
    };
    let seconds = seconds.parse().ok().filter(|n| (1..=900).contains(n))?;
    let absolute = |p: &str| PathBuf::from(p).is_absolute();
    let carrier = match (kind.as_str(), fields) {
        ("compose", [file, service, image])
            if absolute(file) && name(service) && image_id(image) =>
        {
            Carrier::Compose {
                file: file.into(),
                service: service.clone(),
                image: image.clone(),
            }
        }
        ("k3s", [kubeconfig, context, namespace, deployment, container, image])
            if absolute(kubeconfig)
                && kube_context(context)
                && [namespace, deployment, container].iter().all(|x| name(x))
                && registry_digest(image) =>
        {
            Carrier::K3s {
                kubeconfig: kubeconfig.into(),
                context: context.clone(),
                namespace: namespace.clone(),
                deployment: deployment.clone(),
                container: container.clone(),
                image: image.clone(),
            }
        }
        ("folder", [current, release, unit])
            if absolute(current) && absolute(release) && systemd_service(unit) =>
        {
            Carrier::Folder {
                current: current.into(),
                release: release.into(),
                unit: unit.clone(),
            }
        }
        _ => return None,
    };
    Some(Job {
        seconds,
        carrier,
        check: check[1..].to_vec(),
        cwd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_probe_verdicts() {
        use std::os::unix::process::ExitStatusExt;
        use Ordering::{Equal, Greater, Less};
        for (exit, finished, expected) in [
            (Some(0), Less, Attempt::Passed),
            (Some(0), Equal, Attempt::Passed),
            (Some(0), Greater, Attempt::TimedOut),
            (Some(124 << 8), Less, Attempt::TimedOut),
            (Some(137 << 8), Less, Attempt::TimedOut),
            (Some(1 << 8), Less, Attempt::Failed),
            (Some(1 << 8), Equal, Attempt::TimedOut),
            (Some(15), Less, Attempt::Failed),
            (None, Less, Attempt::Failed),
        ] {
            assert_eq!(
                probe_attempt(exit.map(ExitStatus::from_raw), finished),
                expected
            );
        }
    }

    #[test]
    fn carrier_specific_names() {
        for (value, valid) in [
            ("cluster", true),
            ("admin@pilot", true),
            ("", false),
            ("bad\\ncontext", false),
        ] {
            assert_eq!(kube_context(value), valid);
        }
        for (value, valid) in [
            ("app.service", true),
            ("app@blue.service", true),
            ("app@*.service", false),
            ("--flag.service", false),
            ("app@.service", false),
            ("app.socket", false),
        ] {
            assert_eq!(systemd_service(value), valid);
        }
    }

    #[test]
    fn transitions() {
        for (restoring, check, expected) in [
            (false, Attempt::Passed, Next::Finish(Outcome::Accepted)),
            (false, Attempt::Failed, Next::Restore),
            (false, Attempt::TimedOut, Next::Restore),
            (false, Attempt::Unavailable, Next::Restore),
            (false, Attempt::SwitchFailed, Next::Restore),
            (true, Attempt::Passed, Next::Finish(Outcome::Restored)),
            (
                true,
                Attempt::TimedOut,
                Next::Finish(Outcome::RestoreFailed),
            ),
            (
                true,
                Attempt::Unavailable,
                Next::Finish(Outcome::RestoreFailed),
            ),
            (true, Attempt::Failed, Next::Finish(Outcome::RestoreFailed)),
        ] {
            assert_eq!(after_check(restoring, check), expected);
        }
        for (prior, expected) in [
            (Outcome::Accepted, true),
            (Outcome::Restored, true),
            (Outcome::RestoreFailed, false),
            (Outcome::NotStarted, false),
        ] {
            assert_eq!(prior.allows_next(), expected);
        }
    }

    #[test]
    fn durable_claim() {
        for (active, earlier, recover, expected) in [
            (None, None, false, Start::Prepare),
            (Some("other"), None, false, Start::Block),
            (
                Some("other"),
                Some(Outcome::RestoreFailed),
                false,
                Start::Block,
            ),
            (
                Some("other"),
                Some(Outcome::Restored),
                false,
                Start::Prepare,
            ),
            (Some("this"), None, false, Start::Recover),
            (
                Some("this"),
                Some(Outcome::RestoreFailed),
                true,
                Start::Recover,
            ),
            (Some("other"), Some(Outcome::Accepted), true, Start::Block),
            (None, None, true, Start::Block),
        ] {
            assert_eq!(start(active, "this", earlier, recover), expected);
        }

        let saved = Snapshot {
            previous: "old".into(),
            candidate: "new".into(),
            scope: "scope".into(),
        };
        for (value, expected) in [("old", true), ("new", true), ("third", false)] {
            assert_eq!(owns_slot(value, &saved), expected);
        }
    }

    #[test]
    fn input_contract() {
        let hash = format!("sha256:{}", "a".repeat(64));
        for (value, expected) in [
            (&hash[..], true),
            ("sha256:short", false),
            ("latest", false),
        ] {
            assert_eq!(image_id(value), expected);
        }
        for (value, expected) in [
            (format!("localhost:5000/app@{hash}"), true),
            (format!("@{hash}"), false),
            ("repo:latest".into(), false),
        ] {
            assert_eq!(registry_digest(&value), expected);
        }
        for (value, expected) in [
            ("relay-1", true),
            ("--flag", false),
            ("a:b", false),
            ("", false),
        ] {
            assert_eq!(name(value), expected);
        }
        let repo = format!("registry.test/test@{hash}");
        for (args, valid) in [
            (
                vec![
                    "120",
                    "compose",
                    "/some/compose.yml",
                    "app",
                    &hash,
                    "--",
                    "/check",
                ],
                true,
            ),
            (
                vec![
                    "120",
                    "k3s",
                    "/cfg",
                    "admin@pilot",
                    "ns",
                    "web",
                    "app",
                    &repo,
                    "--",
                    "/check",
                ],
                true,
            ),
            (
                vec![
                    "120",
                    "folder",
                    "/p/current",
                    "/p/releases/abc",
                    "app@blue.service",
                    "--",
                    "/check",
                ],
                true,
            ),
            (
                vec![
                    "0",
                    "folder",
                    "/current",
                    "/release",
                    "web.service",
                    "--",
                    "/check",
                ],
                false,
            ),
            (
                vec![
                    "10",
                    "compose",
                    "relative.yml",
                    "app",
                    &hash,
                    "--",
                    "/check",
                ],
                false,
            ),
            (
                vec![
                    "10",
                    "compose",
                    "/file",
                    "app",
                    "mutable:tag",
                    "--",
                    "/check",
                ],
                false,
            ),
            (
                vec![
                    "10",
                    "folder",
                    "/current",
                    "/release",
                    "web.socket",
                    "--",
                    "/check",
                ],
                false,
            ),
            (
                vec![
                    "10",
                    "folder",
                    "/current",
                    "/release",
                    "web.service",
                    "--",
                    "check",
                ],
                false,
            ),
        ] {
            assert_eq!(
                parse(
                    &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                    "/".into()
                )
                .is_some(),
                valid
            );
        }
    }
}
