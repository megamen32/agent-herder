//! Trusted local adapter bindings, available before initialize and for offline readers.
pub const THREAD_OWNER: &str = "codex";
pub const BUILTIN_PROVIDERS: &[&str] = &["openai", THREAD_OWNER];
pub const HTTP_OWNER: &str = "opencode";
const ENROLL_OWNER: &str = "chatgpt";
pub const THREAD_LINK: &str = "codex://";
pub const WEB_HOST: &str = "claude-web";

/// Shipped operator settings profiles, used when no owner profiles have been saved.
pub fn operator_default_profiles() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "profile/codex",
            "humanName": "Профиль Codex",
            "action": "Среда codex с моделью по умолчанию.",
            "scope": {"kind": "mesh"},
            "harness": THREAD_OWNER,
            "model": "gpt-5.6-sol"
        },
        {
            "id": "profile/opencode",
            "humanName": "Профиль OpenCode",
            "action": "Среда opencode через нативный маршрут OCX.",
            "scope": {"kind": "mesh"},
            "harness": HTTP_OWNER,
            "model": "opencodex/gpt-6-luna"
        }
    ])
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reader {
    #[default]
    None,
    Archive,
    Yaml,
    Store,
    Mcp,
    Acp,
    External,
}

/// Names a Rust runner needs to write under the owner's lease. The owner claims the
/// generation and passes it in these variables; the runner takes no part in the claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseWriter {
    /// Journal instance: the owner and the runner key the lease by (host, this id).
    pub journal_instance: &'static str,
    pub host_env: &'static str,
    pub state_dir_env: &'static str,
    pub generation_env: &'static str,
    /// Writer methods the runner must advertise before its journal opens for sends.
    pub methods: &'static [&'static str],
}

/// Which unattended read, if any, can refresh an archive without using a browser tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveRead {
    #[default]
    History,
    CapturedTurn,
    IndexedOnly,
}

#[derive(Default)]
pub struct AdapterProfile {
    pub session_keys: bool,
    pub extra_registration: bool,
    pub registration: bool,
    pub browser_backend: bool,
    pub delivery_audit: bool,
    pub tool_loop: bool,
    pub browser: bool,
    pub enroll: bool,
    pub callback_inputs: bool,
    pub observe_messages: bool,
    pub archive_read: ArchiveRead,
    /// Native message limit counts the visible normalized tail, not raw rows.
    pub native_message_tail: bool,
    pub cached_status: bool,
    pub rollout: bool,
    /// Global search covers the messages that herder has read from this harness.
    pub indexed_search: bool,
    /// A search may read transcripts to refresh the index: local and cheap, so
    /// never a web page of an account.
    pub search_refresh: bool,
    pub jobs: bool,
    pub native_queue: bool,
    pub task_index: bool,
    pub web_inventory: bool,
    /// `listSessions` names every session of the connected accounts, so the
    /// owner registers what it does not know yet without being asked.
    pub self_registering: bool,
    /// The shipped Rust runner serves this harness without a separate script.
    pub native_runner: bool,
    /// Absolute paths its runner needs; it takes no other variable.
    pub runner_paths: &'static [&'static str],
    /// The Rust runner writes under a lease that the owner claims at start.
    pub lease_writer: Option<LeaseWriter>,
    pub thread_binding: bool,
    pub http_binding: bool,
    /// `createSession` takes the model the caller asks for, one of `listModels`.
    pub model_at_create: bool,
    pub reference: bool,
    pub reader: Reader,
    pub label: Option<&'static str>,
    pub sqlite: Option<(&'static str, &'static str)>,
}

pub fn profile(name: &str) -> AdapterProfile {
    use AdapterProfile as P;
    match name {
        THREAD_OWNER => P {
            session_keys: true,
            registration: true,
            thread_binding: true,
            rollout: true,
            indexed_search: true,
            search_refresh: true,
            reference: true,
            label: Some("Codex"),
            ..P::default()
        },
        HTTP_OWNER => P {
            session_keys: true,
            registration: true,
            delivery_audit: true,
            http_binding: true,
            indexed_search: true,
            search_refresh: true,
            reference: true,
            label: Some("OpenCode"),
            sqlite: Some(("OPENCODE_DB_PATH", ".local/share/opencode/opencode.db")),
            ..P::default()
        },
        "zcode" => P {
            session_keys: true,
            registration: true,
            jobs: true,
            native_queue: true,
            model_at_create: true,
            lease_writer: Some(LeaseWriter {
                journal_instance: crate::adapters::zcode::ahap_config::INSTANCE_ID,
                host_env: "AHAP_HOST_ID",
                state_dir_env: "AHAP_ZCODE_STATE_DIR",
                generation_env: "AHAP_ZCODE_LEASE_GENERATION",
                methods: crate::adapters::zcode::write_serve::METHODS,
            }),
            task_index: true,
            indexed_search: true,
            search_refresh: true,
            reference: true,
            sqlite: Some(("ZCODE_DB_PATH", ".zcode/cli/db/db.sqlite")),
            ..P::default()
        },
        "claude" => P {
            session_keys: true,
            registration: true,
            web_inventory: true,
            indexed_search: true,
            self_registering: true,
            native_runner: true,
            model_at_create: true,
            reference: true,
            ..P::default()
        },
        name if TOOL_OWNERS.contains(&name) => P {
            tool_loop: true,
            registration: true,
            browser: true,
            archive_read: ArchiveRead::IndexedOnly,
            ..P::default()
        },
        ENROLL_OWNER | "zai" => P {
            session_keys: true,
            registration: true,
            browser_backend: true,
            browser: true,
            enroll: name == ENROLL_OWNER,
            callback_inputs: name == ENROLL_OWNER,
            observe_messages: name == ENROLL_OWNER,
            archive_read: if name == ENROLL_OWNER {
                ArchiveRead::CapturedTurn
            } else {
                ArchiveRead::IndexedOnly
            },
            native_message_tail: name == ENROLL_OWNER,
            cached_status: name == ENROLL_OWNER,
            indexed_search: name == ENROLL_OWNER,
            self_registering: name == ENROLL_OWNER,
            reference: true,
            ..P::default()
        },
        "browser-chat" => P {
            reference: true,
            archive_read: ArchiveRead::IndexedOnly,
            ..P::default()
        },
        "qoder" => P {
            session_keys: true,
            extra_registration: true,
            reader: Reader::Archive,
            reference: true,
            ..P::default()
        },
        "fast-agent" => P {
            session_keys: true,
            registration: true,
            self_registering: true,
            native_runner: true,
            runner_paths: &["FAST_AGENT_HOME", "FAST_AGENT_BIN"],
            model_at_create: true,
            reference: true,
            ..P::default()
        },
        "fast-agent-archive" => P {
            session_keys: true,
            extra_registration: true,
            reader: Reader::Yaml,
            reference: true,
            ..P::default()
        },
        "minimax" | "minimax-code" => P {
            extra_registration: true,
            reader: Reader::Store,
            reference: name == "minimax-code",
            ..P::default()
        },
        "hermes" => P {
            session_keys: true,
            extra_registration: true,
            reader: Reader::Mcp,
            reference: true,
            ..P::default()
        },
        "acp" => P {
            extra_registration: true,
            reader: Reader::Acp,
            ..P::default()
        },
        "external" | "external-ahap" => P {
            extra_registration: true,
            reader: Reader::External,
            ..P::default()
        },
        _ => P::default(),
    }
}

pub(crate) const TOOL_OWNERS: &[&str] = &["deepseek"];

pub(crate) fn tool_instance(instance: &str) -> bool {
    let id = instance.to_ascii_lowercase();
    TOOL_OWNERS.iter().any(|name| id.contains(name))
}

#[test]
fn offline_capabilities() {
    for (name, keys, extra, registration, backend, audit, tools) in [
        ("unknown", false, false, false, false, false, false),
        ("opencode", true, false, true, false, true, false),
        ("chatgpt", true, false, true, true, false, false),
        ("hermes", true, true, false, false, false, false),
        ("minimax-code", false, true, false, false, false, false),
        ("deepseek", false, false, true, false, false, true),
    ] {
        let p = profile(name);
        assert_eq!(
            (
                p.session_keys,
                p.extra_registration,
                p.registration,
                p.browser_backend,
                p.delivery_audit,
                p.tool_loop
            ),
            (keys, extra, registration, backend, audit, tools)
        );
        assert_eq!(tool_instance(&format!("local-{name}")), tools);
    }
}

use crate::domain::adapter::SendMode;

pub fn delivery_modes(http_binding: bool, caps: &serde_json::Value) -> (SendMode, SendMode) {
    use SendMode::{Queue, Start};
    if !http_binding {
        (Queue, Queue)
    } else if caps["nativeProtocol"] != "v2" {
        (Start, Start)
    } else if caps["nativeStartAdmission"] == "steer-before-turn-v1" {
        (Queue, Start)
    } else {
        (Queue, Queue)
    }
}

#[test]
fn admission_is_negotiated_for_the_bound_transport() {
    use crate::domain::adapter::SendMode::{Queue, Start};
    use serde_json::json;
    let v2 = json!({"nativeProtocol":"v2","nativeStartAdmission":"steer-before-turn-v1"});
    for (bound, caps, expected) in [
        (false, json!({}), (Queue, Queue)),
        (false, v2.clone(), (Queue, Queue)),
        (true, json!({}), (Start, Start)),
        (true, json!({"nativeProtocol":"v2"}), (Queue, Queue)),
        (true, v2, (Queue, Start)),
    ] {
        assert_eq!(delivery_modes(bound, &caps), expected);
    }
}

#[test]
fn offline_sources_and_reader_aliases() {
    for (name, reader) in [
        ("qoder", Reader::Archive),
        ("fast-agent-archive", Reader::Yaml),
        ("minimax", Reader::Store),
        ("minimax-code", Reader::Store),
        ("hermes", Reader::Mcp),
        ("acp", Reader::Acp),
        ("external", Reader::External),
        ("external-ahap", Reader::External),
        ("unknown", Reader::None),
    ] {
        let p = profile(name);
        assert_eq!(p.reader, reader);
        assert!(!p.indexed_search && !p.rollout && p.sqlite.is_none());
    }
    for (name, indexed, refresh) in [
        ("codex", true, true),
        ("opencode", true, true),
        ("zcode", true, true),
        ("chatgpt", true, false),
        ("claude", true, false),
        ("zai", false, false),
    ] {
        let p = profile(name);
        assert_eq!((p.indexed_search, p.search_refresh), (indexed, refresh), "{name}");
    }
    assert!(profile("codex").rollout);
    assert!(profile("claude").web_inventory);
    assert!(profile("claude").self_registering);
    assert!(profile("chatgpt").self_registering);
    assert!(!profile("zai").self_registering);
    assert!(profile("claude").native_runner);
    assert!(!profile("chatgpt").native_runner);
    for (name, env) in [("opencode", "OPENCODE_DB_PATH"), ("zcode", "ZCODE_DB_PATH")] {
        assert_eq!(profile(name).sqlite.unwrap().0, env);
        assert!(profile(name).indexed_search);
    }
}

#[test]
fn adapter_contracts() {
    for (name, browser, enroll, jobs, reference) in [
        ("unknown", false, false, false, false),
        ("chatgpt", true, true, false, true),
        ("deepseek", true, false, false, false),
        ("zai", true, false, false, true),
        ("zcode", false, false, true, true),
        ("opencode", false, false, false, true),
        ("codex", false, false, false, true),
    ] {
        let p = profile(name);
        assert_eq!(
            (p.browser, p.enroll, p.jobs, p.reference),
            (browser, enroll, jobs, reference)
        );
    }
}

#[test]
fn only_the_zcode_runner_declares_a_writer_lease() {
    assert_eq!(profile("zcode").lease_writer.map(|w| w.journal_instance), Some(crate::adapters::zcode::ahap_config::INSTANCE_ID));
    for name in ["codex", "opencode", "claude", "chatgpt", "unknown"] {
        assert_eq!(profile(name).lease_writer, None, "{name}");
    }
}
