//! Translate the read-only disk_usage contract without touching the filesystem.
use super::upstream_host;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Problem {
    SignIn,
    Unavailable,
    UnknownHost,
    MissingFolder,
    Changed,
    Malformed,
}

pub(super) fn local_path(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|tail| {
            path.len() <= 4096
                && !path.contains('\0')
                && tail.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
}

fn tool_failure(message: &str) -> Problem {
    if message.contains("restart from the first page")
        || message.contains("disk usage snapshot changed; start again")
        || message.contains("cursor belongs to a different folder")
        || message.contains("legacy snapshot has no folder index")
    {
        Problem::Changed
    } else if message.contains("not in the snapshot")
        || message.contains("outside the measured roots")
    {
        Problem::MissingFolder
    } else if message.starts_with("unknown host ") {
        Problem::UnknownHost
    } else {
        Problem::Unavailable
    }
}

pub(super) fn decode(reply: &Value) -> Result<Value, Problem> {
    if reply["id"] != 1 || reply["jsonrpc"] != "2.0" {
        return Err(Problem::Malformed);
    }
    if let Some(error) = reply.get("error") {
        return Err(tool_failure(error["message"].as_str().unwrap_or_default()));
    }
    let result = &reply["result"];
    let text = result["content"].as_array().and_then(|content| {
        content
            .iter()
            .find(|block| block["type"] == "text")?
            .get("text")?
            .as_str()
    });
    if result["isError"] == true {
        return Err(tool_failure(text.unwrap_or_default()));
    }
    let payload: Value = match result.get("structuredContent") {
        Some(content) => content.clone(),
        None => {
            serde_json::from_str(text.ok_or(Problem::Malformed)?).map_err(|_| Problem::Malformed)?
        }
    };
    Ok(payload.get("data").cloned().unwrap_or(payload))
}

#[derive(Deserialize)]
struct Snapshot {
    measured: Option<Measured>,
    folder: Option<Folder>,
    disks: Option<Vec<Disk>>,
}

#[derive(Deserialize, Serialize)]
struct Measured {
    root: String,
    hours_ago: u64,
    unreadable_folders: u64,
    free_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    oldest_age_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing: Option<Coverage>,
}

#[derive(Deserialize, Serialize)]
struct Coverage {
    #[serde(skip_serializing_if = "Option::is_none")]
    unreadable: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unreadable_directories: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    excluded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mount_boundaries: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vanished_or_unrepresentable: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries_below_file_threshold: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct Folder {
    path: String,
    gib: f64,
    children: Vec<Item>,
    other_gib: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pagination: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Item {
    path: String,
    gib: f64,
    idle_days: u64,
    dir: Option<bool>,
    #[serde(default, skip_serializing)]
    node_type: Option<String>,
}

impl Item {
    fn normalize_type(&mut self) {
        if let Some(node_type) = &self.node_type {
            self.dir = Some(node_type == "directory");
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Disk {
    root: Option<String>,
    measured: Option<Measured>,
    rubbish: Option<Candidates>,
}

#[derive(Deserialize, Serialize)]
struct Candidates {
    groups: Vec<Group>,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_use_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unsaved_work: Vec<Item>,
}

#[derive(Deserialize, Serialize)]
struct Group {
    kind: String,
    items: Vec<Item>,
}

pub(super) fn within_root(path: &str, root: &str) -> bool {
    root == "/"
        || path == root
        || path
            .strip_prefix(root)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn set_local_free(measured: &mut Measured, local_free: Option<u64>) {
    if measured.root == "/" {
        measured.free_bytes = local_free.or(measured.free_bytes);
    }
}

pub(super) fn project(
    mut data: Value,
    host: &str,
    path: Option<&str>,
    local_free: Option<u64>,
) -> Result<Value, Problem> {
    // #256 reports unavailable roots with a structured status but no age.
    // Keep the disk selectable as without measurements, not a malformed
    // inventory or a fabricated zero-age scan.
    if data["host"] != upstream_host(host) {
        return Err(Problem::Malformed);
    }
    if data["measured"]["status"] == "unavailable" {
        return Err(Problem::Unavailable);
    }
    if let Some(disks) = data["disks"].as_array_mut() {
        for disk in disks {
            if disk["measured"]["status"] == "unavailable" {
                disk["measured"] = Value::Null;
            }
        }
    }
    let snapshot: Snapshot = serde_json::from_value(data).map_err(|_| Problem::Malformed)?;
    if let Some(path) = path {
        let mut measured = snapshot.measured.ok_or(Problem::Malformed)?;
        let mut folder = snapshot.folder.ok_or(Problem::Malformed)?;
        if folder.path != path || !local_path(&measured.root) || !within_root(path, &measured.root)
        {
            return Err(Problem::Malformed);
        }
        set_local_free(&mut measured, local_free);
        folder.children.retain_mut(|item| {
            item.normalize_type();
            local_path(&item.path)
                && item.path.rsplit_once('/').is_some_and(|(parent, name)| {
                    !name.is_empty() && parent == path.trim_end_matches('/')
                })
        });
        return Ok(json!({"host":host,"measured":measured,"folder":folder}));
    }
    let mut disks = snapshot.disks.ok_or(Problem::Malformed)?;
    disks.retain_mut(|disk| {
        if let Some(measured) = &mut disk.measured {
            set_local_free(measured, local_free);
            if let Some(rubbish) = &mut disk.rubbish {
                for group in &mut rubbish.groups {
                    for item in &mut group.items {
                        item.normalize_type();
                    }
                }
                rubbish.unsaved_work.retain_mut(|item| {
                    item.normalize_type();
                    local_path(&item.path) && within_root(&item.path, &measured.root)
                });
            }
            local_path(&measured.root)
        } else {
            disk.rubbish = None;
            disk.root.as_deref().is_some_and(local_path)
        }
    });
    Ok(json!({"host":host,"disks":disks}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_canonical_absolute_local_paths() {
        for path in ["/", "/Media/Drive 1", "/a/%2e%2e/b", "/a/f\nx"] {
            assert!(local_path(path), "{path:?}");
        }
        for path in [
            "", "a", "yadisk:/", "//", "/a/..", "/a//b", "/a/./b", "/a\x00", "/a/",
        ] {
            assert!(!local_path(path), "{path:?}");
        }
    }

    #[test]
    fn separates_unmeasured_folders_from_unavailable_hosts_and_bad_envelopes() {
        let missing =
            json!({"jsonrpc":"2.0","id":1,"error":{"message":"/a is not in the snapshot"}});
        assert_eq!(decode(&missing), Err(Problem::MissingFolder));
        assert_eq!(
            decode(&json!({"jsonrpc":"2.0","id":1,"error":{"message":"unknown host mac-mini"}})),
            Err(Problem::UnknownHost)
        );
        assert_eq!(
            decode(&json!({"jsonrpc":"2.0","id":1,"error":{"message":"source busy"}})),
            Err(Problem::Unavailable)
        );
        assert_eq!(
            decode(&json!({"jsonrpc":"2.0","id":2,"result":{}})),
            Err(Problem::Malformed)
        );
        assert_eq!(
            decode(
                &json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"data":{"host":"server-100"}}}})
            ),
            Ok(json!({"host":"server-100"}))
        );
    }

    #[test]
    fn capacity_is_local_to_this_root_and_clouds_are_not_local_disks() {
        let snapshot = json!({"host":"server-100","disks":[
            {"measured":{"root":"/","hours_ago":1,"unreadable_folders":2}},
            {"measured":{"root":"/media","hours_ago":5,"unreadable_folders":0}},
            {"measured":{"root":"cloud:/","hours_ago":1,"unreadable_folders":0}},
            {"root":"/offline","error":"private path in upstream diagnostic"}
        ]});
        let view = project(snapshot, "server-100", None, Some(99)).unwrap();
        assert_eq!(view["disks"].as_array().unwrap().len(), 3);
        assert_eq!(view["disks"][0]["measured"]["free_bytes"], 99);
        assert_eq!(view["disks"][1]["measured"]["free_bytes"], Value::Null);
        assert!(view["disks"][2].get("error").is_none());
    }

    #[test]
    fn inventory_can_list_disks_without_measurements() {
        let snapshot = json!({"host":"mac-intel-node","disks":[
            {"root":"/archive"},
            {"root":"/unavailable","measured":{"root":"/unavailable","status":"unavailable","age_seconds":null,"missing":"no snapshot for this scope"}}
        ]});
        let view = project(snapshot, "mac-mini", None, None).unwrap();
        assert_eq!(view["host"], "mac-mini");
        assert_eq!(view["disks"][0]["root"], "/archive");
        assert!(view["disks"][0]["measured"].is_null());
        assert_eq!(view["disks"][1]["root"], "/unavailable");
        assert!(view["disks"][1]["measured"].is_null());
    }

    #[test]
    fn folder_cannot_be_substituted_and_its_rows_stay_on_the_requested_level() {
        let snapshot = json!({"host":"mac-intel-node",
            "measured":{"root":"/disk","hours_ago":1,"unreadable_folders":0},
            "folder":{"path":"/disk/data","gib":5.0,"other_gib":1.0,"children":[
                {"path":"/disk/data/src","idle_days":1,"gib":4.0},
                {"path":"/disk/data/../elsewhere","idle_days":1,"gib":3.0},
                {"path":"/disk/unrelated","idle_days":1,"gib":2.0}
            ]}
        });
        assert_eq!(
            project(snapshot.clone(), "server-100", Some("/disk/data"), None),
            Err(Problem::Malformed)
        );
        assert_eq!(
            project(snapshot.clone(), "mac-mini", Some("/disk"), None),
            Err(Problem::Malformed)
        );
        let view = project(snapshot, "mac-mini", Some("/disk/data"), None).unwrap();
        assert_eq!(view["folder"]["children"].as_array().unwrap().len(), 1);
        assert!(within_root("/disk/data", "/disk"));
        assert!(!within_root("/disks/data", "/disk"));
    }
}
