//! Files: one line per record, one file per day; permits. Effects only.

use crate::permit::Permit;
use crate::record::Record;
use crate::report::{civil, DAY_MS};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Store {
    pub dir: PathBuf,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn zone_offset_s() -> i64 {
    let now = (now_ms() / 1000) as libc::time_t;
    // SAFETY: both pointers are valid for the call, and zeroed is valid for `tm`.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm.tm_gmtoff as i64
    }
}

fn day_file(ms: i64) -> String {
    let (y, m, d) = civil(ms.div_euclid(DAY_MS));
    format!("load-{y:04}{m:02}{d:02}.jsonl")
}

impl Store {
    pub fn append(&self, record: &Record) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        fs::OpenOptions::new().create(true).append(true).open(self.dir.join(day_file(record.end_ms)))?.write_all(&line)
    }

    /// Records of the last day. A torn line is skipped.
    pub fn last_day(&self, now_ms: i64) -> Vec<Record> {
        [now_ms - DAY_MS, now_ms]
            .iter()
            .filter_map(|ms| fs::read_to_string(self.dir.join(day_file(*ms))).ok())
            .flat_map(|text| text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect::<Vec<_>>())
            .collect()
    }

    pub fn forget_older_than(&self, days: i64) -> io::Result<()> {
        let oldest = day_file(now_ms() - days * DAY_MS);
        for entry in fs::read_dir(&self.dir)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("load-") && name.ends_with(".jsonl") && name < oldest {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    pub fn permits(&self) -> io::Result<Vec<Permit>> {
        match fs::read(self.dir.join("permits.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    pub fn save_permits(&self, permits: &[Permit]) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let temp = self.dir.join(format!("permits.json.{}", std::process::id()));
        fs::write(&temp, serde_json::to_vec_pretty(permits)?)?;
        fs::rename(temp, self.dir.join("permits.json"))
    }
}
