use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn book_path() -> PathBuf {
    if let Some(path) = std::env::var_os("BUILD_LEASE_BOOK") {
        return path.into();
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".local/state/build-lease/book.json")
}

pub fn read(path: &Path, proc_root: &Path) -> io::Result<Vec<Value>> {
    let book: Value = serde_json::from_str(&fs::read_to_string(path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let stats: std::collections::HashMap<_, _> = entries(&book)
        .filter_map(|(entry, _)| {
            let pid = entry["pid"].as_u64()?;
            let stat = fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
            Some((pid, stat))
        })
        .collect();
    Ok(rows(&book, |pid, born| {
        stats.get(&pid).is_some_and(|stat| live_stat(stat, born))
    }))
}

fn entries(book: &Value) -> impl Iterator<Item = (&Value, &'static str)> {
    ["running", "waiting"].into_iter().flat_map(|status| {
        book[status].as_array().into_iter().flatten().map(move |entry| (entry, status))
    })
}

fn rows(book: &Value, live: impl Fn(u64, Option<&str>) -> bool) -> Vec<Value> {
    entries(book)
        .filter_map(|(entry, status)| {
            let pid = entry["pid"].as_u64()?;
            live(pid, entry["born"].as_str()).then(|| build_row(entry, status, pid))
        })
        .collect()
}

fn build_row(entry: &Value, status: &str, pid: u64) -> Value {
    let host = entry["host"].as_str().unwrap_or("local");
    let running = status == "running";
    let slot = if running {
        entry["place"].as_u64().map_or_else(|| format!("running-{pid}"), |place| place.to_string())
    } else {
        format!("waiting-{pid}")
    };
    let since = if running && entry["started"].is_number() { &entry["started"] } else { &entry["since"] };
    let who = format!("build-{host}-{pid}");
    let mut row = json!({
        "resource_ref": format!("build:{host}/{slot}"),
        "kind": "build",
        "what": entry["what"],
        "status": status,
        "since": since,
        "who": who,
        "memory": {"expected_gb": entry["gb"], "taken_gb": usage(entry, status, "used")},
        "cores": {"expected": entry["cores"], "taken": usage(entry, status, "used_cores")},
    });
    if running {
        row["holder"] = Value::String(who);
    } else {
        row["waiting"] = Value::String(who);
    }
    row
}

// The wrapper has already applied `learned` when it saved each row's estimate.
fn usage(entry: &Value, status: &str, key: &str) -> Option<f64> {
    if status == "waiting" { Some(0.0) } else { entry[key].as_f64() }
}

fn live_stat(stat: &str, born: Option<&str>) -> bool {
    let Some((_, tail)) = stat.rsplit_once(')') else {
        return false;
    };
    let mut fields = tail.split_whitespace();
    let state = fields.clone().next();
    // The tail begins at field 3 (state); field 22 (starttime) is at index 19.
    !matches!(state, None | Some("Z" | "X" | "x"))
        && fields.nth(19).is_some_and(|start| born.is_none_or(|expected| start == expected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_shared_resource_list_contains_live_running_and_waiting_builds() {
        let book = json!({
            "running": [{"pid": 10, "host": "server-100", "place": 1, "what": "herder cargo test", "since": 100, "gb": 8, "used": 3.5, "cores": 8, "used_cores": 4}],
            "waiting": [{"pid": 11, "host": "server-100", "what": "herder cargo check", "since": 110, "gb": 4, "cores": 4}],
        });
        let rows = rows(&book, |pid, _| pid != 12);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["status"], "running");
        assert_eq!(
            rows[0]["memory"],
            json!({"expected_gb": 8, "taken_gb": 3.5})
        );
        assert_eq!(rows[0]["cores"], json!({"expected": 8, "taken": 4.0}));
        assert_eq!(rows[1]["status"], "waiting");
        assert_eq!(rows[1]["memory"]["taken_gb"], json!(0.0));
        assert_eq!(usage(&json!({}), "running", "used"), None);
        assert_eq!(rows[1]["waiting"], "build-server-100-11");
    }

    #[test]
    fn dead_process_rows_are_not_returned() {
        let book = json!({"running": [{"pid": 10, "what": "dead"}], "waiting": [{"pid": 11, "what": "live"}]});
        let rows = rows(&book, |pid, _| pid == 11);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["what"], "live");
    }

    #[test]
    fn stat_parsing_rejects_recycled_and_zombie_pids() {
        let stat = "123 (build (runner)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 98765 23";
        assert!(live_stat(stat, Some("98765")));
        assert!(!live_stat(stat, Some("18"))); // field 21, not the start time
        assert!(!live_stat(&stat.replace(" S ", " Z "), Some("98765")));
        assert!(!live_stat("not a proc stat", None));
    }
}
