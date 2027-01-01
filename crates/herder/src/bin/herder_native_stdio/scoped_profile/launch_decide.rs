//! Pure admission and binding decisions for scoped-profile launch.
//! Environment, filesystem and SQLite reads remain in launch.rs.
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LaunchMode {
    Reader,
    ThreadNative,
    BrowserNative,
    HttpNative,
    LeaseNative,
    NativeRunner,
    Scripted,
    Reject,
}

/// Whether a bare local profile can start its adapter without any provider setup.
pub(super) fn local_adapter(
    mode: LaunchMode,
    placeholder: bool,
    executable_present: bool,
    executable_trusted: bool,
    no_runner_paths: bool,
) -> super::AdapterStartup {
    use super::AdapterStartup;
    if placeholder || !executable_present {
        AdapterStartup::NotInstalled
    } else if executable_trusted
        && (matches!(mode, LaunchMode::ThreadNative | LaunchMode::Reader)
            || mode == LaunchMode::NativeRunner && no_runner_paths)
    {
        AdapterStartup::Ready
    } else {
        AdapterStartup::NeedsConfiguration
    }
}

#[test]
fn a_bare_local_profile_never_launches_an_absent_or_untrusted_adapter() {
    use super::AdapterStartup::*;
    use LaunchMode::*;
    for (mode, placeholder, present, trusted, no_paths, expected) in [
        (Reject, true, true, false, true, NotInstalled),
        (ThreadNative, false, false, false, true, NotInstalled),
        (ThreadNative, false, true, false, true, NeedsConfiguration),
        (ThreadNative, false, true, true, true, Ready),
        (Reader, false, true, true, true, Ready),
        (NativeRunner, false, true, true, true, Ready),
        (NativeRunner, false, true, true, false, NeedsConfiguration),
        (BrowserNative, false, true, true, true, NeedsConfiguration),
        (LeaseNative, false, true, true, true, NeedsConfiguration),
        (Scripted, false, true, true, true, NeedsConfiguration),
    ] {
        assert_eq!(local_adapter(mode, placeholder, present, trusted, no_paths), expected);
    }
}

pub(super) fn callback_prefix_valid(prefix: Option<&str>) -> bool {
    prefix.is_none_or(|value| value.chars().count() <= 64 && !value.chars().any(char::is_control))
}

pub(super) fn owner_identity_valid(
    backend_matches: bool,
    principal: &str,
    node: &str,
    instance: &str,
    executable_absolute: bool,
    code_home_absolute: bool,
    cwd_absolute: bool,
) -> bool {
    backend_matches
        && [&principal, &node, &instance].iter().all(|value| {
            !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
        })
        && executable_absolute
        && code_home_absolute
        && cwd_absolute
}

pub(super) fn launch_mode(
    reader: super::Reader,
    thread_binding: bool,
    browser: bool,
    http_binding: bool,
    lease_writer: bool,
    native_runner: bool,
    native_queue: bool,
    web_inventory: bool,
    has_script: bool,
    has_base_url: bool,
    env_empty: bool,
) -> LaunchMode {
    use super::Reader;
    if reader != Reader::None {
        LaunchMode::Reader
    } else if thread_binding && !has_script && !has_base_url && env_empty {
        LaunchMode::ThreadNative
    } else if browser && !has_script {
        LaunchMode::BrowserNative
    } else if http_binding && !has_script && has_base_url {
        LaunchMode::HttpNative
    } else if lease_writer && !has_script && !has_base_url {
        LaunchMode::LeaseNative
    } else if native_runner && !has_script && !has_base_url {
        LaunchMode::NativeRunner
    } else if http_binding || thread_binding || native_queue || web_inventory || browser {
        LaunchMode::Scripted
    } else {
        LaunchMode::Reject
    }
}

pub(super) fn reader_profile_valid(
    reader: super::Reader,
    has_base_url: bool,
    has_script: bool,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    use super::Reader;
    !has_base_url
        && (reader == Reader::External || !has_script)
        && env.iter().all(|(key, value)| match (reader, key.as_str()) {
            (Reader::Yaml, "FAST_AGENT_HOME") => std::path::Path::new(value).is_absolute(),
            (Reader::External, "AHAP_HARNESS") => !value.is_empty(),
            _ => false,
        })
}

pub(super) fn script_path_valid(has_script: bool, is_absolute: bool) -> bool {
    has_script && is_absolute
}

pub(super) fn scripted_url_binding_valid(http_binding: bool, has_base_url: bool) -> bool {
    http_binding == has_base_url
}

pub(super) fn http_url_valid(url: &reqwest::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

pub(super) fn missing_runner_path<'a>(
    runner_paths: &'a [&'static str],
    env: &std::collections::BTreeMap<String, String>,
) -> Option<&'static str> {
    runner_paths.iter().copied().find(|key| {
        !env.get(*key)
            .is_some_and(|value| std::path::Path::new(value).is_absolute())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EnvIssue<'a> {
    WorkloadIsolation,
    Unsupported(&'a str),
}

pub(super) fn adapter_env_issue<'a>(
    kind: &str,
    env: &'a std::collections::BTreeMap<String, String>,
    allowed: impl Fn(&str, &str) -> bool,
) -> Option<EnvIssue<'a>> {
    env.iter().find_map(|(key, value)| {
        (!allowed(kind, key) || value.contains('\0') || value.len() > 8192)
            .then_some(EnvIssue::Unsupported(key))
    })
}

pub(super) fn scripted_env_issue<'a>(
    kind: &str,
    env: &'a std::collections::BTreeMap<String, String>,
    allowed: impl Fn(&str, &str) -> bool,
) -> Option<EnvIssue<'a>> {
    env.iter().find_map(|(key, value)| {
        if key == "AGENT_HERDER_WORKLOAD_ISOLATION" && value != "off" {
            Some(EnvIssue::WorkloadIsolation)
        } else if !allowed(kind, key) || value.contains('\0') || value.len() > 8192 {
            Some(EnvIssue::Unsupported(key))
        } else {
            None
        }
    })
}

pub(super) fn codex_autopilot_valid(
    present: bool,
    thread_binding: bool,
    profile_valid: bool,
    socket_present: bool,
) -> bool {
    !present || thread_binding && profile_valid && socket_present
}

pub(super) fn codex_recovery_valid(
    present: bool,
    thread_binding: bool,
    profile_valid: bool,
    script_present: bool,
    codex_bin_present: bool,
    service_runner: bool,
    native_binding_present: bool,
    socket_absolute: bool,
) -> bool {
    !present
        || thread_binding
            && profile_valid
            && (!script_present || codex_bin_present)
            && (!service_runner || native_binding_present && socket_absolute)
}

pub(super) fn opencode_recovery_valid(
    present: bool,
    http_binding: bool,
    script_present: bool,
    base_url_present: bool,
    profile_valid: bool,
) -> bool {
    !present || http_binding && !script_present && base_url_present && profile_valid
}

pub(super) fn browser_recovery_valid(
    present: bool,
    browser: bool,
    script_present: bool,
    profile_valid: bool,
) -> bool {
    !present || browser && !script_present && profile_valid
}

pub(super) fn request_limit(raw: Option<&str>, default: usize, max: usize) -> usize {
    herder::mcp::limits::resolve_limit(raw, default, 1, max)
}

pub(super) fn should_read_codex_thread_id(stdio: bool, caller_session_present: bool) -> bool {
    stdio && !caller_session_present
}

pub(super) fn reader_requires_trusted_executable(reader: super::Reader) -> bool {
    matches!(
        reader,
        super::Reader::External | super::Reader::Acp | super::Reader::Mcp
    )
}

pub(super) fn codex_native_binding_configured(
    thread_binding: bool,
    has_script: bool,
    has_any_binding_variable: bool,
) -> bool {
    thread_binding && has_script && has_any_binding_variable
}

pub(super) fn existing_sessions_valid(
    enroll: bool,
    approvals: &[herder::application::scoped_stop::enroll::ExistingSessionApproval],
    browser_scope: Option<&str>,
    userio_scope: Option<&str>,
) -> bool {
    if approvals.is_empty() {
        return true;
    }
    if !enroll || approvals.len() > 256 {
        return false;
    }
    let Some(scope) = browser_scope.or(userio_scope) else {
        return false;
    };
    let mut keys = std::collections::BTreeSet::new();
    let mut natives = std::collections::BTreeSet::new();
    approvals.iter().all(|approval| {
        approval.valid()
            && approval.account_scope.as_str() == scope
            && keys.insert(&approval.request_key)
            && natives.insert(&approval.native_session_id)
    })
}

pub(super) fn codex_thread_id<'a>(
    stdio: bool,
    caller_session_present: bool,
    raw: Option<&'a str>,
) -> Option<&'a str> {
    if !stdio || caller_session_present {
        return None;
    }
    raw.filter(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    })
}

pub(super) fn profile_shape_valid(
    parent: &Path,
    database: &Path,
    gate: &Path,
    generation: &str,
) -> bool {
    database.parent() == Some(parent)
        && gate.parent() == Some(parent)
        && !generation.is_empty()
        && generation.len() <= 4096
        && !generation.chars().any(char::is_control)
}

pub(super) fn database_metadata_valid(
    canonical_parent: &Path,
    database_parent: &Path,
    is_file: bool,
    uid: u32,
    expected_uid: u32,
    nlink: u64,
    mode: u32,
) -> bool {
    database_parent == canonical_parent
        && is_file
        && uid == expected_uid
        && nlink == 1
        && mode & 0o077 == 0
}

pub(super) fn database_identity_valid(
    pinned_is_file: bool,
    named_is_file: bool,
    pinned_device: u64,
    pinned_inode: u64,
    named_device: u64,
    named_inode: u64,
    expected_device: u64,
    expected_inode: u64,
    named_nlink: u64,
    named_uid: u32,
    expected_uid: u32,
    named_mode: u32,
) -> bool {
    pinned_is_file
        && named_is_file
        && pinned_device == expected_device
        && pinned_inode == expected_inode
        && named_device == expected_device
        && named_inode == expected_inode
        && named_nlink == 1
        && named_uid == expected_uid
        && named_mode & 0o077 == 0
}

pub(super) fn opened_database_identity_matches(
    opened_device: u64,
    opened_inode: u64,
    expected_device: u64,
    expected_inode: u64,
) -> bool {
    opened_device == expected_device && opened_inode == expected_inode
}

pub(super) fn authority_row_matches(
    row: &(String, i64, i64, i64, i64),
    generation: &str,
    gate_device: i64,
    gate_inode: i64,
    database_device: i64,
    database_inode: i64,
) -> bool {
    row == &(
        generation.to_owned(),
        gate_device,
        gate_inode,
        database_device,
        database_inode,
    )
}

pub(super) fn migration_exemption_applies(
    browser: bool,
    thread_binding: bool,
    fresh_remote_codex_authority: bool,
    has_script: bool,
) -> bool {
    (browser && !has_script) || (thread_binding && fresh_remote_codex_authority && has_script)
}

pub(super) fn migration_scope_matches(
    scopes: &[[String; 3]],
    node: &str,
    instance: &str,
    generation: &str,
) -> bool {
    scopes
        .iter()
        .any(|[n, i, g]| n.as_str() == node && i.as_str() == instance && g.as_str() == generation)
}

#[cfg(test)]
#[path = "launch_decide_profile_tests.rs"]
mod profile_tests;
#[cfg(test)]
#[path = "launch_decide_tests.rs"]
mod tests;
