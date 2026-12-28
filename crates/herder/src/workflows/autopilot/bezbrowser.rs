//! Bezbrowser binding of each autopilot account. The binding is not read from the service
//! environment: it comes from the admitted `chatgpt-<profile>-srv` seat, or the trusted owner
//! profile when no seat has started. Every decision is
//! pure (`config_path`, `plan`, `owner_profile_paths`, `instance_source`); the effects are only
//! the argv and profile-file reads at the end of the file.
use super::tick_loop::Account;
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::{OnceLock, RwLock}};

/// Key of the bezbrowser config path inside an instance profile's `ahap_env`.
pub const CONFIG_KEY: &str = "AHAP_BEZBROWSER_CONFIG";
/// Flag that names an owner profile file on the process command line.
pub const PROFILE_FLAG: &str = "--trusted-owner-profile";

/// The part of an owner profile that names its instance and its adapter environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceSource {
    pub instance: String,
    pub ahap_env: BTreeMap<String, String>,
    /// The instance's `code_home` (absolute): the HOME its runner process starts with. None when the
    /// profile has no absolute `code_home`.
    pub home: Option<PathBuf>,
}

/// The settings of an admitted seat, not a copy of the desired profile file.
static RUNNING_SOURCES: OnceLock<RwLock<BTreeMap<String, InstanceSource>>> = OnceLock::new();

impl InstanceSource {
    /// Pure: keep only the paths and scope consumed by the autopilot, never other env values.
    pub fn launched(instance: &str, env: &BTreeMap<String, String>, home: &Path) -> Self {
        let keys = [CONFIG_KEY, "AHAP_BROWSER_ACCOUNT_SCOPE", "AGENT_HERDER_BROWSER_DRAFT_ROOT"];
        Self { instance: instance.to_owned(), ahap_env: keys.into_iter()
            .filter_map(|key| env.get(key).map(|value| (key.to_owned(), value.clone()))).collect(),
            home: home.is_absolute().then(|| home.to_path_buf()) }
    }
}

/// Edge: publish only after the owner has actually started or been admitted.
pub fn publish_running_source(source: InstanceSource) {
    RUNNING_SOURCES.get_or_init(Default::default).write().unwrap_or_else(|e| e.into_inner())
        .insert(source.instance.clone(), source);
}

/// Pure: a seat's settings win over its changed file. Do not add a removed desired owner.
fn running_sources(desired: Vec<InstanceSource>, running: &BTreeMap<String, InstanceSource>) -> Vec<InstanceSource> {
    desired.into_iter().map(|source| running.get(&source.instance).cloned().unwrap_or(source)).collect()
}

/// Pure: the instance that serves the ChatGPT account of `profile`.
pub fn instance_name(profile: &str) -> String {
    format!("chatgpt-{profile}-srv")
}

/// Pure: the bezbrowser config path of `profile`, from its matching instance profile. The path
/// must be absolute and free of `..`; the file itself is checked by the loader.
pub fn config_path(profile: &str, sources: &[InstanceSource]) -> Result<PathBuf, String> {
    let instance = instance_name(profile);
    let source = sources
        .iter()
        .find(|source| source.instance == instance)
        .ok_or_else(|| format!("instance profile {instance} not found"))?;
    let raw = source
        .ahap_env
        .get(CONFIG_KEY)
        .ok_or_else(|| format!("{instance} has no {CONFIG_KEY}"))?;
    let path = Path::new(raw);
    let plain = path.is_absolute() && !path.components().any(|part| part == std::path::Component::ParentDir);
    if !plain {
        return Err(format!("{CONFIG_KEY} of {instance} is not an absolute path"));
    }
    Ok(path.to_path_buf())
}

/// Pure: one entry per account that has a usable binding, in account order, and one warning
/// per account that was skipped. `load` reads and checks the config file; a failure skips only
/// that account.
pub fn plan<'a, T>(
    accounts: &'a [Account],
    sources: &[InstanceSource],
    load: impl Fn(&Path) -> Result<T, String>,
) -> (Vec<(&'a Account, T)>, Vec<String>) {
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    for account in accounts {
        match config_path(&account.profile, sources).and_then(|path| load(&path)) {
            Ok(value) => kept.push((account, value)),
            Err(reason) => skipped.push(format!("autopilot account {}: bezbrowser {reason}; skipped", account.profile)),
        }
    }
    (kept, skipped)
}

/// Pure: the owner profile paths named after `--trusted-owner-profile` in the argv.
pub fn owner_profile_paths(args: &[String]) -> Vec<PathBuf> {
    args.windows(2)
        .filter(|pair| pair[0] == PROFILE_FLAG)
        .map(|pair| PathBuf::from(&pair[1]))
        .collect()
}

/// Pure: the instance source of one owner profile document, or None when it has no owner.
/// Non-string values in `ahap_env` are dropped.
pub fn instance_source(document: &str) -> Option<InstanceSource> {
    let value: serde_json::Value = serde_json::from_str(document).ok()?;
    let owner = value.get("owner")?;
    let instance = owner.get("instance")?.as_str()?.to_owned();
    let ahap_env = owner
        .get("ahap_env")
        .and_then(serde_json::Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let home = owner
        .get("code_home")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    Some(InstanceSource { instance, ahap_env, home })
}

/// Edge: the owner profiles this process was started with, read from its own argv.
pub fn sources_from_process() -> Vec<InstanceSource> {
    let args: Vec<String> = std::env::args().collect();
    sources_from_args(&args)
}

/// Pure: the optional list path in the process arguments.
fn owner_list_path(args: &[String]) -> Option<PathBuf> {
    args.windows(2).find(|pair| pair[0] == "--owner-profile-list")
        .map(|pair| PathBuf::from(&pair[1]))
}

/// Edge: reread the desired profiles on each tick; use launched settings for their running seats.
fn sources_from_args(args: &[String]) -> Vec<InstanceSource> {
    let base = read_instance_sources(&owner_profile_paths(args));
    #[cfg(unix)]
    let listed = owner_list_path(args)
        .and_then(|path| crate::protected_read::read_trusted_text(&path, crate::owner_profile_list::MAX_LIST_BYTES).ok())
        .and_then(|text| crate::owner_profile_list::parse(&text).ok())
        .map(|paths| read_instance_sources(&paths))
        .unwrap_or_default();
    #[cfg(not(unix))]
    let listed = Vec::new();
    let keyed = |sources: Vec<InstanceSource>| sources.into_iter()
        .map(|source| (source.instance.clone(), source)).collect();
    let desired = crate::owner_profile_merge::effective(keyed(base), keyed(listed))
        .into_iter().map(|(_, source)| source).collect();
    let running = RUNNING_SOURCES.get_or_init(Default::default).read().unwrap_or_else(|e| e.into_inner());
    running_sources(desired, &running)
}

/// Edge: instance sources of the given owner profile files. A file that is missing, not a
/// regular file, or not owned by this user with no group/other access is ignored.
pub fn read_instance_sources(paths: &[PathBuf]) -> Vec<InstanceSource> {
    paths
        .iter()
        .filter_map(|path| read_private_document(path))
        .filter_map(|document| instance_source(&document))
        .collect()
}

/// The largest owner profile, the same limit as the launcher has.
const MAX_PROFILE_BYTES: usize = 16_384;

/// Edge: the text of a private profile file. Profiles hold authority material, so the rules of the
/// launcher apply: a private plain file in a directory that other users cannot replace.
#[cfg(unix)]
fn read_private_document(path: &Path) -> Option<String> {
    crate::protected_read::read_trusted_text(path, MAX_PROFILE_BYTES).ok()
}

#[cfg(not(unix))]
fn read_private_document(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let plain = metadata.is_file() && metadata.len() <= MAX_PROFILE_BYTES as u64;
    plain.then(|| std::fs::read_to_string(path).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(instance: &str, env: &[(&str, &str)]) -> InstanceSource {
        InstanceSource {
            instance: instance.into(),
            ahap_env: env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            home: None,
        }
    }

    fn account(profile: &str) -> Account {
        Account {
            profile: profile.into(),
            account: format!("{profile}-account"),
            worker: "worker".into(),
            summarizer: "summarizer".into(),
            leader: "leader".into(),
            callback: None,
            instance: None, mention: None, model: None,
        }
    }

    /// Loader fake: only paths ending in `good.json` read; no file is touched.
    fn fake_load(path: &Path) -> Result<String, String> {
        if path.ends_with("good.json") {
            Ok(path.display().to_string())
        } else {
            Err("bezbrowser config is unreadable".into())
        }
    }

    #[test]
    fn instance_name_table() {
        let cases = [("maha", "chatgpt-maha-srv"), ("pro100", "chatgpt-pro100-srv")];
        for (profile, expected) in cases {
            assert_eq!(instance_name(profile), expected, "profile={profile}");
        }
    }

    #[test]
    fn config_path_table() {
        let sources = vec![
            source("chatgpt-maha-srv", &[(CONFIG_KEY, "/home/u/maha.json")]),
            source("chatgpt-pro100-srv", &[]),
            source("chatgpt-relative-srv", &[(CONFIG_KEY, "relative.json")]),
            source("chatgpt-dotdot-srv", &[(CONFIG_KEY, "/home/u/../etc/x.json")]),
            source("opencode-main", &[(CONFIG_KEY, "/home/u/other.json")]),
        ];
        // (profile, expected path; None means an error is expected)
        let cases: Vec<(&str, Option<&str>)> = vec![
            ("maha", Some("/home/u/maha.json")),
            ("pro100", None),
            ("missing", None),
            ("relative", None),
            ("dotdot", None),
            ("main", None),
        ];
        for (profile, expected) in cases {
            let got = config_path(profile, &sources);
            match expected {
                Some(path) => assert_eq!(got, Ok(PathBuf::from(path)), "profile={profile}"),
                None => assert!(got.is_err(), "profile={profile} got {got:?}"),
            }
        }
        assert!(config_path("pro100", &sources).unwrap_err().contains(CONFIG_KEY));
        assert!(config_path("missing", &sources).unwrap_err().contains("chatgpt-missing-srv"));
    }

    #[test]
    fn plan_table() {
        let good = |profile: &str, path: &str| source(&instance_name(profile), &[(CONFIG_KEY, path)]);
        let cases: Vec<(Vec<&str>, Vec<InstanceSource>, Vec<&str>, usize)> = vec![
            // no accounts: nothing bound, nothing to warn about
            (vec![], vec![], vec![], 0),
            // both profiles resolve and load
            (
                vec!["maha", "pro100"],
                vec![good("maha", "/c/good.json"), good("pro100", "/c/good.json")],
                vec!["maha", "pro100"],
                0,
            ),
            // profile missing: that account is skipped, the other is kept
            (vec!["maha", "pro100"], vec![good("maha", "/c/good.json")], vec!["maha"], 1),
            // config unreadable: that account is skipped, the other is kept
            (
                vec!["maha", "pro100"],
                vec![good("maha", "/c/bad.json"), good("pro100", "/c/good.json")],
                vec!["pro100"],
                1,
            ),
            // nothing usable: every account is skipped with a warning
            (vec!["maha"], vec![], vec![], 1),
        ];
        for (profiles, sources, bound, warnings) in cases {
            let accounts: Vec<Account> = profiles.iter().map(|p| account(p)).collect();
            let (kept, skipped) = plan(&accounts, &sources, fake_load);
            let names: Vec<&str> = kept.iter().map(|(account, _)| account.profile.as_str()).collect();
            assert_eq!(names, bound, "profiles={profiles:?}");
            assert_eq!(skipped.len(), warnings, "profiles={profiles:?} skipped={skipped:?}");
            assert!(skipped.iter().all(|line| line.contains("skipped")));
        }
    }

    #[test]
    fn plan_keeps_the_loaded_value_for_each_account() {
        let accounts = vec![account("maha")];
        let sources = vec![source("chatgpt-maha-srv", &[(CONFIG_KEY, "/c/good.json")])];
        let (kept, _) = plan(&accounts, &sources, fake_load);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].1, "/c/good.json");
    }

    #[test]
    fn owner_profile_paths_table() {
        let args = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
        let cases: Vec<(Vec<&str>, Vec<&str>)> = vec![
            (vec![], vec![]),
            (vec!["herder-http", "--listen", "127.0.0.1:1"], vec![]),
            (
                vec!["herder-http", "--trusted-owner-profile", "/a.json", "--trusted-owner-profile", "/b.json"],
                vec!["/a.json", "/b.json"],
            ),
            // a flag without its value is ignored
            (vec!["herder-http", "--trusted-owner-profile"], vec![]),
        ];
        for (argv, expected) in cases {
            let got: Vec<PathBuf> = owner_profile_paths(&args(&argv));
            let want: Vec<PathBuf> = expected.iter().map(PathBuf::from).collect();
            assert_eq!(got, want, "argv={argv:?}");
        }
    }

    #[test]
    fn owner_list_path_table() {
        for (args, expected) in [(vec![], None), (vec!["--owner-profile-list"], None),
            (vec!["--trusted-owner-profile", "/a", "--owner-profile-list", "/list"], Some("/list"))] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(owner_list_path(&args), expected.map(PathBuf::from));
        }
    }

    #[cfg(unix)]
    #[test]
    fn owner_list_is_reread_with_launch_fallback_and_list_precedence() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let write_private = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        let profile = |name: &str, instance: &str, config: &str| {
            let path = dir.path().join(name);
            write_private(&path, &serde_json::json!({"owner": {
                "instance": instance, "ahap_env": {"AHAP_BEZBROWSER_CONFIG": config}
            }}).to_string());
            path
        };
        let launch = profile("launch.json", "chatgpt-maha-srv", "/launch.json");
        let replacement = profile("replacement.json", "chatgpt-maha-srv", "/replacement.json");
        let added = profile("added.json", "chatgpt-pro100-srv", "/added.json");
        let list = dir.path().join("list.json");
        let args = vec!["herder-http".into(), PROFILE_FLAG.into(),
            launch.to_str().unwrap().into(), "--owner-profile-list".into(),
            list.to_str().unwrap().into()];
        let read = || sources_from_args(&args);
        let write_list = |paths: &[&Path]| {
            write_private(&list, &serde_json::json!({"version": 1, "profiles": paths}).to_string());
        };
        write_list(&[]);
        assert_eq!(config_path("maha", &read()), Ok(PathBuf::from("/launch.json")));
        let open_dir = dir.path().join("open");
        std::fs::create_dir(&open_dir).unwrap();
        std::fs::set_permissions(&open_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let exposed = profile("open/exposed.json", "chatgpt-maha-srv", "/exposed.json");
        write_list(&[&exposed]);
        assert_eq!(config_path("maha", &read()), Ok(PathBuf::from("/launch.json")),
            "a listed profile that others can replace is not used");
        write_list(&[&replacement, &added]);
        let sources = read();
        assert_eq!(config_path("pro100", &sources), Ok(PathBuf::from("/added.json")), "new account must appear on next read");
        assert_eq!(config_path("maha", &sources), Ok(PathBuf::from("/replacement.json")));
        assert_eq!(sources.iter().filter(|s| s.instance == "chatgpt-maha-srv").count(), 1);
        std::fs::remove_file(&list).unwrap();
        assert_eq!(config_path("maha", &read()), Ok(PathBuf::from("/launch.json")));
        std::fs::create_dir(&list).unwrap();
        assert_eq!(config_path("maha", &read()), Ok(PathBuf::from("/launch.json")));
    }

    #[cfg(unix)]
    #[test]
    fn running_owner_and_autopilot_keep_the_same_browser_binding_until_restart() {
        use std::{io::Write, os::unix::fs::PermissionsExt, process::{Command, Stdio}};
        let dir = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let profile = dir.path().join("owner.json");
        let write = |config: &str, home: &str| {
            std::fs::write(&profile, serde_json::json!({"owner": {
                "instance": "chatgpt-probe-srv", "code_home": home, "ahap_env": {(CONFIG_KEY): config}
            }}).to_string()).unwrap();
            std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        let args = vec!["herder-http".into(), PROFILE_FLAG.into(), profile.to_str().unwrap().into()];
        write("/fixture/old.json", "/fixture/old-home");
        let before = sources_from_args(&args);
        let startup = &before[0];
        publish_running_source(InstanceSource::launched(&startup.instance, &startup.ahap_env, startup.home.as_ref().unwrap()));
        // A fake seat reports the values it acquired on launch, only after the profile is changed.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "read signal; printf '%s\n%s\n' \"$AHAP_BEZBROWSER_CONFIG\" \"$HOME\""])
            .env_clear().envs(&startup.ahap_env).env("HOME", startup.home.as_ref().unwrap())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        write("/fixture/new.json", "/fixture/new-home");
        child.stdin.take().unwrap().write_all(b"read\n").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let running = String::from_utf8(output.stdout).unwrap();
        assert_eq!(running, "/fixture/old.json\n/fixture/old-home\n");
        let current = sources_from_args(&args);
        let picked = config_path("probe", &current).unwrap();
        let home = current[0].home.as_ref().unwrap();
        assert_eq!(format!("{}\n{}\n", picked.display(), home.display()), running,
            "autopilot must not act with a different browser or home than the running owner");
        // Reconnect has now accepted the new profile; publish the settings the new seat uses.
        let reconnected = read_instance_sources(&[profile]).remove(0);
        publish_running_source(InstanceSource::launched(&reconnected.instance, &reconnected.ahap_env, reconnected.home.as_ref().unwrap()));
        let current = sources_from_args(&args);
        assert_eq!(config_path("probe", &current).unwrap(), PathBuf::from("/fixture/new.json"));
        assert_eq!(current[0].home, Some(PathBuf::from("/fixture/new-home")));
    }

    #[test]
    fn running_source_overlay_keeps_only_configured_instances_and_launched_settings() {
        let old = source("chatgpt-a-srv", &[(CONFIG_KEY, "/old.json"), ("PRIVATE", "synthetic"), ("AHAP_BROWSER_ACCOUNT_SCOPE", "old-scope"), ("AGENT_HERDER_BROWSER_DRAFT_ROOT", "/old-drafts")]);
        let running = InstanceSource::launched(&old.instance, &old.ahap_env, Path::new("/old-home"));
        assert_eq!(running.ahap_env.len(), 3);
        let desired = source("chatgpt-a-srv", &[(CONFIG_KEY, "/new.json")]);
        let fallback = source("chatgpt-b-srv", &[(CONFIG_KEY, "/b.json")]);
        let map = BTreeMap::from([(running.instance.clone(), running.clone())]);
        for (input, expected) in [(vec![], vec![]), (vec![desired.clone()], vec![running.clone()]),
            (vec![fallback.clone(), desired], vec![fallback, running])] {
            assert_eq!(running_sources(input, &map), expected);
        }
    }

    #[test]
    fn instance_source_table() {
        let with_env = r#"{"owner":{"kind":"chatgpt","instance":"chatgpt-maha-srv","ahap_env":{"AHAP_BEZBROWSER_CONFIG":"/c/maha.json","N":3}}}"#;
        let no_owner = r#"{"database":"/d/state.db"}"#;
        let not_json = "not json";
        let got = instance_source(with_env).expect("owner with instance is a source");
        assert_eq!(got.instance, "chatgpt-maha-srv");
        assert_eq!(got.ahap_env.get(CONFIG_KEY).map(String::as_str), Some("/c/maha.json"));
        assert!(!got.ahap_env.contains_key("N"), "non-string env values are dropped");
        let with_home = r#"{"owner":{"kind":"chatgpt","instance":"chatgpt-maha-srv","code_home":"/h/maha","ahap_env":{}}}"#;
        assert_eq!(instance_source(with_home).and_then(|source| source.home), Some(PathBuf::from("/h/maha")));
        let relative_home = r#"{"owner":{"kind":"chatgpt","instance":"chatgpt-maha-srv","code_home":"maha"}}"#;
        assert_eq!(instance_source(relative_home).and_then(|source| source.home), None);
        assert_eq!(instance_source(no_owner), None);
        assert_eq!(instance_source(not_json), None);
    }
}
