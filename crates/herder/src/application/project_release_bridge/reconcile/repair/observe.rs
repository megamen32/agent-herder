use super::*;

pub(super) fn observe_runtime(plan: &Value) -> Result<()> {
    let process = current_process(plan)?;
    if !process_live(&process)? {
        return Err(fail("repair_process_changed"));
    }
    let owner = &plan["old_scheduler_identity"];
    let entry = FilePin {
        path: PathBuf::from(text_at(owner, "/process/entry")?),
        sha256: text_at(owner, "/process/entry_sha256")?.into(),
    };
    let node = FilePin {
        path: PathBuf::from(text_at(owner, "/process/node_binary")?),
        sha256: text_at(owner, "/process/node_sha256")?.into(),
    };
    artifact_pin(&entry)?;
    artifact_pin(&node)?;
    let manifest = FilePin {
        path: PathBuf::from(text_at(owner, "/runtime/manifest")?),
        sha256: text_at(owner, "/runtime/manifest_sha256")?.into(),
    };
    let manifest_value: Value = json_pin(&manifest)?;
    equal(
        &manifest_value,
        "/source_commit",
        json!(text_at(owner, "/runtime/source_commit")?),
    )?;
    let config = FilePin {
        path: PathBuf::from(text_at(owner, "/canonical/config")?),
        sha256: text_at(owner, "/canonical/config_sha256")?.into(),
    };
    let _: Value = json_pin(&config)?;
    let proc = PathBuf::from(format!("/proc/{}", process.pid));
    if fs::metadata(&proc).map_err(unavailable)?.uid() != unsafe { libc::geteuid() } {
        return Err(fail("repair_process_changed"));
    }
    let actual_exe = fs::metadata(proc.join("exe")).map_err(unavailable)?;
    let node_meta = fs::metadata(&node.path).map_err(unavailable)?;
    if fs::read_link(proc.join("exe")).map_err(unavailable)? != node.path
        || (actual_exe.dev(), actual_exe.ino()) != (node_meta.dev(), node_meta.ino())
    {
        return Err(fail("repair_process_changed"));
    }
    let command = fs::read(proc.join("cmdline")).map_err(unavailable)?;
    let args: Vec<_> = command
        .split(|b| *b == 0)
        .filter(|x| !x.is_empty())
        .collect();
    if args
        != vec![
            node.path.as_os_str().as_encoded_bytes(),
            entry.path.as_os_str().as_encoded_bytes(),
        ]
    {
        return Err(fail("repair_process_changed"));
    }
    let raw = fs::read(proc.join("environ")).map_err(unavailable)?;
    let env: HashMap<_, _> = raw
        .split(|b| *b == 0)
        .filter_map(|p| {
            let i = p.iter().position(|b| *b == b'=')?;
            Some((&p[..i], &p[i + 1..]))
        })
        .collect();
    for (key, value) in [
        ("AGENT_HERDER_CANONICAL_MODE", "canonical"),
        (
            "AGENT_HERDER_CANONICAL_CONFIG",
            text_at(owner, "/canonical/config")?,
        ),
        (
            "AGENT_HERDER_CANONICAL_CONFIG_SHA256",
            text_at(owner, "/canonical/config_sha256")?,
        ),
        (
            "AGENT_HERDER_TS_RUNTIME_MANIFEST",
            text_at(owner, "/runtime/manifest")?,
        ),
        (
            "AGENT_HERDER_TS_RUNTIME_MANIFEST_SHA256",
            text_at(owner, "/runtime/manifest_sha256")?,
        ),
        ("AGENT_HERDER_WEB_PORT", "18787"),
    ] {
        if env.get(key.as_bytes()).copied() != Some(value.as_bytes()) {
            return Err(fail("repair_process_environment_changed"));
        }
    }
    if ["NODE_OPTIONS", "NODE_PATH", "LD_PRELOAD", "LD_AUDIT"]
        .iter()
        .any(|k| env.get(k.as_bytes()).is_some_and(|v| !v.is_empty()))
    {
        return Err(fail("repair_process_environment_changed"));
    }
    let files = owner
        .pointer("/service/files")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(invalid)?;
    for value in files {
        let file = FilePin {
            path: PathBuf::from(text_at(value, "/path")?),
            sha256: text_at(value, "/sha256")?.into(),
        };
        public_artifact(&file, false)?;
    }
    for key in ["compat", "core"] {
        let native = process_from_value(
            plan.pointer(&format!("/native_runtime/{key}"))
                .ok_or_else(invalid)?,
        )?;
        if !process_live(&native)? {
            return Err(fail("repair_native_runtime_changed"));
        }
    }
    if !process_live(&process)? {
        return Err(fail("repair_process_changed"));
    }
    bus_environment()?;
    Ok(())
}
pub(super) fn bus_environment() -> Result<Vec<(String, String)>> {
    let uid = unsafe { libc::geteuid() };
    if uid != unsafe { libc::getuid() } {
        return Err(fail("repair_credentials_invalid"));
    }
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    canonical_directory(&runtime).map_err(|_| fail("repair_user_bus_unavailable"))?;
    let bus = runtime.join("bus");
    let meta = fs::symlink_metadata(&bus).map_err(|_| fail("repair_user_bus_unavailable"))?;
    if !meta.file_type().is_socket() || meta.uid() != uid {
        return Err(fail("repair_user_bus_unavailable"));
    }
    Ok(vec![
        (
            "XDG_RUNTIME_DIR".into(),
            runtime.to_string_lossy().into_owned(),
        ),
        (
            "DBUS_SESSION_BUS_ADDRESS".into(),
            format!("unix:path={}", bus.display()),
        ),
        ("LANG".into(), "C".into()),
        ("LC_ALL".into(), "C".into()),
    ])
}
pub(super) fn output_digest(mut input: impl Read) -> io::Result<(String, u64)> {
    let mut hash = Sha256::new();
    let mut count = 0;
    let mut buffer = [0u8; 8192];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        hash.update(&buffer[..n]);
    }
    Ok((hex(&hash.finalize()), count))
}
