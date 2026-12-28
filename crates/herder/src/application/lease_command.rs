//! What a shell command changes that others share, so that whoever runs
//! commands for agents can mark it as taken without the agent saying a word.
//! The key names the thing changed, not the program or the worktree: a restart
//! holds the service on its host from every worktree, a build holds only its
//! own folder. An unknown command changes nothing shared. Pure.

const DEPTH: usize = 3;

/// Where a command runs.
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub host: &'a str,
    pub folder: &'a str,
    /// The address of the git remote, the same in every worktree and clone.
    pub repo: Option<&'a str>,
    /// The host herder itself runs on.
    pub own: &'a str,
}

/// The resources that the command line changes, each once.
pub fn changes(line: &str, place: Place) -> Vec<String> {
    let mut found = Vec::new();
    collect(line, place, DEPTH, &mut found);
    let mut once: Vec<String> = Vec::new();
    found.into_iter().for_each(|key| {
        if !once.contains(&key) {
            once.push(key);
        }
    });
    once
}

fn collect(line: &str, place: Place, depth: usize, found: &mut Vec<String>) {
    let mut folder = place.folder.to_owned();
    for command in commands(line) {
        let words: Vec<&str> = command.iter().map(String::as_str).collect();
        let words = bare(&words);
        let here = Place { folder: &folder, ..place };
        match words {
            ["cd", to, ..] => folder = joined(&folder, to),
            [shell, flag, inner, ..] if ["bash", "sh", "zsh"].contains(&program(shell)) && flag.starts_with('-') && flag.ends_with('c') && depth > 0 => {
                collect(inner, here, depth - 1, found);
            }
            ["ssh", rest @ ..] if depth > 0 => {
                if let Some((host, inner)) = remote(rest) {
                    collect(&inner.join(" "), Place { host, folder: "~", ..place }, depth - 1, found);
                }
            }
            _ => found.extend(changed(words, here)),
        }
    }
}

/// The host and the command of an `ssh`, whose options may have a value.
fn remote<'a, 'b>(words: &'b [&'a str]) -> Option<(&'a str, &'b [&'a str])> {
    let mut at = 0;
    while words.get(at)?.starts_with('-') {
        at += if words[at].len() == 2 && "bcDEeFIiJLlmOopQRSWw".contains(&words[at][1..]) { 2 } else { 1 };
    }
    let host = words[at].rsplit('@').next()?;
    Some((host, &words[at + 1..])).filter(|(_, inner)| !inner.is_empty())
}

fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The command itself, without what merely runs it.
fn bare<'a, 'b>(mut words: &'b [&'a str]) -> &'b [&'a str] {
    while let Some(first) = words.first() {
        let assigns = first.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        let runner = ["sudo", "nohup", "env", "time", "nice", "timeout", "exec"].contains(&program(first));
        if !assigns && !runner {
            break;
        }
        words = &words[1..];
        // The options of the runner and their plain numbers and names.
        while runner && words.first().is_some_and(|word| word.starts_with('-') || word.starts_with(|c: char| c.is_ascii_digit())) {
            let named = ["-u", "-g"].contains(&words[0]) && words.len() > 1;
            words = &words[if named { 2 } else { 1 }..];
        }
    }
    words
}

/// The words of each command of a line; quoted words stay whole.
fn commands(line: &str) -> Vec<Vec<String>> {
    let (mut all, mut words, mut word) = (Vec::new(), Vec::new(), None::<String>);
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => {
                if let Some(next) = chars.next().filter(|next| *next != '\n') {
                    word.get_or_insert_default().push(next);
                }
            }
            (None, ';' | '&' | '|' | '\n' | '(' | ')') => {
                words.extend(word.take());
                all.push(std::mem::take(&mut words));
            }
            (None, _) if c.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    all.push(words);
    all.retain(|words| !words.is_empty());
    all
}

fn joined(folder: &str, to: &str) -> String {
    if to.starts_with(['/', '~']) {
        return to.trim_end_matches('/').to_owned();
    }
    let mut parts: Vec<&str> = folder.trim_end_matches('/').split('/').collect();
    for part in to.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.len() > 1 => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// The value of an option, as `-n x`, `-nx`, `--name x` or `--name=x`.
fn option<'a>(words: &[&'a str], names: &[&str]) -> Option<&'a str> {
    words.iter().enumerate().find_map(|(at, word)| {
        names.iter().find_map(|name| {
            let rest = word.strip_prefix(name)?;
            match rest {
                "" => words.get(at + 1).copied(),
                _ if name.starts_with("--") => rest.strip_prefix('='),
                _ => Some(rest),
            }
        })
    })
}

/// The words that are no options, without the values of `valued` ones.
fn plain<'a>(words: &[&'a str], valued: &[&str]) -> Vec<&'a str> {
    let mut skip = false;
    let mut kept = Vec::new();
    for word in words {
        if std::mem::take(&mut skip) {
            continue;
        }
        if word.starts_with('-') {
            skip = valued.contains(word);
        } else {
            kept.push(*word);
        }
    }
    kept
}

fn last_part(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn changed(words: &[&str], place: Place) -> Vec<String> {
    let Some((first, rest)) = words.split_first() else { return Vec::new() };
    let one = |key: String| vec![key];
    match program(first) {
        "systemctl" => services(rest, place),
        "kubectl" | "k3s" => cluster(rest).into_iter().collect(),
        "docker" | "podman" | "docker-compose" => containers(program(first), rest, place),
        "npm" | "pnpm" | "yarn" | "cargo" | "twine" | "gh" if publishes(program(first), rest) => {
            one(format!("publish:{}", place.repo.map_or(place.folder, |repo| repo.trim_end_matches(".git"))))
        }
        name if builds(name, rest) => one(format!("folder:{}:{}", place.host, place.folder)),
        _ => Vec::new(),
    }
}

fn services(words: &[&str], place: Place) -> Vec<String> {
    let host = option(words, &["-H", "--host"]).and_then(|name| name.rsplit('@').next()).unwrap_or(place.host);
    let words = plain(words, &["-H", "--host", "-M", "--machine", "-t"]);
    let Some((verb, units)) = words.split_first() else { return Vec::new() };
    let changes = ["restart", "try-restart", "reload-or-restart", "stop", "start", "reload", "disable", "enable"];
    if !changes.contains(verb) {
        return Vec::new();
    }
    let home = host == place.own || place.own.ends_with(&format!("-{host}"));
    let key = |unit: &&str| match unit.trim_end_matches(".service") {
        // The name that rollouts of herder take.
        "agent-herder" if home => "herder-restart".to_owned(),
        unit => format!("service:{host}/{unit}"),
    };
    units.iter().map(key).collect()
}

fn cluster(words: &[&str]) -> Option<String> {
    let valued = ["-n", "--namespace", "-f", "--filename", "-k", "--kustomize", "--context", "--kubeconfig", "-l", "-p", "--patch", "--type", "-c"];
    let space = option(words, &["-n", "--namespace"]).unwrap_or("default");
    let words_only = plain(words, &valued);
    let words_only = words_only.strip_prefix(&["kubectl"]).unwrap_or(&words_only);
    let named = |rest: &[&str]| match rest {
        [target, ..] if target.contains('/') => Some((*target).to_owned()),
        [kind, name, ..] => Some(format!("{kind}/{name}")),
        _ => None,
    };
    // One name for every way to write the kind.
    let short = |target: String| match target.split_once('/') {
        Some(("deploy" | "deployment" | "deployments" | "deployment.apps", name)) => format!("deployment/{name}"),
        _ => target,
    };
    let target = match words_only {
        ["set", "image", rest @ ..] | ["rollout", "restart" | "undo", rest @ ..] => named(rest),
        ["scale" | "patch" | "edit" | "delete" | "annotate" | "label", rest @ ..] if !rest.is_empty() => named(rest),
        ["apply" | "replace" | "delete" | "create", ..] => {
            option(words, &["-f", "--filename", "-k", "--kustomize"]).filter(|file| *file != "-").map(|file| last_part(file).to_owned())
        }
        _ => None,
    };
    target.map(|target| format!("k8s:{space}/{}", short(target)))
}

fn containers(program: &str, words: &[&str], place: Place) -> Vec<String> {
    let valued = ["-f", "--file", "-p", "--project-name", "--profile", "--env-file", "-t", "--time"];
    let words_only = plain(words, &valued);
    let rest = match (program, &words_only[..]) {
        ("docker-compose", rest) => Some(rest),
        (_, ["compose", rest @ ..]) => Some(rest),
        _ => None,
    };
    if let Some(rest) = rest {
        let project = option(words, &["-p", "--project-name"]).unwrap_or_else(|| last_part(place.folder));
        let changes = matches!(rest.first(), Some(&("up" | "down" | "restart" | "stop" | "start" | "rm" | "create")));
        return changes.then(|| format!("compose:{}/{project}", place.host)).into_iter().collect();
    }
    match &words_only[..] {
        ["restart" | "stop" | "start" | "rm" | "kill", names @ ..] => {
            names.iter().map(|name| format!("container:{}/{name}", place.host)).collect()
        }
        _ => Vec::new(),
    }
}

fn publishes(program: &str, words: &[&str]) -> bool {
    match (program, plain(words, &["-R", "--repo", "-p", "--package"]).as_slice()) {
        ("twine", ["upload", ..]) | ("gh", ["release", "create" | "upload" | "edit" | "delete", ..]) => true,
        ("npm" | "pnpm" | "yarn" | "cargo", ["publish", ..]) => !words.contains(&"--dry-run"),
        _ => false,
    }
}

fn builds(program: &str, words: &[&str]) -> bool {
    let verb = plain(words, &[]);
    match (program, verb.as_slice()) {
        ("cargo", ["build" | "test" | "check" | "clippy" | "run" | "bench" | "nextest", ..]) => true,
        ("npm" | "pnpm" | "yarn", ["ci" | "install" | "i" | "test" | "build", ..]) => true,
        ("npm" | "pnpm" | "yarn", ["run", script, ..]) => script.contains("build") || script.contains("test"),
        ("go", ["build" | "test", ..]) => true,
        ("make" | "pytest" | "gradlew" | "xcodebuild", _) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Place = Place {
        host: "server-100",
        folder: "/home/me/wt/a",
        repo: Some("git@github.com:me/app.git"),
        own: "roomhacker-server-100",
    };

    fn of(line: &str) -> Vec<String> {
        changes(line, AT)
    }

    #[test]
    fn a_restart_holds_the_service_on_its_host() {
        for (line, keys) in [
            ("systemctl --user restart agent-herder.service", vec!["herder-restart"]),
            ("sudo -u root systemctl restart nginx redis", vec!["service:server-100/nginx", "service:server-100/redis"]),
            ("XDG_RUNTIME_DIR=/run/user/1000 timeout 30 systemctl --user stop x", vec!["service:server-100/x"]),
            ("systemctl -H me@server-44 restart nginx", vec!["service:server-44/nginx"]),
            ("systemctl --host=server-44 --user restart agent-herder", vec!["service:server-44/agent-herder"]),
            ("systemctl status nginx", vec![]),
            ("systemctl --user daemon-reload", vec![]),
            ("ssh -p 22 me@server-44 'systemctl restart agent-herder'", vec!["service:server-44/agent-herder"]),
            ("ssh server-44 uptime", vec![]),
            ("bash -lc 'systemctl restart nginx && systemctl restart nginx'", vec!["service:server-100/nginx"]),
        ] {
            assert_eq!(of(line), keys, "{line}");
        }
    }

    #[test]
    fn a_rollout_holds_what_it_replaces() {
        for (line, key) in [
            ("kubectl -n web set image deploy/site site=img:2", "k8s:web/deployment/site"),
            ("kubectl rollout restart deployment site -n web", "k8s:web/deployment/site"),
            ("k3s kubectl apply -n web -f deploy/site.yaml", "k8s:web/site.yaml"),
            ("kubectl apply --filename=/x/y.yaml", "k8s:default/y.yaml"),
            ("docker compose -f x.yml up -d", "compose:server-100/a"),
            ("docker compose -p site up -d", "compose:server-100/site"),
            ("cd ../site && docker-compose down", "compose:server-100/site"),
            ("docker restart site", "container:server-100/site"),
            ("npm publish --tag dev", "publish:git@github.com:me/app"),
            ("gh release create v1", "publish:git@github.com:me/app"),
        ] {
            assert_eq!(of(line), [key], "{line}");
        }
        for harmless in ["kubectl get pods -n web", "kubectl logs deploy/site", "docker compose ps", "docker ps", "npm publish --dry-run", "gh pr list"] {
            assert_eq!(of(harmless), [""; 0], "{harmless}");
        }
    }

    #[test]
    fn a_build_holds_only_its_folder() {
        assert_eq!(of("cargo test --locked | tail"), ["folder:server-100:/home/me/wt/a"]);
        assert_eq!(of("cd /home/me/wt/b/ && nice -n 10 cargo build"), ["folder:server-100:/home/me/wt/b"]);
        assert_eq!(of("cd crates/x; npm run build:web"), ["folder:server-100:/home/me/wt/a/crates/x"]);
        assert_eq!(of("npm run dev"), [""; 0]);
    }

    #[test]
    fn words_about_a_command_are_no_command() {
        for line in ["echo 'systemctl restart nginx'", "grep -rn \"cargo test\" .", "git commit -m 'x; systemctl restart y'", "", "&&", "'", "ssh -p", "sudo"] {
            assert_eq!(of(line), [""; 0], "{line}");
        }
    }
}
