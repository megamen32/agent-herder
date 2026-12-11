//! Bounded concurrent IO for the existing detached execution worker.
//! Pipe readers continue draining after the retention budget is exhausted.
use super::{ProcessIoOptions, ProcessIoStats};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    process::Child,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    // JSON escaping can inflate valid control-character stdin sixfold. Base64
    // keeps every accepted 1 MiB input plus its environment below the existing
    // private-artifact reader's 2 MiB bound.
    stdin_base64: String,
    env: std::collections::BTreeMap<String, String>,
}
fn input_hash(input: &Input) -> io::Result<String> {
    Ok(
        Sha256::digest(serde_json::to_vec(input).map_err(io::Error::other)?)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}
pub(super) fn separate_input(options: &mut ProcessIoOptions) -> io::Result<Option<Input>> {
    if options.input_hash.is_some() && options.stdin.is_empty() && options.env.is_empty() {
        return Ok(None);
    }
    let input = Input {
        stdin_base64: STANDARD.encode(std::mem::take(&mut options.stdin).as_bytes()),
        env: std::mem::take(&mut options.env),
    };
    let digest = input_hash(&input)?;
    if options
        .input_hash
        .as_ref()
        .is_some_and(|expected| expected != &digest)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native input hash mismatch",
        ));
    }
    options.input_hash = Some(digest);
    Ok(Some(input))
}
pub(super) fn load_input(
    directory: &Path,
    options: &ProcessIoOptions,
) -> io::Result<ProcessIoOptions> {
    let input: Input = super::storage::read_json(&directory.join("input.json"))?;
    if options.input_hash.as_ref() != Some(&input_hash(&input)?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "native input identity mismatch",
        ));
    }
    let mut options = options.clone();
    options.stdin = String::from_utf8(STANDARD.decode(input.stdin_base64).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "invalid private process stdin")
    })?)
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid private process stdin"))?;
    options.env = input.env;
    validate(&options)?;
    Ok(options)
}

pub(super) fn validate(options: &ProcessIoOptions) -> io::Result<()> {
    validate_observed(options, (unsafe { libc::geteuid() }, unsafe { libc::getegid() }))
}

fn validate_observed(options: &ProcessIoOptions, process_user: (u32, u32)) -> io::Result<()> {
    if options.expected_uid == 0
        || options.expected_gid == 0
        || options.expected_uid != process_user.0
        || options.expected_gid != process_user.1
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "exec execution user mismatch",
        ));
    }
    if options.stdin.len() > 1024 * 1024
        || options.max_output_bytes > 16 * 1024 * 1024
        || options.env.len() > 256
        || options
            .env
            .iter()
            .map(|(key, value)| key.len() + value.len())
            .sum::<usize>()
            > 65536
        || options
            .env
            .iter()
            .any(|(key, value)| key.is_empty() || key.contains(['\0', '=']) || value.contains('\0'))
        || options.spec_hash.len() != 64
        || !options
            .spec_hash
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        || options.input_hash.as_ref().is_some_and(|hash| {
            hash.len() != 64
                || !hash
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid bounded process IO",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    #[test]
    fn native_io_pure_user_and_byte_limits_use_observations() {
        let base = ProcessIoOptions {stdin:String::new(),env:Default::default(),max_output_bytes:64,
            expected_uid:1001,expected_gid:1002,isolation:None,spec_hash:"a".repeat(64),input_hash:None};
        for (uid,gid,stdin_bytes,output_bytes,allowed) in [(1001,1002,1_048_576,16_777_216,true),
            (1001,1002,1_048_577,64,false),(1001,1002,0,16_777_217,false),
            (0,1002,0,64,false),(1001,0,0,64,false),(1003,1002,0,64,false)] {
            let mut options=base.clone();options.stdin="x".repeat(stdin_bytes);options.max_output_bytes=output_bytes;
            assert_eq!(validate_observed(&options,(uid,gid)).is_ok(),allowed);
        }
        for (key,value,allowed) in [("VISIBLE","value",true),("A=B","x",false),("","x",false),("VALID","bad\0value",false)] {
            let mut options=base.clone();options.env.insert(key.into(),value.into());
            assert_eq!(validate_observed(&options,(1001,1002)).is_ok(),allowed);
        }
    }
}

pub(super) struct Capture {
    stats: Arc<Mutex<ProcessIoStats>>,
    tasks: Vec<JoinHandle<io::Result<()>>>,
}

fn drain(
    mut pipe: impl Read,
    mut file: File,
    stats: Arc<Mutex<ProcessIoStats>>,
    cap: u64,
    stderr: bool,
) -> io::Result<()> {
    let mut buffer = [0_u8; 8192];
    let mut write_error = None;
    loop {
        let length = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let retain = {
            let mut stats = stats
                .lock()
                .map_err(|_| io::Error::other("execution IO lock poisoned"))?;
            let remaining = cap.saturating_sub(
                stats
                    .stored_stdout_bytes
                    .saturating_add(stats.stored_stderr_bytes),
            );
            let retain = remaining.min(length as u64);
            if stderr {
                stats.stderr_bytes = stats.stderr_bytes.saturating_add(length as u64);
                stats.stored_stderr_bytes += retain;
            } else {
                stats.stdout_bytes = stats.stdout_bytes.saturating_add(length as u64);
                stats.stored_stdout_bytes += retain;
            }
            stats.truncated |= retain < length as u64;
            retain as usize
        };
        // Even a full disk must not leave the command blocked on a full pipe.
        if retain > 0
            && write_error.is_none()
            && let Err(error) = file.write_all(&buffer[..retain])
        {
            write_error = Some(error);
        }
    }
    if let Some(error) = write_error {
        return Err(error);
    }
    file.sync_all()
}

impl Capture {
    pub(super) fn attach(
        child: &mut Child,
        stdout: File,
        stderr: File,
        options: &ProcessIoOptions,
    ) -> io::Result<Self> {
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing native stdout pipe"))?;
        let error = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing native stderr pipe"))?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing native stdin pipe"))?;
        let stats = Arc::new(Mutex::new(ProcessIoStats::default()));
        let cap = options.max_output_bytes;
        let out_stats = stats.clone();
        let err_stats = stats.clone();
        let bytes = options.stdin.as_bytes().to_vec();
        let tasks = vec![
            thread::Builder::new()
                .name("herder-stdout".into())
                .spawn(move || drain(output, stdout, out_stats, cap, false))?,
            thread::Builder::new()
                .name("herder-stderr".into())
                .spawn(move || drain(error, stderr, err_stats, cap, true))?,
            thread::Builder::new()
                .name("herder-stdin".into())
                .spawn(move || match input.write_all(&bytes) {
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                    result => result,
                })?,
        ];
        Ok(Self { stats, tasks })
    }

    pub(super) fn progress(&self) -> io::Result<ProcessIoStats> {
        self.stats
            .lock()
            .map(|stats| stats.clone())
            .map_err(|_| io::Error::other("execution IO lock poisoned"))
    }

    pub(super) fn finish(self) -> io::Result<ProcessIoStats> {
        let mut failure = None;
        for task in self.tasks {
            let result = task
                .join()
                .map_err(|_| io::Error::other("execution IO thread failed"))
                .and_then(|v| v);
            if let Err(error) = result {
                failure.get_or_insert(error);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        self.stats
            .lock()
            .map(|stats| stats.clone())
            .map_err(|_| io::Error::other("execution IO lock poisoned"))
    }
}
