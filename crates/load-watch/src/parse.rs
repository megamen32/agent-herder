//! Parsers of what the kernel and system tools print. Pure.

use crate::delta::{Disk, Proc};

/// `/proc/<pid>/stat` and `statm`; the I/O part comes from another file.
pub fn proc_stat(stat: &str, statm: &str, us_per_tick: u64, page: u64) -> Option<Proc> {
    let comm = &stat[stat.find('(')? + 1..stat.rfind(')')?];
    let f: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    let mut pages = statm.split_whitespace().skip(1).map(|x| x.parse::<u64>().unwrap_or(0));
    let (resident, shared) = (pages.next().unwrap_or(0), pages.next().unwrap_or(0));
    // systemd waits for every orphan of the machine: their work is not its own.
    let waits_for_strangers = comm == "systemd";
    Some(Proc {
        ppid: f.get(1)?.parse().ok()?,
        cpu_us: (n(11)? + n(12)?) * us_per_tick,
        kids_cpu_us: if waits_for_strangers { 0 } else { (n(13)? + n(14)?) * us_per_tick },
        start: n(19)?,
        disk: None,
        mem: resident.saturating_sub(shared) * page,
        comm: comm.to_string(),
    })
}

/// `/proc/<pid>/io`. A file deleted before it reached the disk was never written.
pub fn proc_io(text: &str) -> Option<Disk> {
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok());
    let cancelled = get("cancelled_write_bytes:").unwrap_or(0);
    Some(Disk { read: get("read_bytes:")?, written: get("write_bytes:")?.saturating_sub(cancelled) })
}

/// Busy time of all CPUs from the first line of `/proc/stat`.
pub fn busy_us(stat: &str, us_per_tick: u64) -> Option<u64> {
    let f: Vec<u64> = stat.lines().next()?.strip_prefix("cpu ")?.split_whitespace().map_while(|x| x.parse().ok()).collect();
    // user nice system idle iowait irq softirq; guest time is already inside user.
    Some((f.first()? + f.get(1)? + f.get(2)? + f.get(5)? + f.get(6)?) * us_per_tick)
}

/// Container id in a cgroup path of Docker.
pub fn docker_id(cgroup: &str) -> Option<&str> {
    cgroup.split('/').find_map(|p| p.strip_prefix("docker-")?.strip_suffix(".scope")).filter(|id| id.len() == 64)
}

/// Pod uid in a cgroup path of Kubernetes, as the API writes it.
pub fn pod_uid(cgroup: &str) -> Option<String> {
    cgroup.split('/').find_map(|p| {
        let (_, uid) = p.strip_suffix(".slice")?.rsplit_once("-pod")?;
        (uid.len() == 36).then(|| uid.replace('_', "-"))
    })
}

/// `/var/log/pods/<namespace>_<pod>_<uid>` to `(uid, "namespace/pod")`, without
/// the random suffix, so that a restarted pod keeps its name.
pub fn pod_dir(name: &str) -> Option<(String, String)> {
    let mut parts = name.splitn(3, '_');
    let (ns, pod, uid) = (parts.next()?, parts.next()?, parts.next()?);
    let random = |s: &str| s.len() == 5 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let hash = |s: &str| (8..=10).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric()) && s.contains(|c: char| c.is_ascii_digit());
    let mut words: Vec<&str> = pod.split('-').collect();
    if words.len() > 1 && random(words[words.len() - 1]) {
        words.pop();
        if words.len() > 1 && hash(words[words.len() - 1]) {
            words.pop();
        }
    }
    Some((uid.to_string(), format!("{ns}/{}", words.join("-"))))
}

/// "[[dd-]hh:]mm:ss.cc" of `ps`, in microseconds.
pub fn ps_time_us(text: &str) -> Option<u64> {
    let (days, rest) = text.split_once('-').unwrap_or(("0", text));
    let mut secs = 0.0;
    for part in rest.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(((days.parse::<f64>().ok()? * 86_400.0 + secs) * 1e6).round() as u64)
}

/// A line of `ps -axo pid=,ppid=,rss=,time=,lstart=,comm=` on macOS.
pub fn ps_line(line: &str) -> Option<(i32, Proc)> {
    let mut rest = line;
    let mut next = || {
        rest = rest.trim_start();
        let end = rest.find(' ').unwrap_or(rest.len());
        let (word, tail) = rest.split_at(end);
        rest = tail;
        word
    };
    let (pid, ppid) = (next().parse().ok()?, next().parse().ok()?);
    let rss: u64 = next().parse().ok()?;
    let cpu_us = ps_time_us(next())?;
    // "Tue Dec 22 21:42:00 2026" only has to be the same every time.
    let mut start = 0u64;
    for _ in 0..5 {
        start = next().bytes().fold(start, |h, b| h.wrapping_mul(131).wrapping_add(u64::from(b)));
    }
    let comm = rest.trim().to_string();
    Some((pid, Proc { ppid, start, cpu_us, kids_cpu_us: 0, disk: None, mem: rss * 1024, comm }))
}

/// Arguments and environment from the `KERN_PROCARGS2` buffer of macOS.
pub fn procargs2(buf: &[u8]) -> Option<(Vec<String>, Vec<Vec<u8>>)> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?).max(0) as usize;
    let rest = &buf[4..];
    let path_end = rest.iter().position(|b| *b == 0)?;
    let rest = &rest[path_end..];
    let rest = &rest[rest.iter().position(|b| *b != 0)?..];
    let mut words = rest.split(|b| *b == 0);
    let args = words.by_ref().take(argc).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
    Some((args, words.filter(|w| !w.is_empty()).map(<[u8]>::to_vec).collect()))
}

/// Keeps the variables that name a session; the rest may be secret.
pub fn session_env<'a>(vars: impl Iterator<Item = &'a [u8]>) -> Vec<(String, String)> {
    vars.filter_map(|v| {
        let (key, value) = std::str::from_utf8(v).ok()?.split_once('=')?;
        let known = crate::classify::SESSION_ENV.iter().any(|(k, _)| *k == key);
        known.then(|| (key.to_string(), value.to_string()))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_spaces_and_brackets_in_the_name() {
        let stat = "42 (a) b (c) S 7 1 1 0 -1 4 1 1 1 1 100 50 30 20 20 0 9 0 5555 1 1";
        let p = proc_stat(stat, "900 300 100 1 0 1 0", 10_000, 4096).unwrap();
        assert_eq!((p.comm.as_str(), p.ppid, p.start), ("a) b (c", 7, 5555));
        assert_eq!((p.cpu_us, p.kids_cpu_us, p.mem), (1_500_000, 500_000, 200 * 4096));
        let sd = proc_stat(&stat.replace("a) b (c", "systemd"), "", 10_000, 4096).unwrap();
        assert_eq!(sd.kids_cpu_us, 0);
    }

    #[test]
    fn io_without_cancelled_writes() {
        let text = "rchar: 9\nwchar: 9\nread_bytes: 4096\nwrite_bytes: 1000\ncancelled_write_bytes: 400\n";
        assert_eq!(proc_io(text), Some(Disk { read: 4096, written: 600 }));
        assert_eq!(proc_io(""), None);
    }

    #[test]
    fn machine_busy_time() {
        assert_eq!(busy_us("cpu  10 1 5 900 70 2 3 0 4 0\ncpu0 1 1", 10_000), Some(210_000));
    }

    #[test]
    fn containers_and_pods() {
        let id = "6e0c2544349bc4ef35e970acc69a5972143d511b9adc647f1b55da1206229a84";
        assert_eq!(docker_id(&format!("/system.slice/docker-{id}.scope/init")), Some(id));
        assert_eq!(docker_id("/system.slice/docker.service"), None);
        let pod = "/k3sworkloads.slice/k3sworkloads-kubepods-burstable-pod50cbdbeb_1111_4bcc_2222_333333333333.slice/cri-containerd-x.scope";
        assert_eq!(pod_uid(pod).as_deref(), Some("50cbdbeb-1111-4bcc-2222-333333333333"));
        let table = [
            ("tg_atv-web-7d9f8b6c5d-x2x4z_u1", "tg/atv-web"),
            ("db_pg100-1_u1", "db/pg100-1"),
            ("kube-system_node-agent-k8s2x_u1", "kube-system/node-agent"),
        ];
        for (dir, want) in table {
            assert_eq!(pod_dir(dir), Some(("u1".into(), want.into())));
        }
    }

    #[test]
    fn macos_ps() {
        assert_eq!(ps_time_us("1:02.50"), Some(62_500_000));
        assert_eq!(ps_time_us("2-01:00:00"), Some(176_400_000_000));
        let line = "  501     1  2048   0:01.00 Tue Dec 22 21:42:00 2026 /Applications/Google Chrome.app/x";
        let (pid, p) = ps_line(line).unwrap();
        assert_eq!((pid, p.ppid, p.cpu_us, p.mem), (501, 1, 1_000_000, 2 << 20));
        assert_eq!(p.comm, "/Applications/Google Chrome.app/x");
        assert_ne!(p.start, ps_line(&line.replace("42:00", "42:01")).unwrap().1.start);
    }

    #[test]
    fn macos_arguments_and_only_the_session_variables() {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        buf.extend(b"/bin/x\0\0\0\0x\0--flag\0PASSWORD=p\0CODEX_THREAD_ID=t1\0");
        let (args, env) = procargs2(&buf).unwrap();
        assert_eq!(args, vec!["x", "--flag"]);
        assert_eq!(session_env(env.iter().map(Vec::as_slice)), vec![("CODEX_THREAD_ID".into(), "t1".into())]);
    }
}
