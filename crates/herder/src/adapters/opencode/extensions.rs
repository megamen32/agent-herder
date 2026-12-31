//! MCP servers and skills as this OpenCode instance sees them.
//!
//! `/api/mcp` knows the live status, `/api/config` knows which file declares a
//! server. The config carries headers, environment and command arguments: none of
//! them may leave this module, only the program name or the URL origin does.
use super::connection::{OpenCodeConnection, OpenCodeResponse};
use crate::{
    adapters::ahap_contract::Extension,
    domain::extensions::{ExtensionKind, ExtensionScope},
};
use reqwest::{Method, StatusCode, Url};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

mod skill_permissions;
use skill_permissions::SkillPermissions;

const TEXT_LIMIT: usize = 300;
/// A location that was just opened answers with incomplete lists first.
const SETTLE_READS: usize = 3;
const SETTLE_PAUSE: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionReadError {
    ProjectNotFound,
    Unavailable,
}

/// Where the listing is anchored: the directory OpenCode answered for and its user's home.
pub(super) struct Place<'a> {
    pub(super) directory: &'a str,
    pub(super) home: Option<&'a str>,
}

fn within(path: &str, base: &str) -> bool {
    path.strip_prefix(base.trim_end_matches('/'))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The directory a config file or skill belongs to: the parent of its dot-directory.
fn base(path: &str) -> &str {
    [".opencode", ".agents", ".claude"]
        .iter()
        .filter_map(|dir| {
            path.match_indices(dir)
                .filter(|(at, _)| {
                    path[..*at].ends_with('/')
                        && matches!(path[at + dir.len()..].chars().next(), None | Some('/'))
                })
                .map(|(at, _)| at)
                .last()
        })
        .max()
        .map(|at| &path[..at])
        .unwrap_or_else(|| path.rsplit_once('/').map_or("", |(dir, _)| dir))
        .trim_end_matches('/')
}

pub(super) fn scope(path: &str, place: &Place) -> ExtensionScope {
    let base = base(path);
    let personal = place.home.is_some_and(|home| {
        within(home, base) || within(base, &format!("{}/.config", home.trim_end_matches('/')))
    });
    if base.is_empty()
        || personal
        || !(within(place.directory, base) || within(base, place.directory))
    {
        ExtensionScope::Global
    } else {
        ExtensionScope::Project
    }
}

/// OpenCode always lists `<home>/.config/opencode` among its config directories.
fn home(config: &Value) -> Option<&str> {
    config.as_array()?.iter().find_map(|entry| {
        (entry["type"] == "directory")
            .then(|| entry["path"].as_str()?.strip_suffix("/.config/opencode"))
            .flatten()
    })
}

fn clipped(text: &str) -> String {
    text.chars().take(TEXT_LIMIT).collect()
}

/// OpenCode quotes the whole command line in a spawn error. Everything the config keeps
/// for this server is cut out; without a config there is nothing to compare with, so
/// the text stays inside.
fn public_error(text: &str, server: Option<&Value>) -> String {
    let Some(server) = server else {
        return "details are only in OpenCode: this server is not in its config".to_owned();
    };
    // Arguments may be written as `{env:NAME}` in the config, so cut by position first.
    let text = match server["command"][0]
        .as_str()
        .filter(|program| !program.is_empty())
    {
        Some(program) => match text.find(program) {
            Some(at) => format!("{} […]", &text[..at + program.len()]),
            None => text.to_owned(),
        },
        None => text.to_owned(),
    };
    let arguments = server["command"].as_array().into_iter().flatten().skip(1);
    let values = ["environment", "headers"]
        .into_iter()
        .flat_map(|key| server[key].as_object().into_iter().flatten())
        .map(|(_, value)| value);
    let mut private: Vec<&str> = arguments
        .chain(values)
        .filter_map(Value::as_str)
        .flat_map(str::split_whitespace)
        .filter(|word| word.len() > 2)
        .collect();
    private.sort_unstable_by_key(|word| std::cmp::Reverse(word.len()));
    let text = private
        .into_iter()
        .fold(text, |text, word| text.replace(word, "[…]"));
    without_url_details(&text)
}

/// Keeps the origin of every URL and drops its user, path and query.
fn without_url_details(text: &str) -> String {
    let words = text.split_whitespace().map(|word| {
        let Some(at) = word.find("://") else {
            return word.to_owned();
        };
        let start = word[..at]
            .rfind(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c))
            .map_or(0, |i| i + 1);
        match origin(&word[start..]) {
            Some(origin) => format!("{}{origin}", &word[..start]),
            None => "[url]".to_owned(),
        }
    });
    clipped(&words.collect::<Vec<_>>().join(" "))
}

fn origin(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

struct Declared<'a> {
    server: &'a Value,
    scope: ExtensionScope,
    source: Option<&'a str>,
}

/// Servers of one config document. OpenCode 1.x kept them directly under `mcp`.
pub(super) fn servers(document: &Value) -> impl Iterator<Item = (&String, &Value)> {
    let mcp = &document["info"]["mcp"];
    let direct = mcp
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, server)| matches!(server["type"].as_str(), Some("local" | "remote")));
    direct.chain(mcp["servers"].as_object().into_iter().flatten())
}

fn declared<'a>(config: &'a Value, place: &Place) -> BTreeMap<&'a str, Declared<'a>> {
    let mut found = BTreeMap::new();
    // Documents go from the lowest to the highest priority, so the last one wins.
    for document in config.as_array().into_iter().flatten() {
        if document["type"] != "document" {
            continue;
        }
        let source = document["path"].as_str();
        for (name, server) in servers(document) {
            found.insert(
                name.as_str(),
                Declared {
                    server,
                    scope: source.map_or(ExtensionScope::Global, |path| scope(path, place)),
                    source,
                },
            );
        }
    }
    found
}

fn disabled(server: &Value) -> bool {
    server["disabled"] == true || server["enabled"] == false
}

fn live(mcp: &Value) -> BTreeMap<&str, &Value> {
    mcp["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["name"].as_str()?, &row["status"])))
        .collect()
}

/// An enabled server that OpenCode has not listed or finished connecting yet.
fn unsettled(mcp: &Value, config: &Value, place: &Place) -> bool {
    let live = live(mcp);
    live.values().any(|status| status["status"] == "pending")
        || declared(config, place)
            .iter()
            .any(|(name, row)| !disabled(row.server) && !live.contains_key(name))
}

fn mcp_rows(mcp: &Value, config: &Value, place: &Place) -> Vec<Extension> {
    let live = live(mcp);
    let mut declared = declared(config, place);
    let mut names: Vec<&str> = declared.keys().chain(live.keys()).copied().collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let row = declared.remove(name);
            let status = live.get(name);
            let server = row.as_ref().map(|row| row.server);
            let remote = server.map(|server| server["type"] == "remote");
            Extension {
                kind: ExtensionKind::Mcp,
                name: name.to_owned(),
                scope: row
                    .as_ref()
                    .map_or(ExtensionScope::Runtime, |row| row.scope),
                status: status
                    .and_then(|status| status["status"].as_str())
                    .unwrap_or(if server.is_some_and(disabled) {
                        "disabled"
                    } else {
                        "not_loaded"
                    })
                    .to_owned(),
                error: status
                    .and_then(|status| status["error"].as_str())
                    .map(|text| public_error(text, server)),
                transport: remote.map(|remote| if remote { "http" } else { "stdio" }.to_owned()),
                target: server.and_then(|server| {
                    if remote == Some(true) {
                        origin(server["url"].as_str()?)
                    } else {
                        let program = server["command"][0].as_str()?;
                        program.rsplit('/').next().map(clipped)
                    }
                }),
                source: row.and_then(|row| row.source).map(str::to_owned),
                description: None,
                project: None,
            }
        })
        .collect()
}

fn skill_rows(skills: &Value, place: &Place, permissions: &SkillPermissions) -> Vec<Extension> {
    let rows = skills["data"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        let name = row["id"].as_str().or_else(|| row["name"].as_str())?;
        let path = row["path"].as_str().or_else(|| row["location"].as_str());
        Some(Extension {
            kind: ExtensionKind::Skill,
            name: name.to_owned(),
            scope: match path {
                Some(path) if path.starts_with('/') => scope(path, place),
                Some(_) => ExtensionScope::Builtin,
                None => ExtensionScope::Runtime,
            },
            status: if permissions.denies(name) {
                "disabled"
            } else {
                "loaded"
            }
            .to_owned(),
            error: None,
            transport: None,
            target: None,
            source: path.map(str::to_owned),
            description: row["description"].as_str().map(clipped),
            project: None,
        })
    })
    .collect()
}

#[derive(Clone)]
pub(super) struct Config {
    pub(super) value: Value,
    permissions: SkillPermissions,
}

impl Config {
    pub(super) fn skill_disabled(&self, name: &str) -> bool {
        self.permissions.denies(name)
    }
}

pub(super) async fn get_config(
    peer: &OpenCodeConnection,
    project: Option<&str>,
) -> Result<Config, ExtensionReadError> {
    let bytes = get_response(peer, "/api/config", project)
        .await?
        .bytes()
        .await
        .map_err(|_| ExtensionReadError::Unavailable)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| ExtensionReadError::Unavailable)?;
    let value = serde_json::from_str(text).map_err(|_| ExtensionReadError::Unavailable)?;
    Ok(Config {
        value,
        permissions: SkillPermissions::from_json(text)?,
    })
}

pub(super) async fn get(
    peer: &OpenCodeConnection,
    path: &str,
    project: Option<&str>,
) -> Result<Value, ExtensionReadError> {
    get_response(peer, path, project)
        .await?
        .json()
        .await
        .map_err(|_| ExtensionReadError::Unavailable)
}

async fn get_response(
    peer: &OpenCodeConnection,
    path: &str,
    project: Option<&str>,
) -> Result<OpenCodeResponse, ExtensionReadError> {
    let mut query = Url::parse("http://localhost").expect("constant URL");
    if let Some(project) = project {
        query
            .query_pairs_mut()
            .append_pair("location[directory]", project);
    }
    let path = match query.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    let response = peer
        .request("extensions.list", Method::GET, &path)
        .map_err(|_| ExtensionReadError::Unavailable)?
        .send()
        .await
        .map_err(|_| ExtensionReadError::Unavailable)?;
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::NOT_FOUND if project.is_some() => {
            let body: Value = response.json().await.unwrap_or_default();
            Err(if body["_tag"] == "LocationNotFoundError" {
                ExtensionReadError::ProjectNotFound
            } else {
                ExtensionReadError::Unavailable
            })
        }
        _ => Err(ExtensionReadError::Unavailable),
    }
}

/// One look at the instance; `None` for a kind nobody asked about.
#[derive(Default, PartialEq)]
struct Snapshot {
    mcp: Option<Value>,
    skills: Option<Value>,
}

/// The location may have been opened by this very call: its lists arrive a moment later,
/// so only two equal looks count.
fn settled(previous: &Snapshot, now: &Snapshot, config: &Value, project: Option<&str>) -> bool {
    previous == now
        && now
            .mcp
            .as_ref()
            .is_none_or(|mcp| !unsettled(mcp, config, &place(mcp, config, project)))
}

fn rows(
    now: &Snapshot,
    config: &Value,
    permissions: &SkillPermissions,
    project: Option<&str>,
) -> Vec<Extension> {
    let servers = now
        .mcp
        .iter()
        .flat_map(|mcp| mcp_rows(mcp, config, &place(mcp, config, project)));
    let skills = now
        .skills
        .iter()
        .flat_map(|skills| skill_rows(skills, &place(skills, config, project), permissions));
    // Without a project the listing covers what every project gets.
    servers
        .chain(skills)
        .filter(|row| project.is_some() || row.scope != ExtensionScope::Project)
        .collect()
}

/// Read the installed names once for a switch, using its initial config snapshot.
pub(super) async fn skill_inventory(
    peer: &OpenCodeConnection,
    config: &Config,
    project: Option<&str>,
) -> Result<Vec<Extension>, ExtensionReadError> {
    let now = Snapshot {
        mcp: None,
        skills: Some(get(peer, "/api/skill", project).await?),
    };
    let rows = rows(&now, &config.value, &config.permissions, project);
    Ok(super::skill_scope::annotate(config, rows).await)
}

/// Reads OpenCode's own view. Asking for a project opens it in OpenCode, exactly as
/// starting a session there would.
pub async fn list(
    peer: &OpenCodeConnection,
    kinds: &[ExtensionKind],
    project: Option<&str>,
) -> Result<Vec<Extension>, ExtensionReadError> {
    if kinds.is_empty() {
        return Ok(Vec::new());
    }
    let mut previous = Snapshot::default();
    let mut read = 1;
    loop {
        let config = get_config(peer, project).await?;
        let mut now = Snapshot::default();
        if kinds.contains(&ExtensionKind::Mcp) {
            now.mcp = Some(get(peer, "/api/mcp", project).await?);
        }
        if kinds.contains(&ExtensionKind::Skill) {
            now.skills = Some(get(peer, "/api/skill", project).await?);
        }
        if read == SETTLE_READS || settled(&previous, &now, &config.value, project) {
            let rows = rows(&now, &config.value, &config.permissions, project);
            if kinds.contains(&ExtensionKind::Skill)
                && super::extension_set::same_host(peer.endpoint())
            {
                return Ok(super::skill_scope::annotate(&config, rows).await);
            }
            return Ok(rows);
        }
        previous = now;
        read += 1;
        tokio::time::sleep(SETTLE_PAUSE).await;
    }
}

pub(super) fn place<'a>(
    answer: &'a Value,
    config: &'a Value,
    project: Option<&'a str>,
) -> Place<'a> {
    Place {
        directory: project
            .or_else(|| answer["location"]["directory"].as_str())
            .unwrap_or("/"),
        home: home(config),
    }
}

#[cfg(test)]
#[path = "extensions_tests.rs"]
mod tests;
