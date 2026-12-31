//! Pure configuration for the external ZCode AHAP binary. The edge reads the
//! process environment once and passes the pairs here; nothing in this module
//! touches the filesystem, the clock or the process environment.
use super::ahap_projection::Observer;
use super::connection::{ZcodeConnectionError, ZcodeInstance};
use crate::domain::address::{InstanceRef, NodeRef};
use crate::version::ahap_protocol_compatible;
use std::path::{Path, PathBuf};

/// Stable instance id for the single official ZCode profile on this host.
pub const INSTANCE_ID: &str = "zcode-official";
/// Same default as the TypeScript runner (`AGENT_HERDER_ACTIVE_WINDOW_MS`, 5 min).
pub const DEFAULT_ACTIVE_WINDOW_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub host: String,
    pub server_root: PathBuf,
    pub cwd: PathBuf,
    pub create_model: Option<String>,
    pub tasks_index_db: PathBuf,
    pub native_db: PathBuf,
    pub window_ms: i64,
    /// Absolute lease directory for the Writer. Absent: the process serves reads only.
    pub state_dir: Option<PathBuf>,
    /// Journal generation this process was started for. Absent: reads only.
    pub generation: Option<u64>,
    /// Human-stop store read on every send check (`AGENT_HERDER_HUMAN_STOP_STORE`).
    pub human_stop_store: PathBuf,
}

/// A refusal with a message the operator can act on. Printed by the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub &'static str);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ConfigError {}

type Pairs = [(String, String)];

fn raw<'a>(vars: &'a Pairs, key: &str) -> Option<&'a str> {
    vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn trimmed<'a>(vars: &'a Pairs, key: &str) -> Option<&'a str> {
    raw(vars, key).map(str::trim).filter(|v| !v.is_empty())
}

fn absolute(
    vars: &Pairs,
    key: &str,
    message: &'static str,
) -> Result<Option<PathBuf>, ConfigError> {
    match trimmed(vars, key) {
        None => Ok(None),
        Some(value) if Path::new(value).is_absolute() => Ok(Some(PathBuf::from(value))),
        Some(_) => Err(ConfigError(message)),
    }
}

/// Positive window in ms; anything else falls back to the default (fail open).
fn window(vars: &Pairs) -> i64 {
    trimmed(vars, "AGENT_HERDER_ACTIVE_WINDOW_MS")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_ACTIVE_WINDOW_MS)
}

/// Decide the adapter configuration from the environment pairs.
///
/// Mirrors `makeConfiguredAdapter` in `src/ahap-zcode-runner.ts`, except that
/// the custom-stdio transport is refused: its Rust port does not exist, and
/// an unset transport is refused instead of falling into that branch.
pub fn parse(vars: &Pairs) -> Result<Config, ConfigError> {
    if !ahap_protocol_compatible(raw(vars, "AHAP_VERSION").unwrap_or(""))
        || raw(vars, "AHAP_HARNESS") != Some("zcode")
    {
        return Err(ConfigError(
            "AHAP_VERSION must use compatible major 0 and AHAP_HARNESS=zcode is required",
        ));
    }
    match trimmed(vars, "AHAP_ZCODE_TRANSPORT") {
        None => {
            return Err(ConfigError(
                "AHAP_ZCODE_TRANSPORT is required; set it to official-server",
            ));
        }
        Some("official-server") => {}
        Some("custom-stdio") => {
            return Err(ConfigError(
                "AHAP_ZCODE_TRANSPORT=custom-stdio is not ported to Rust; use official-server",
            ));
        }
        Some(_) => return Err(ConfigError("AHAP_ZCODE_TRANSPORT must be official-server")),
    }
    let overrides = [
        "AHAP_ZCODE_SERVER_NODE",
        "AHAP_ZCODE_SERVER_ENTRY",
        "ZCODE_SERVER_NODE",
    ];
    if overrides.iter().any(|k| trimmed(vars, k).is_some()) {
        return Err(ConfigError(
            "official-server forbids custom command overrides",
        ));
    }
    let home = absolute(vars, "HOME", "HOME must be an absolute path")?
        .ok_or(ConfigError("HOME must be an absolute path"))?;
    let cwd = absolute(
        vars,
        "AHAP_ZCODE_CWD",
        "AHAP_ZCODE_CWD must be an absolute path",
    )?
    .ok_or(ConfigError("AHAP_ZCODE_CWD must be an absolute path"))?;
    let tasks_index_db = absolute(
        vars,
        "ZCODE_TASKS_INDEX_DB",
        "ZCODE_TASKS_INDEX_DB must be an absolute path",
    )?
    .unwrap_or_else(|| home.join(".zcode/v2/tasks-index.sqlite"));
    let native_db = absolute(
        vars,
        "ZCODE_DB_PATH",
        "ZCODE_DB_PATH must be an absolute path",
    )?
    .unwrap_or_else(|| home.join(".zcode/cli/db/db.sqlite"));
    Ok(Config {
        host: trimmed(vars, "AHAP_HOST_ID").unwrap_or("local").to_owned(),
        server_root: home.join(".zcode/server"),
        cwd,
        create_model: trimmed(vars, "AHAP_ZCODE_CREATE_MODEL").map(str::to_owned),
        tasks_index_db,
        native_db,
        window_ms: window(vars),
        state_dir: trimmed(vars, "AHAP_ZCODE_STATE_DIR")
            .filter(|dir| Path::new(dir).is_absolute())
            .map(PathBuf::from),
        generation: trimmed(vars, "AHAP_ZCODE_LEASE_GENERATION")
            .and_then(|v| v.parse::<u64>().ok()),
        human_stop_store: absolute(
            vars,
            "AGENT_HERDER_HUMAN_STOP_STORE",
            "AGENT_HERDER_HUMAN_STOP_STORE must be an absolute path",
        )?
        .unwrap_or_else(|| home.join(".local/state/agent-herder/human-stops.json")),
    })
}

/// The observer for a parsed config. The cold queue stays unwired: it may be
/// advertised only by the process that also serves queue send (a later PR).
pub fn observer(config: &Config) -> Result<Observer, ConfigError> {
    let reference = InstanceRef {
        node: NodeRef(config.host.clone()),
        instance_id: INSTANCE_ID.to_owned(),
    };
    let instance = ZcodeInstance::new(reference, config.server_root.clone())
        .map_err(|_: ZcodeConnectionError| ConfigError("ZCode instance is invalid"))?;
    Ok(Observer {
        instance,
        tasks: config.tasks_index_db.clone(),
        native: config.native_db.clone(),
        window_ms: config.window_ms,
        cold_queue: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(extra: &[(&str, &str)], drop: &[&str]) -> Vec<(String, String)> {
        let base = [
            ("AHAP_VERSION", "0.1"),
            ("AHAP_HARNESS", "zcode"),
            ("AHAP_ZCODE_TRANSPORT", "official-server"),
            ("AHAP_ZCODE_CWD", "/work/repo"),
            ("HOME", "/home/zc"),
        ];
        base.into_iter()
            .filter(|(k, _)| !drop.contains(k))
            .chain(extra.iter().copied())
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    #[test]
    fn accepts_a_new_minor_adapter_version_with_the_same_major() {
        let config = parse(&pairs(&[("AHAP_VERSION", "0.2")], &["AHAP_VERSION"]));
        assert!(config.is_ok(), "a compatible minor AHAP version must work: {config:?}");
    }

    #[test]
    fn valid_env_gets_documented_defaults() {
        let config = parse(&pairs(&[], &[])).unwrap();
        assert_eq!(config.host, "local");
        assert_eq!(config.server_root, PathBuf::from("/home/zc/.zcode/server"));
        assert_eq!(config.cwd, PathBuf::from("/work/repo"));
        assert_eq!(config.create_model, None);
        assert_eq!(
            config.tasks_index_db,
            PathBuf::from("/home/zc/.zcode/v2/tasks-index.sqlite")
        );
        assert_eq!(
            config.native_db,
            PathBuf::from("/home/zc/.zcode/cli/db/db.sqlite")
        );
        assert_eq!(config.window_ms, DEFAULT_ACTIVE_WINDOW_MS);
        assert_eq!(
            config.human_stop_store,
            PathBuf::from("/home/zc/.local/state/agent-herder/human-stops.json")
        );
    }

    #[test]
    fn human_stop_store_follows_the_ts_override_and_needs_an_absolute_path() {
        let config = parse(&pairs(
            &[("AGENT_HERDER_HUMAN_STOP_STORE", " /var/lib/herder/stops.json ")],
            &[],
        ))
        .unwrap();
        assert_eq!(
            config.human_stop_store,
            PathBuf::from("/var/lib/herder/stops.json")
        );
        assert!(
            parse(&pairs(&[("AGENT_HERDER_HUMAN_STOP_STORE", "stops.json")], &[])).is_err()
        );
    }

    #[test]
    fn writer_state_is_optional_and_only_absolute_state_dir_counts() {
        let config = parse(&pairs(&[], &[])).unwrap();
        assert_eq!(config.state_dir, None);
        assert_eq!(config.generation, None);
        let config = parse(&pairs(
            &[
                ("AHAP_ZCODE_STATE_DIR", "/var/lib/herder/leases"),
                ("AHAP_ZCODE_LEASE_GENERATION", " 7 "),
            ],
            &[],
        ))
        .unwrap();
        assert_eq!(
            config.state_dir,
            Some(PathBuf::from("/var/lib/herder/leases"))
        );
        assert_eq!(config.generation, Some(7));
        let config = parse(&pairs(
            &[
                ("AHAP_ZCODE_STATE_DIR", "relative/leases"),
                ("AHAP_ZCODE_LEASE_GENERATION", "seven"),
            ],
            &[],
        ))
        .unwrap();
        assert_eq!(config.state_dir, None);
        assert_eq!(config.generation, None);
    }

    #[test]
    fn refusals_name_the_failing_contract() {
        let cases: &[(&str, Vec<(String, String)>)] = &[
            (
                "AHAP_VERSION",
                pairs(&[("AHAP_VERSION", "0.2")], &["AHAP_VERSION"]),
            ),
            (
                "AHAP_HARNESS",
                pairs(&[("AHAP_HARNESS", "hermes")], &["AHAP_HARNESS"]),
            ),
            ("transport unset", pairs(&[], &["AHAP_ZCODE_TRANSPORT"])),
            (
                "transport blank",
                pairs(&[("AHAP_ZCODE_TRANSPORT", "  ")], &["AHAP_ZCODE_TRANSPORT"]),
            ),
            (
                "custom-stdio",
                pairs(
                    &[("AHAP_ZCODE_TRANSPORT", "custom-stdio")],
                    &["AHAP_ZCODE_TRANSPORT"],
                ),
            ),
            (
                "unknown transport",
                pairs(
                    &[("AHAP_ZCODE_TRANSPORT", "websocket")],
                    &["AHAP_ZCODE_TRANSPORT"],
                ),
            ),
            (
                "server node",
                pairs(&[("AHAP_ZCODE_SERVER_NODE", "/usr/bin/node")], &[]),
            ),
            (
                "server entry",
                pairs(&[("AHAP_ZCODE_SERVER_ENTRY", "/x/entry.cjs")], &[]),
            ),
            (
                "legacy node",
                pairs(&[("ZCODE_SERVER_NODE", "/usr/bin/node")], &[]),
            ),
            (
                "relative HOME",
                pairs(&[], &[])
                    .into_iter()
                    .map(|(k, v)| {
                        if k == "HOME" {
                            (k, "home/zc".into())
                        } else {
                            (k, v)
                        }
                    })
                    .collect(),
            ),
            ("missing HOME", pairs(&[], &["HOME"])),
            (
                "relative cwd",
                pairs(&[("AHAP_ZCODE_CWD", "repo")], &["AHAP_ZCODE_CWD"]),
            ),
            ("missing cwd", pairs(&[], &["AHAP_ZCODE_CWD"])),
            (
                "relative tasks db",
                pairs(&[("ZCODE_TASKS_INDEX_DB", "tasks.sqlite")], &[]),
            ),
            (
                "relative native db",
                pairs(&[("ZCODE_DB_PATH", "db.sqlite")], &[]),
            ),
        ];
        for (name, env) in cases {
            assert!(parse(env).is_err(), "{name} must be refused");
        }
    }

    #[test]
    fn refusal_messages_are_actionable() {
        let unset = parse(&pairs(&[], &["AHAP_ZCODE_TRANSPORT"])).unwrap_err();
        assert!(unset.0.contains("AHAP_ZCODE_TRANSPORT is required"));
        let custom = parse(&pairs(
            &[("AHAP_ZCODE_TRANSPORT", "custom-stdio")],
            &["AHAP_ZCODE_TRANSPORT"],
        ))
        .unwrap_err();
        assert!(custom.0.contains("not ported"));
    }

    #[test]
    fn overrides_are_used_and_blank_model_is_none() {
        let env = pairs(
            &[
                ("ZCODE_TASKS_INDEX_DB", " /data/tasks.sqlite "),
                ("ZCODE_DB_PATH", "/data/db.sqlite"),
                ("AHAP_ZCODE_CREATE_MODEL", "  glm-5  "),
                ("AHAP_HOST_ID", "host-a"),
            ],
            &[],
        );
        let config = parse(&env).unwrap();
        assert_eq!(config.tasks_index_db, PathBuf::from("/data/tasks.sqlite"));
        assert_eq!(config.native_db, PathBuf::from("/data/db.sqlite"));
        assert_eq!(config.create_model.as_deref(), Some("glm-5"));
        assert_eq!(config.host, "host-a");
        let blank = parse(&pairs(&[("AHAP_ZCODE_CREATE_MODEL", "   ")], &[])).unwrap();
        assert_eq!(blank.create_model, None);
    }

    #[test]
    fn window_falls_back_to_default_when_unusable() {
        let cases = [
            (None, DEFAULT_ACTIVE_WINDOW_MS),
            (Some("120000"), 120_000),
            (Some(" 1 "), 1),
            (Some("0"), DEFAULT_ACTIVE_WINDOW_MS),
            (Some("-5"), DEFAULT_ACTIVE_WINDOW_MS),
            (Some("soon"), DEFAULT_ACTIVE_WINDOW_MS),
            (Some(""), DEFAULT_ACTIVE_WINDOW_MS),
        ];
        for (value, expected) in cases {
            let extra: Vec<(&str, &str)> = value
                .map(|v| ("AGENT_HERDER_ACTIVE_WINDOW_MS", v))
                .into_iter()
                .collect();
            assert_eq!(
                parse(&pairs(&extra, &[])).unwrap().window_ms,
                expected,
                "{value:?}"
            );
        }
    }

    #[test]
    fn observer_keeps_cold_queue_unwired_and_names_the_instance() {
        let config = parse(&pairs(&[("AHAP_HOST_ID", "host-a")], &[])).unwrap();
        let observer = observer(&config).unwrap();
        assert!(observer.cold_queue.is_none());
        assert_eq!(observer.instance.reference.node.0, "host-a");
        assert_eq!(observer.instance.reference.instance_id, INSTANCE_ID);
        assert_eq!(
            observer.instance.server_root,
            PathBuf::from("/home/zc/.zcode/server")
        );
        assert_eq!(observer.window_ms, DEFAULT_ACTIVE_WINDOW_MS);
    }
}
