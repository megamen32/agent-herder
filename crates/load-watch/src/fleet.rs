//! Other machines: the same program over ssh.

use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub name: String,
    /// `None`: this machine.
    pub ssh: Option<String>,
    /// Being off is normal for it.
    pub often_off: bool,
}

/// Lines "name ssh-target [often-off]"; the target "local" is this machine.
pub fn parse(text: &str) -> Vec<Machine> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").split_whitespace().collect::<Vec<_>>())
        .filter(|w| w.len() >= 2)
        .map(|w| Machine {
            name: w[0].to_string(),
            ssh: (w[1] != "local").then(|| w[1].to_string()),
            often_off: w[2..].contains(&"often-off"),
        })
        .collect()
}

/// ssh joins its arguments into one line for the remote shell.
pub fn quoted(args: &[String]) -> String {
    args.iter().map(|a| format!("'{}'", a.replace('\'', r"'\''"))).collect::<Vec<_>>().join(" ")
}

/// What to print for a machine. ssh itself answers 255 when it could not connect.
pub fn outcome(m: &Machine, code: Option<i32>, stdout: &str, stderr: &str) -> (String, bool) {
    match code {
        Some(0) => (stdout.to_string(), true),
        Some(255) if m.often_off => (format!("{}: не на связи. Для этой машины это нормально.\n", m.name), true),
        Some(255) => (format!("{}: НЕ ОТВЕЧАЕТ по ssh. {}\n", m.name, stderr.trim()), false),
        _ => (format!("{}: команда не удалась. {}{}\n", m.name, stdout, stderr.trim()), false),
    }
}

pub fn ask(m: &Machine, args: &[String]) -> (String, bool) {
    let mut command = match &m.ssh {
        None => {
            let mut c = Command::new(std::env::current_exe().unwrap_or_else(|_| "loadwatch".into()));
            c.args(args);
            c
        }
        Some(target) => {
            let mut c = Command::new("ssh");
            c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=6", "-o", "ServerAliveInterval=5", target]);
            c.arg(format!(".local/bin/loadwatch {}", quoted(args)));
            c
        }
    };
    match command.stdin(Stdio::null()).output() {
        Ok(o) => {
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            outcome(m, o.status.code(), &text(&o.stdout), &text(&o.stderr))
        }
        Err(e) => (format!("{}: {e}\n", m.name), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_list() {
        let list = parse("# машины\nserver-100 local\nmac-m1 user@mac often-off # ноутбук\n\nbroken\n");
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].ssh.as_deref(), list[0].often_off), (None, false));
        assert_eq!((list[1].ssh.as_deref(), list[1].often_off), (Some("user@mac"), true));
    }

    #[test]
    fn a_sleeping_laptop_is_normal_and_a_silent_server_is_not() {
        let m = |often_off| Machine { name: "m".into(), ssh: Some("m".into()), often_off };
        assert!(outcome(&m(true), Some(255), "", "timed out").1);
        assert!(!outcome(&m(false), Some(255), "", "timed out").1);
        assert!(!outcome(&m(true), Some(1), "", "failed").1);
        assert_eq!(outcome(&m(false), Some(0), "ok", ""), ("ok".into(), true));
    }

    #[test]
    fn remote_arguments_survive_the_shell() {
        assert_eq!(quoted(&["allow".into(), "it's; rm".into()]), r"'allow' 'it'\''s; rm'");
    }
}
