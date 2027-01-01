//! Git effects. Intermediate objects are private until a regular fast-forward push.
use crate::plan::{self, Kind, Tree};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub struct Repo<'a>(pub &'a Path);

impl Repo<'_> {
    fn command(&self, index: Option<&Path>, args: &[&OsStr]) -> Command {
        let mut cmd = Command::new("git");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
        ] {
            cmd.env_remove(key);
        }
        cmd.current_dir(self.0)
            .env("GIT_ALLOW_PROTOCOL", "ssh:file")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=8 -o ServerAliveInterval=8 -o ServerAliveCountMax=2")
            .args([
                "--literal-pathspecs", "-c", "core.autocrlf=false", "-c", "core.hooksPath=",
                "-c", "user.name=Shared Memory", "-c", "user.email=shared-memory@localhost",
                "-c", "commit.gpgSign=false", "-c", "push.gpgSign=false",
            ])
            .args(args);
        // Keep even child git/ssh processes windowless on the Windows desktop.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if let Some(index) = index {
            cmd.env("GIT_INDEX_FILE", index);
        }
        cmd
    }

    fn call(
        &self,
        index: Option<&Path>,
        args: &[&OsStr],
        input: Option<&[u8]>,
        operation: &str,
    ) -> io::Result<Vec<u8>> {
        let mut child = self
            .command(index, args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // Batch Git commands can produce output before consuming all the input.
        // Drain stdout while another thread feeds stdin so neither pipe can stall.
        let (result, written) = match input {
            Some(bytes) => {
                let mut stdin = child.stdin.take().expect("piped stdin");
                std::thread::scope(|scope| {
                    let writer = scope.spawn(move || stdin.write_all(bytes));
                    (
                        child.wait_with_output(),
                        writer.join().expect("Git input writer"),
                    )
                })
            }
            None => (child.wait_with_output(), Ok(())),
        };
        let result = result?;
        if !result.status.success() {
            return Err(io::Error::other(format!(
                "{operation}: Git exited {}",
                result.status
            )));
        }
        written?;
        Ok(result.stdout)
    }

    fn run(&self, args: &[&str], operation: &str) -> io::Result<String> {
        let args: Vec<_> = args.iter().map(OsStr::new).collect();
        text(self.call(None, &args, None, operation)?)
    }

    fn network(
        &self,
        destination: &Path,
        protocol: &str,
        action: &str,
        args: &[&str],
    ) -> io::Result<()> {
        let mut command = vec![OsStr::new(action)];
        if action == "fetch" {
            command.push(OsStr::new("--no-tags"));
        }
        command.extend([OsStr::new("--"), destination.as_os_str()]);
        command.extend(args.iter().map(OsStr::new));
        let status = self
            .command(None, &command)
            .env("GIT_ALLOW_PROTOCOL", protocol)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "{action}: Git exited {status}; retry starts with a fetch"
            )));
        }
        Ok(())
    }

    fn read_tree(&self, rev: &str) -> io::Result<Tree> {
        let listing = self.run(&["ls-tree", "-r", "-z", rev], "read memory tree")?;
        plan::tree(&listing).map_err(io::Error::other)
    }

    fn snapshot(&self) -> io::Result<String> {
        self.run(
            &["symbolic-ref", "--quiet", "HEAD"],
            "memory must be on a branch",
        )?;
        let output = self.call(
            None,
            &[
                OsStr::new("ls-files"),
                OsStr::new("-z"),
                OsStr::new("--cached"),
                OsStr::new("--others"),
                OsStr::new("--exclude-standard"),
            ],
            None,
            "list working files",
        )?;
        let mut paths = Vec::new();
        for path in output.split(|byte| *byte == 0) {
            let Ok(path) = std::str::from_utf8(path) else {
                continue;
            };
            if plan::kind(path).is_some() {
                paths.extend_from_slice(path.as_bytes());
                paths.push(0);
            }
        }
        if !paths.is_empty() {
            self.call(
                None,
                &[
                    OsStr::new("add"),
                    OsStr::new("-A"),
                    OsStr::new("--pathspec-from-file=-"),
                    OsStr::new("--pathspec-file-nul"),
                ],
                Some(&paths),
                "stage local memory",
            )?;
        }
        let previous = self.rev("HEAD")?;
        let old_tree = self.rev("HEAD^{tree}")?;
        let tree = hash(self.run(&["write-tree"], "write local tree")?)?;
        self.read_tree(&tree)?;
        if tree == old_tree {
            return Ok(previous);
        }
        self.run(
            &["commit", "--no-gpg-sign", "-m", "Snapshot local memory"],
            "commit local changes",
        )?;
        self.rev("HEAD")
    }

    fn rev(&self, name: &str) -> io::Result<String> {
        hash(self.run(&["rev-parse", "--verify", name], "resolve memory ref")?)
    }

    fn publish_tree(&self, facts: &Tree, parents: &[&str]) -> io::Result<String> {
        let current = self.read_tree(parents[0])?;
        let mut entries = facts.clone();
        let indexed: Vec<_> = facts
            .iter()
            .filter(|(path, _)| plan::kind(path) == Some(Kind::Fact))
            .collect();
        let mut request = String::new();
        for (_, oid) in &indexed {
            request.push_str(oid);
            request.push('\n');
        }
        let batch = self.call(
            None,
            &[OsStr::new("cat-file"), OsStr::new("--batch")],
            Some(request.as_bytes()),
            "read facts for indexes",
        )?;
        let mut remaining = batch.as_slice();
        let mut indexes: BTreeMap<&str, String> = BTreeMap::new();
        for (path, oid) in indexed {
            let (project, name) = path.split_once('/').expect("validated fact path");
            let (data, rest) = batch_blob(remaining, oid)?;
            remaining = rest;
            indexes
                .entry(project)
                .or_default()
                .push_str(&plan::index_line(name, data));
        }
        if !remaining.is_empty() {
            return Err(io::Error::other("unexpected trailing Git batch data"));
        }
        for (project, lines) in indexes {
            let output = self.call(
                None,
                &[
                    OsStr::new("hash-object"),
                    OsStr::new("-w"),
                    OsStr::new("--stdin"),
                ],
                Some(lines.as_bytes()),
                "write generated index",
            )?;
            entries.insert(format!("{project}/MEMORY.md"), hash(text(output)?)?);
        }
        if parents.len() == 1 && entries == current {
            return Ok(parents[0].to_owned());
        }

        let scratch = Scratch(
            self.0
                .join(".git")
                .join(format!("herder-sync-{}.index", std::process::id())),
        );
        let mut index_info = Vec::new();
        for (path, blob) in entries {
            index_info.extend_from_slice(format!("100644 {blob}\t{path}\0").as_bytes());
        }
        self.call(
            Some(&scratch.0),
            &[OsStr::new("read-tree"), OsStr::new("--empty")],
            None,
            "initialize temporary index",
        )?;
        self.call(
            Some(&scratch.0),
            &[
                OsStr::new("update-index"),
                OsStr::new("-z"),
                OsStr::new("--index-info"),
            ],
            Some(&index_info),
            "stage merged tree",
        )?;
        let tree = hash(text(self.call(
            Some(&scratch.0),
            &[OsStr::new("write-tree")],
            None,
            "write merged tree",
        )?)?)?;
        let mut args = vec!["commit-tree", &tree, "-m", "Rebuild shared memory index"];
        for parent in parents {
            args.extend(["-p", *parent]);
        }
        let commit = hash(self.run(&args, "commit merged memory")?)?;
        self.run(
            &["merge", "--ff-only", "--no-edit", &commit],
            "apply memory without overwriting local edits",
        )?;
        Ok(commit)
    }

    pub fn reconcile(&self, hub: Destination<'_>) -> io::Result<()> {
        let (url, protocol) = match hub {
            Destination::PrivateLocal(path) => (path.to_path_buf().into_os_string(), "file"),
            Destination::Origin => {
                let fetch = self.run(&["remote", "get-url", "--all", "origin"], "read origin")?;
                let push = self.run(
                    &["remote", "get-url", "--push", "--all", "origin"],
                    "read push origin",
                )?;
                let url = fetch.trim();
                if push.trim() != url || !plan::origin(url) {
                    return Err(io::Error::other(
                        "origin must use the private SSH memory hub on server-100",
                    ));
                }
                (OsString::from(url), "ssh")
            }
        };
        let local = self.snapshot()?;
        let mut facts = self.read_tree(&local)?;
        facts.retain(|name, _| plan::kind(name) != Some(Kind::Index));
        // Rebuild local indexes even if SSH or the hub is down.
        let local = self.publish_tree(&facts, &[&local])?;
        let destination = Path::new(&url);
        self.network(destination, protocol, "fetch", &["refs/heads/main"])?;
        let remote = self.rev("FETCH_HEAD")?;
        let base = hash(self.run(&["merge-base", &local, &remote], "find shared history")?)?;
        if base == local && remote != local {
            self.read_tree(&remote)?;
            self.run(
                &["merge", "--ff-only", "--no-edit", &remote],
                "pull without overwriting local edits",
            )?;
        } else if base != remote {
            let base_tree = self.read_tree(&base)?;
            let remote_tree = self.read_tree(&remote)?;
            let merged = plan::merge(&base_tree, &facts, &remote_tree).map_err(io::Error::other)?;
            self.publish_tree(&merged, &[&local, &remote])?;
        }
        if self.rev("HEAD")? != remote {
            self.network(destination, protocol, "push", &["HEAD:refs/heads/main"])?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum Destination<'a> {
    Origin,
    PrivateLocal(&'a Path),
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn batch_blob<'a>(input: &'a [u8], oid: &str) -> io::Result<(&'a str, &'a [u8])> {
    let bad = || io::Error::other("invalid Git batch blob");
    let header_end = input
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(bad)?;
    let header = std::str::from_utf8(&input[..header_end]).map_err(|_| bad())?;
    let mut fields = header.split(' ');
    if fields.next() != Some(oid) || fields.next() != Some("blob") {
        return Err(bad());
    }
    let size: usize = fields.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let body = &input[header_end + 1..];
    if fields.next().is_some() || body.get(size) != Some(&b'\n') {
        return Err(bad());
    }
    let content =
        std::str::from_utf8(&body[..size]).map_err(|_| io::Error::other("non-UTF-8 Git result"))?;
    Ok((content, &body[size + 1..]))
}

fn text(bytes: Vec<u8>) -> io::Result<String> {
    String::from_utf8(bytes).map_err(|_| io::Error::other("non-UTF-8 Git result"))
}

fn hash(value: String) -> io::Result<String> {
    let value = value.trim();
    if plan::oid(value) {
        Ok(value.to_owned())
    } else {
        Err(io::Error::other("invalid Git object ID"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn batch_blob_respects_object_ids_byte_counts_and_record_boundaries() {
        let input = "a blob 4\nж\nZ\nb blob 0\n\n".as_bytes();
        let (content, rest) = batch_blob(input, "a").unwrap();
        assert_eq!(content, "ж\nZ");
        assert_eq!(batch_blob(rest, "b").unwrap(), ("", &[][..]));
        for invalid in [
            &b"b blob 0\n\n"[..],
            b"a missing\n",
            b"a tree 0\n\n",
            b"a blob 0 extra\n\n",
            b"a blob 4\nabc\n",
            b"a blob 1\n\xff\n",
        ] {
            assert!(batch_blob(invalid, "a").is_err());
        }
    }

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn offline_writes_and_concurrent_changes_converge() -> io::Result<()> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = Fixture(
            std::env::temp_dir().join(format!("herder-memory-{}-{nonce}", std::process::id())),
        );
        fs::create_dir(&dir.0)?;
        let hub = dir.0.join("hub");
        let a = dir.0.join("a");
        let b = dir.0.join("b");
        for path in [&hub, &a] {
            fs::create_dir(path)?;
        }
        let repo = Repo(&a);
        Repo(&hub).run(&["init", "--bare", "--initial-branch=main"], "init hub")?;
        repo.run(&["init", "--initial-branch=main"], "init writer")?;
        fs::create_dir(a.join("common"))?;
        fs::write(a.join("common/shared.md"), "---\nname: seed\n---\nSeed\n")?;
        repo.run(&["add", "common/shared.md"], "stage seed")?;
        repo.run(&["commit", "-m", "seed"], "commit seed")?;
        repo.network(&hub, "file", "push", &["HEAD:refs/heads/main"])?;
        Repo(&dir.0).run(&["clone", "hub", "b"], "clone reader")?;

        let down = dir.0.join("hub-offline");
        fs::rename(&hub, &down)?;
        // The batch reader must drain a fact larger than a pipe buffer.
        let first = format!("---\nname: one\n---\n{}", "First host\n".repeat(12_000));
        fs::write(a.join("common/one.md"), first)?;
        fs::write(a.join("common/shared.md"), "---\nname: edit A\n---\nA\n")?;
        assert!(repo.reconcile(Destination::PrivateLocal(&hub)).is_err());
        assert!(fs::read_to_string(a.join("common/MEMORY.md"))?.contains("one.md"));
        fs::write(
            b.join("common/two.md"),
            "---\nname: two\n---\nSecond host\n",
        )?;
        fs::write(b.join("common/shared.md"), "---\nname: edit B\n---\nB\n")?;
        fs::write(b.join("common/MEMORY.md"), "a hand-written index\n")?;

        fs::rename(&down, &hub)?;
        let destination = Destination::PrivateLocal(&hub);
        let other = Repo(&b);
        other.reconcile(destination)?;
        repo.reconcile(destination)?;
        other.reconcile(destination)?;
        let head = repo.rev("HEAD")?;
        assert_eq!(other.rev("HEAD")?, head);
        assert_eq!(Repo(&hub).rev("HEAD")?, head);
        let index = fs::read_to_string(b.join("common/MEMORY.md"))?;
        for entry in ["one.md", "two.md", "[edit A]", "[edit B]"] {
            assert!(index.contains(entry), "{index}");
        }
        assert!(!index.contains("hand-written"));
        repo.reconcile(destination)?;
        assert_eq!(repo.rev("HEAD")?, head);
        Ok(())
    }
}
