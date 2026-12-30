//! Everything that talks to git and GitHub. No checkout: only new commits and new files are downloaded.

use crate::fingerprint::{mac, Matcher};
use crate::plan::{excluded, objects, reference_changes, split_known, tips, Repo};
use crate::report::{own, Finding};
use crate::shape::Shapes;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Error, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where a cache keeps the tips that were checked.
const REFS: &str = "refs/leakwatch";
/// Every check adds a pack or two, and git opens all of them for each look.
const MOST_PACKS: usize = 50;

/// One GitHub sign-in: a config folder of the `gh` program. Its token never passes through here.
#[derive(Clone, Debug)]
pub struct Account(pub PathBuf);

fn output(mut cmd: Command, input: Option<&str>) -> io::Result<String> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdin = child.stdin.take().expect("piped");
    let input = input.unwrap_or("").to_string();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        let why: String = String::from_utf8_lossy(&out.stderr).chars().take(300).collect();
        return Err(Error::other(format!("{:?}: {why}", cmd.get_program())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

const REPOS: &str = ".[]|select(.permissions.push)|{name:.full_name,public:(.visibility==\"public\"),pushed:(.pushed_at//\"\"),fork:.fork}";
const GISTS: &str = ".[]|{name:(\"gist:\"+.id),public:.public,pushed:.updated_at}";

/// Repositories and gists the account can write to, the last pushed first; `all` reads every page.
pub fn list(account: &Account, all: bool) -> io::Result<Vec<Repo>> {
    let mut found = Vec::new();
    for (path, filter) in [("user/repos?sort=pushed&per_page=100&affiliation=owner,organization_member", REPOS), ("gists?per_page=100", GISTS)] {
        let mut cmd = Command::new("gh");
        cmd.env("GH_CONFIG_DIR", &account.0).arg("api");
        if all {
            cmd.arg("--paginate");
        }
        cmd.args([path, "-q", filter]);
        for line in output(cmd, None)?.lines() {
            found.push(serde_json::from_str(line).map_err(Error::other)?);
        }
    }
    Ok(found)
}

/// Leaves out the parent project's look-alikes. If GitHub does not answer, everything is reported.
fn in_fork(account: &Account, repo: &str, found: Vec<Finding>) -> Vec<Finding> {
    let ask = |path: String, filter: &str| {
        let mut cmd = Command::new("gh");
        cmd.env("GH_CONFIG_DIR", &account.0).args(["api", &path, "-q", filter]);
        output(cmd, None).map(|out| out.trim().to_string()).unwrap_or_default()
    };
    let mut parent = None;
    let mut seen = BTreeMap::new();
    own(found, |commit| {
        let parent = parent.get_or_insert_with(|| ask(format!("repos/{repo}"), ".parent.full_name//\"\""));
        if parent.is_empty() || commit.is_empty() {
            return false;
        }
        // Forks share objects on GitHub, so only "the parent's head is ahead of it" proves the parent has it.
        *seen.entry(commit.to_string()).or_insert_with(|| matches!(ask(format!("repos/{parent}/compare/{commit}...HEAD?per_page=1"), ".status").as_str(), "ahead" | "identical"))
    })
}

pub struct Checker<'a> {
    pub matcher: Matcher<'a>,
    pub shapes: Shapes,
    pub key: &'a str,
    pub cache: &'a Path,
}

impl Checker<'_> {
    fn git(&self, dir: &Path, account: &Account, args: &[&str], input: Option<&str>) -> io::Result<String> {
        let mut cmd = Command::new("git");
        cmd.env("GH_CONFIG_DIR", &account.0).env("GIT_TERMINAL_PROMPT", "0").arg("-C").arg(dir);
        cmd.args(["-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential", "-c", "gc.auto=0"]).args(args);
        output(cmd, input)
    }

    /// The current tips, without looking inside: for a history that was already checked another way.
    pub fn tips_only(&self, account: &Account, url: &str) -> io::Result<BTreeSet<String>> {
        Ok(tips(&self.git(self.cache, account, &["ls-remote", url], None)?))
    }

    /// Looks through everything reachable from the current tips and not from the tips checked before.
    /// Returns the findings and the tips that are now checked.
    pub fn check(&self, account: &Account, repo: &Repo, url: &str, before: &BTreeSet<String>) -> io::Result<(Vec<Finding>, BTreeSet<String>)> {
        let dir = self.cache.join(repo.name.replace(['/', ':'], "__"));
        if !dir.join("HEAD").exists() {
            std::fs::create_dir_all(&dir)?;
            self.git(&dir, account, &["init", "-q", "--bare"], None)?;
            for (k, v) in [("remote.origin.url", url), ("remote.origin.promisor", "true"), ("remote.origin.partialclonefilter", "blob:none")] {
                self.git(&dir, account, &["config", k, v], None)?;
            }
        }
        let now = tips(&self.git(&dir, account, &["ls-remote", "origin"], None)?);
        let new: Vec<&str> = now.difference(before).map(String::as_str).collect();
        if new.is_empty() {
            return Ok((Vec::new(), now));
        }
        let fetch = ["fetch", "-q", "origin", "--no-tags", "--no-write-fetch-head", "--filter=blob:none", "--stdin"];
        // The checked tips are references of the cache: GitHub learns from them what is already here.
        // Without them every push brought the whole history of commits and folders once more.
        let held: BTreeSet<String> = self.git(&dir, account, &["for-each-ref", "--format=%(objectname)", REFS], None)?.lines().map(str::to_string).collect();
        let get = |ids: &[&str]| {
            let ids: Vec<&str> = ids.iter().filter(|id| !held.contains(**id)).copied().collect();
            if ids.is_empty() { Ok(String::new()) } else { self.git(&dir, account, &fetch, Some(&ids.join("\n"))) }
        };
        let (kept, replaced) = split_known(before, &now);
        get(&[&new[..], &kept[..]].concat())?;
        let in_one_go = get(&replaced).is_ok();
        let gone = replaced.iter().filter(|t| !in_one_go && get(&[t]).is_err()).copied().collect();
        let known = excluded(kept, replaced, &gone);
        let range = new.iter().map(|t| t.to_string()).chain(known.iter().map(|t| format!("^{t}"))).collect::<Vec<_>>().join("\n");
        // Without "aggressive" an amended commit brings up again the files of the one it replaced.
        let walk = ["rev-list", "--objects-edge-aggressive", "--missing=print", "--stdin"];
        let (_, missing) = objects(&self.git(&dir, account, &walk, Some(&range))?);
        if !missing.is_empty() {
            let mut bulk = vec!["-c", "fetch.negotiationAlgorithm=noop"];
            bulk.extend(fetch);
            self.git(&dir, account, &bulk, Some(&missing.join("\n")))?;
        }
        let (here, _) = objects(&self.git(&dir, account, &walk, Some(&range))?);
        let paths: BTreeMap<&str, &str> = here.iter().map(|(id, path)| (id.as_str(), path.as_str())).collect();
        let mut found = Vec::new();
        self.each_object(&dir, account, &here, |id, kind, body| {
            if kind == "tree" {
                return;
            }
            let path = if kind == "blob" { paths.get(id).copied().unwrap_or("") } else { "(описание коммита)" };
            let mut add = |what: String, stored: bool, tag: String| {
                found.push((id.to_string(), kind.to_string(), Finding { repo: repo.name.clone(), public: repo.public, what, stored, path: path.into(), commit: String::new(), id: tag }))
            };
            for (name, version) in self.matcher.find(body) {
                add(name, true, version);
            }
            for (what, text) in self.shapes.find(body) {
                add(what.into(), false, mac(self.key, text)[..12].into());
            }
        })?;
        let findings = found
            .into_iter()
            .map(|(id, kind, mut f)| {
                f.commit = if kind == "blob" {
                    let arg = format!("--find-object={id}");
                    let log = self.git(&dir, account, &["log", "--format=%H", "--reverse", &arg, "--stdin"], Some(&range)).unwrap_or_default();
                    log.lines().next().unwrap_or("").into()
                } else {
                    id
                };
                f
            })
            .collect();
        let findings = if repo.fork { in_fork(account, &repo.name, findings) } else { findings };
        self.git(&dir, account, &["update-ref", "--stdin"], Some(&reference_changes(REFS, &held, &now)))?;
        let packs = std::fs::read_dir(dir.join("objects/pack"))?.flatten().filter(|file| file.path().extension().is_some_and(|end| end == "pack")).count();
        if packs > MOST_PACKS {
            // The check itself is done; if this fails the next one tries again.
            self.git(&dir, account, &["repack", "-a", "-d", "-q"], None).err().iter().for_each(|e| eprintln!("{}: {e}", repo.name));
        }
        Ok((findings, now))
    }

    fn each_object(&self, dir: &Path, account: &Account, ids: &[(String, String)], mut seen: impl FnMut(&str, &str, &[u8])) -> io::Result<()> {
        let mut child = Command::new("git")
            .env("GH_CONFIG_DIR", &account.0)
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("-C")
            .arg(dir)
            .args(["-c", "credential.helper=!gh auth git-credential", "cat-file", "--batch", "--buffer"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped");
        let input: String = ids.iter().map(|(id, _)| format!("{id}\n")).collect();
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let mut out = BufReader::with_capacity(1 << 20, child.stdout.take().expect("piped"));
        let mut head = String::new();
        let mut count = 0;
        while { head.clear(); out.read_line(&mut head)? > 0 } {
            let mut words = head.split_whitespace();
            let (Some(id), Some(kind), Some(size)) = (words.next(), words.next(), words.next()) else { continue };
            let size: usize = size.parse().map_err(Error::other)?;
            let mut body = vec![0; size + 1];
            out.read_exact(&mut body)?;
            seen(id, kind, &body[..size]);
            count += 1;
        }
        let _ = writer.join();
        if child.wait()?.success() && count == ids.len() { Ok(()) } else { Err(Error::other(format!("прочитано {count} объектов из {}", ids.len()))) }
    }
}
