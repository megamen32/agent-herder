//! Turns a process into words the owner knows: which service, agent session,
//! container or app it belongs to, and what it was doing. Pure.
//!
//! Command arguments may hold secrets, so only a program name, a script name and
//! a project directory ever leave this module.

/// What is known about one process. The first item of a chain is the process
/// itself, the next ones are its ancestors.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub comm: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub cgroup: String,
    /// `(agent, session id)` from the environment or the arguments.
    pub session: Option<(String, String)>,
    /// Container or pod name, if its id could be resolved.
    pub container: Option<String>,
    pub kernel: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label {
    pub who: String,
    pub what: String,
}

/// The only environment variables that are ever looked at.
pub const SESSION_ENV: [(&str, &str); 4] = [
    ("OPENCODE_SESSION_ID", "OpenCode"),
    ("CODEX_THREAD_ID", "Codex"),
    ("CODEX_SESSION_ID", "Codex"),
    ("CLAUDE_CODE_SESSION_ID", "Claude"),
];

pub fn session_of(env: &[(String, String)], args: &[String]) -> Option<(String, String)> {
    for (key, agent) in SESSION_ENV {
        if let Some((_, id)) = env.iter().find(|(k, v)| k == key && !v.is_empty()) {
            return Some((agent.to_string(), id.clone()));
        }
    }
    if !args.first().is_some_and(|a| a.contains("claude")) {
        return None;
    }
    let mut after_flag = args.iter().skip_while(|a| !matches!(a.as_str(), "--session-id" | "--resume"));
    after_flag.next();
    after_flag
        .next()
        .filter(|v| v.len() >= 8 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|id| ("Claude".to_string(), id.clone()))
}

fn base(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

const INTERPRETERS: [&str; 14] = [
    "python", "python2", "python3", "node", "bun", "deno", "bash", "sh", "zsh", "dash", "ruby", "perl", "php", "MainThread",
];

fn is_interpreter(name: &str) -> bool {
    INTERPRETERS.contains(&name) || (name.starts_with("python3.") && name.len() <= 11)
}

/// Program and, for an interpreter, its script. Never any other argument.
pub fn program(f: &Facts) -> (String, Option<String>) {
    let first = f.args.first().map_or("", String::as_str);
    // A process may overwrite its command line with a title such as "postgres: writer".
    // Names of macOS apps have spaces in them.
    let words_end = if first.contains(".app/") { first.len() } else { first.find(char::is_whitespace).unwrap_or(first.len()) };
    let head = first[..words_end].trim_end_matches(':');
    let mut name = base(head).trim_start_matches('-').to_string();
    if name.is_empty() {
        name = f.comm.clone();
    }
    if name.starts_with(|c: char| c.is_ascii_digit()) && head.contains("claude") {
        name = "claude".into();
    }
    if !is_interpreter(&name) {
        return (name, None);
    }
    let mut rest = f.args.iter().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-c" | "-e" | "-lc" | "--eval" => return (name, None),
            "-m" => return (name, rest.next().cloned()),
            a if a.starts_with('-') => continue,
            "run" => continue,
            a => {
                let script = base(a);
                let sane = script.len() <= 60 && !script.contains(['=', '@', ' ', '\n', ':']);
                return (name, sane.then(|| script.to_string()));
            }
        }
    }
    (name, None)
}

/// "сборка" or "тесты", if the process is a build tool.
fn activity(f: &Facts) -> Option<(&'static str, String)> {
    let (name, script) = program(f);
    let has = |words: &[&str]| f.args.iter().skip(1).any(|a| words.contains(&a.as_str()));
    let tool = script.as_deref().map(|s| s.trim_end_matches(".js").trim_end_matches(".mjs"));
    if matches!(tool, Some("pytest" | "vitest" | "jest" | "playwright")) {
        return Some(("тесты", tool.unwrap_or_default().to_string()));
    }
    if matches!(tool, Some("tsc" | "vite" | "webpack" | "esbuild")) {
        return Some(("сборка", tool.unwrap_or_default().to_string()));
    }
    match name.as_str() {
        "cargo" if has(&["test", "nextest"]) => Some(("тесты", name)),
        "go" if has(&["test"]) => Some(("тесты", name)),
        "go" if !has(&["build", "vet", "install", "generate"]) => None,
        "pytest" | "vitest" | "jest" => Some(("тесты", name)),
        "cargo" | "go" | "rustc" | "cc1" | "cc1plus" | "gcc" | "g++" | "clang" | "ld" | "ld.lld" | "mold" | "make"
        | "ninja" | "cmake" | "gradle" | "xcodebuild" | "swiftc" | "tsc" | "esbuild" | "buildkitd" => {
            Some(("сборка", name))
        }
        n if n.ends_with(".test") => Some(("тесты", n.to_string())),
        _ => None,
    }
}

/// Directories that hold projects rather than being one.
const HOLDERS: [&str; 24] = [
    "agents-projects", "PycharmProjects", "openchamber-work", "Projects", "projects", "work", "worktrees", ".worktrees",
    "src", "repos", "srv", "opt", "tmp", ".tmp", "var", "lib", "agent-scratch", "expiring", "storage", "cargo-builds",
    "private", "Documents", "code", "mnt",
];

pub fn project(cwd: &str) -> Option<String> {
    let mut parts: Vec<&str> = cwd.split('/').filter(|p| !p.is_empty()).collect();
    if matches!(parts.first(), Some(&"home" | &"Users")) {
        parts.drain(..parts.len().min(2));
    }
    if matches!(parts.first(), Some(&"proc" | &"sys" | &"dev" | &"run" | &"Library")) {
        return None;
    }
    let name = parts.into_iter().find(|p| !HOLDERS.contains(p))?;
    // Copies of a project, and temporary folders named with a random number.
    let name = name.strip_suffix("-worktrees").or_else(|| name.strip_suffix("-wt")).unwrap_or(name);
    let bare = name.trim_end_matches(|c: char| c.is_ascii_digit());
    Some(if name.len() - bare.len() >= 6 && !bare.is_empty() { bare } else { name }.to_string())
}

fn unescape_unit(name: &str) -> String {
    name.replace("\\x2d", "-")
}

fn short_session(id: &str) -> String {
    let bare = id.strip_prefix("session_").or_else(|| id.strip_prefix("cse_")).unwrap_or(id);
    // OpenCode ids share their beginning, so more of them is needed.
    bare.chars().take(if bare.starts_with("ses_") { 16 } else { 8 }).collect()
}

fn mac_app(args0: &str) -> Option<String> {
    let end = args0.find(".app/")?;
    Some(base(&args0[..end]).to_string())
}

fn owner(chain: &[Facts]) -> String {
    let me = &chain[0];
    if me.kernel {
        return "ядро Linux".into();
    }
    if let Some((agent, id)) = chain.iter().find_map(|f| f.session.as_ref()) {
        return format!("сессия {agent} {}", short_session(id));
    }
    if let Some(name) = &me.container {
        return format!("контейнер {name}");
    }
    // The innermost unit; a service may keep its processes in groups of its own below it.
    let unit = me.cgroup.split('/').rev().find(|p| p.ends_with(".service") || p.ends_with(".scope"));
    match unit.map(unescape_unit) {
        Some(u) if u.starts_with("user@") => "рабочий стол".into(),
        Some(u) if u == "init.scope" => "systemd".into(),
        Some(u) if u.starts_with("session-") => "вход по ssh или терминал".into(),
        Some(u) if u.starts_with("docker-") || u.starts_with("cri-containerd-") => {
            let id = u.split('-').next_back().unwrap_or("").trim_end_matches(".scope");
            format!("контейнер {}", id.chars().take(12).collect::<String>())
        }
        Some(u) if u.ends_with(".service") => format!("сервис {}", u.trim_end_matches(".service")),
        Some(u) => {
            let bare = u.trim_end_matches(".scope").trim_start_matches("app-");
            format!("приложение {}", bare.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-'))
        }
        None if me.cgroup.contains(":docker:") => "сборка образа docker".into(),
        None if !me.cgroup.is_empty() && me.cgroup != "/" => {
            format!("группа {}", unescape_unit(base(&me.cgroup)))
        }
        None => {
            // macOS: the app, or the topmost process launchd started.
            let app = chain.iter().find_map(|f| mac_app(f.args.first().map_or("", String::as_str)));
            let root = chain.iter().rev().find(|f| f.comm != "launchd").unwrap_or(me);
            app.map_or_else(|| format!("программа {}", program(root).0), |a| format!("приложение {a}"))
        }
    }
}

pub fn label(chain: &[Facts]) -> Label {
    let me = &chain[0];
    let who = owner(chain);
    if me.kernel {
        let name = me.comm.split(['/', ':']).next().unwrap_or("");
        return Label { who, what: name.trim_end_matches(|c: char| c.is_ascii_digit()).to_string() };
    }
    let place = |f: &Facts| {
        let known = f.container.is_none() && !f.cwd.is_empty();
        known.then(|| project(&f.cwd)).flatten().map_or_else(String::new, |p| format!(" · {p}"))
    };
    // The outermost build tool names the build: cargo, not each rustc under it.
    let build = chain
        .iter()
        .take_while(|f| f.cgroup == me.cgroup)
        .filter_map(|f| activity(f).map(|a| (a, f)))
        .last();
    let what = match build {
        Some(((kind, tool), f)) => format!("{kind} {tool}{}", place(f)),
        None => {
            let (name, script) = program(me);
            format!("{name}{}{}", script.map_or_else(String::new, |s| format!(" {s}")), place(me))
        }
    };
    Label { who, what }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(cgroup: &str, cwd: &str, args: &[&str]) -> Facts {
        Facts {
            comm: args.first().map_or("", |a| base(a)).to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: cwd.into(),
            cgroup: cgroup.into(),
            ..Facts::default()
        }
    }

    fn both(chain: &[Facts]) -> (String, String) {
        let l = label(chain);
        (l.who, l.what)
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    const OPENCODE: &str = "/system.slice/opencode.service";

    #[test]
    fn services_containers_and_apps_are_named_by_their_unit() {
        let table = [
            ("/system.slice/falco-modern-bpf.service", "сервис falco-modern-bpf"),
            ("/system.slice/system-gptadmin\\x2dnode.slice/gptadmin-node@server-100.service/hub", "сервис gptadmin-node@server-100"),
            ("/user.slice/user-1000.slice/user@1000.service/app.slice/agent-herder.service", "сервис agent-herder"),
            ("/user.slice/user-1000.slice/user@1000.service/app.slice/app-minimax-code-10528.scope", "приложение minimax-code"),
            ("/user.slice/user-1000.slice/session-43.scope", "вход по ssh или терминал"),
            ("/user.slice/user-1000.slice/user@1000.service/init.scope", "systemd"),
            ("/system.slice/docker-6e0c2544349bc4ef35e970ac.scope", "контейнер 6e0c2544349b"),
            ("/k3scontrol.slice/k3scontrol-images.slice/runtime", "группа runtime"),
            ("/system.slice/system.slice:docker:sgzrlgcb920lhiqd80vh33rq4", "сборка образа docker"),
        ];
        for (cgroup, who) in table {
            assert_eq!(label(&[f(cgroup, "/", &["/usr/bin/x"])]).who, who, "{cgroup}");
        }
        let mut named = f("/system.slice/docker-6e0c.scope", "/app", &["python", "-m", "universal_userio.runtime"]);
        named.container = Some("userio".into());
        assert_eq!(both(&[named]), pair("контейнер userio", "python universal_userio.runtime"));
    }

    #[test]
    fn a_session_wins_over_the_service_that_runs_it_and_covers_its_descendants() {
        let mut shell = f(OPENCODE, "/home/r/PycharmProjects/ATV/x", &["/bin/bash", "-c", "secret=1 rsync a b"]);
        shell.session = Some(("OpenCode".into(), "ses_d8eec98d2ffehv4Vc7IHBEcdnX".into()));
        let rsync = f(OPENCODE, "/home/r/PycharmProjects/ATV/x", &["rsync", "a", "b"]);
        assert_eq!(both(&[rsync, shell]), pair("сессия OpenCode ses_d8eec98d2ffe", "rsync · ATV"));
    }

    #[test]
    fn a_build_is_named_once_by_its_outermost_tool() {
        let cwd = "/home/r/agents-projects/agent-herder/crates/herder";
        let cargo = f(OPENCODE, cwd, &["/home/r/.cargo/bin/cargo", "build"]);
        let rustc = f(OPENCODE, "/home/r/.cargo/registry", &["rustc", "--crate-name", "serde"]);
        assert_eq!(label(&[rustc, cargo]).what, "сборка cargo · agent-herder");
        assert_eq!(label(&[f(OPENCODE, cwd, &["cargo", "test", "--locked"])]).what, "тесты cargo · agent-herder");
        assert_eq!(label(&[f(OPENCODE, cwd, &["node", "/x/node_modules/.bin/vitest"])]).what, "тесты vitest · agent-herder");
    }

    #[test]
    fn arguments_never_reach_the_label() {
        for args in [
            vec!["curl", "-H", "Authorization: hunter2"],
            vec!["python3", "-c", "print('hunter2')"],
            vec!["bash", "-lc", "TOKEN=hunter2 run"],
            vec!["node", "https://u:hunter2@host/x y"],
            vec!["postgres: writer hunter2"],
        ] {
            assert!(!label(&[f(OPENCODE, "/", &args)]).what.contains("hunter2"), "{args:?}");
        }
    }

    #[test]
    fn projects_are_found_under_the_folders_that_hold_them() {
        let table = [
            ("/home/roomhacker/PycharmProjects/TelegramAuto/ATV", Some("TelegramAuto")),
            ("/home/roomhacker/agents-projects/agent-herder", Some("agent-herder")),
            ("/srv/agent-scratch/.tmp/expiring/subs-lab", Some("subs-lab")),
            ("/Users/user/Documents/site", Some("site")),
            ("/home/roomhacker", None),
            ("/", None),
            ("/proc/4144/fdinfo", None),
            ("/Users/user/Library/Containers/x", None),
            ("/home/roomhacker/agents-projects/agent-herder-worktrees/load-watch", Some("agent-herder")),
            ("/tmp/TestSameKeyBreak2052005258/001", Some("TestSameKeyBreak")),
        ];
        for (cwd, want) in table {
            assert_eq!(project(cwd).as_deref(), want, "{cwd}");
        }
    }

    #[test]
    fn sessions_come_from_known_variables_or_the_claude_command_line() {
        let env = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
        let args = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let some = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(session_of(&env("CLAUDE_CODE_SESSION_ID", "003ec574-2323"), &[]), some("Claude", "003ec574-2323"));
        assert_eq!(session_of(&env("REDIS_SESSION_URL", "redis://x"), &[]), None);
        assert_eq!(
            session_of(&[], &args(&["/x/claude/versions/2.1.333", "--session-id", "003ec574-2323"])),
            some("Claude", "003ec574-2323")
        );
        assert_eq!(session_of(&[], &args(&["restic", "--resume", "003ec574-2323"])), None);
    }

    #[test]
    fn kernel_threads_and_mac_processes_have_names_too() {
        let mut k = f("/", "", &[]);
        k.comm = "kworker/u417:3".into();
        k.kernel = true;
        assert_eq!(both(&[k]), pair("ядро Linux", "kworker"));
        let helper = f("", "/", &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"]);
        assert_eq!(both(&[helper]), pair("приложение Google Chrome", "Google Chrome"));
        let chain = [f("", "/", &["rg"]), f("", "/", &["/opt/bin/worker"]), f("", "/", &["launchd"])];
        assert_eq!(label(&chain).who, "программа worker");
    }

    #[test]
    fn a_versioned_claude_binary_is_called_claude() {
        assert_eq!(program(&f("", "", &["/home/r/.local/share/claude/versions/2.1.333", "x"])).0, "claude");
    }
}
