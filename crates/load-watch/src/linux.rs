//! Reads `/proc`. Effects only; the parsing is in `parse`.

use crate::classify::{session_of, Facts};
use crate::delta::Snapshot;
use crate::parse;
use std::collections::HashMap;
use std::fs;
use std::process::Command;

const ARGS_LIMIT: usize = 4096;

fn sysconf(name: libc::c_int) -> u64 {
    // SAFETY: sysconf has no preconditions.
    unsafe { libc::sysconf(name) }.max(1) as u64
}

#[derive(Default)]
pub struct Host {
    /// Names of containers by Docker id or pod uid. An empty name: asked, unknown.
    names: HashMap<String, String>,
}

impl Host {
    pub fn snapshot(&self) -> Snapshot {
        let us_per_tick = 1_000_000 / sysconf(libc::_SC_CLK_TCK);
        let page = sysconf(libc::_SC_PAGESIZE);
        let mut out = Snapshot::new();
        for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
            let read = |file: &str| {
                let bytes = fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
                String::from_utf8_lossy(&bytes).into_owned()
            };
            if let Some(mut p) = parse::proc_stat(&read("stat"), &read("statm"), us_per_tick, page) {
                p.disk = parse::proc_io(&read("io"));
                out.insert(pid, p);
            }
        }
        out
    }

    pub fn busy_us(&self) -> Option<u64> {
        parse::busy_us(&fs::read_to_string("/proc/stat").ok()?, 1_000_000 / sysconf(libc::_SC_CLK_TCK))
    }

    pub fn facts(&mut self, pid: i32, comm: &str, ppid: i32) -> Facts {
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
        let cgroup = cgroup.lines().find_map(|l| l.strip_prefix("0::")).unwrap_or("").to_string();
        let mut raw = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        raw.truncate(ARGS_LIMIT);
        let args: Vec<String> =
            raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let environ = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let env = parse::session_env(environ.split(|b| *b == 0));
        let cwd = fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default();
        Facts {
            comm: comm.to_string(),
            session: session_of(&env, &args),
            args,
            cwd: cwd.to_string_lossy().trim_end_matches(" (deleted)").to_string(),
            container: self.container(&cgroup),
            cgroup,
            kernel: pid == 2 || ppid == 2,
        }
    }

    fn container(&mut self, cgroup: &str) -> Option<String> {
        let key = parse::docker_id(cgroup).map(str::to_string).or_else(|| parse::pod_uid(cgroup))?;
        if !self.names.contains_key(&key) {
            self.names.extend(docker_names());
            let pods = fs::read_dir("/var/log/pods").into_iter().flatten().flatten();
            self.names.extend(pods.filter_map(|d| parse::pod_dir(d.file_name().to_str()?)));
            self.names.entry(key.clone()).or_default();
        }
        self.names.get(&key).filter(|n| !n.is_empty()).cloned()
    }
}

fn docker_names() -> Vec<(String, String)> {
    let out = Command::new("timeout").args(["10", "docker", "ps", "--no-trunc", "--format", "{{.ID}} {{.Names}}"]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ')).map(|(id, name)| (id.to_string(), name.to_string())).collect()
}
