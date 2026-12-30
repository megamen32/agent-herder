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
    Ok(rows(&book, |pid, born| {
        process_is_live(proc_root, pid, born)
    }))
}

fn rows(book: &Value, live: impl Fn(u64, Option<&str>) -> bool) -> Vec<Value> {
    [("running", "running"), ("waiting", "waiting")]
        .into_iter()
        .flat_map(|(part, status)| {
            book[part]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |entry| (entry, status))
        })
        .filter_map(|(entry, status)| {
            let pid = entry["pid"].as_u64()?;
            live(pid, entry["born"].as_str()).then(|| build_row(entry, status, pid))
        })
        .collect()
}

fn build_row(entry: &Value, status: &str, pid: u64) -> Value {
    let host = entry["host"].as_str().unwrap_or("local");
    let slot = entry["place"]
        .as_u64()
        .map(|place| place.to_string())
        .unwrap_or_else(|| format!("waiting-{pid}"));
    let who = format!("build-{host}-{pid}");
    let mut row = json!({
        "resource_ref": format!("build:{host}/{slot}"),
        "what": entry["what"],
        "status": status,
        "since": entry["since"],
        "who": who,
        "memory": {"expected_gb": entry["gb"], "taken_gb": entry["used"].as_f64().unwrap_or(0.0)},
        "cores": {"expected": entry["cores"], "taken": entry["used_cores"].as_f64().unwrap_or(0.0)},
    });
    if status == "running" {
        row["holder"] = Value::String(who);
    } else {
        row["waiting"] = Value::String(who);
    }
    row
}

fn process_is_live(proc_root: &Path, pid: u64, born: Option<&str>) -> bool {
    let stat = proc_root.join(pid.to_string()).join("stat");
    let Ok(stat) = fs::read_to_string(stat) else {
        return false;
    };
    let Some(tail) = stat.rsplit(')').nth(1) else {
        return false;
    };
    if tail.split_whitespace().next() == Some("Z") {
        return false;
    }
    born.is_none_or(|expected| tail.split_whitespace().nth(19) == Some(expected))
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
    fn resource_book_read_shows_running_and_waiting_processes() {
        let directory = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let path = directory.path().join("book.json");
        fs::write(&path, json!({
            "running": [{"pid": pid, "host": "server-100", "place": 1, "what": "cargo test", "since": 100, "gb": 8, "cores": 4}],
            "waiting": [{"pid": pid, "host": "server-100", "what": "cargo check", "since": 110, "gb": 4, "cores": 2}],
        }).to_string()).unwrap();
        let result = read(&path, Path::new("/proc")).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|row| row["status"].as_str())
                .collect::<Vec<_>>(),
            vec![Some("running"), Some("waiting")]
        );
    }
}
