use super::*;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
    pub(super) script: PathBuf,
}

pub(super) fn write_private(path: &Path, bytes: impl AsRef<[u8]>) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(bytes.as_ref()).unwrap();
}

impl Fixture {
    pub(super) fn new() -> Self {
        // The trusted launcher rejects /tmp and other replaceable ancestors.
        let home = fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap();
        let root = home.join(format!(
            "herder-registration-wire-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        let script = root.join("adapter.py");
        drop(Writer::create_file(&db).unwrap());
        let mut connection = Connection::open(&db).unwrap();
        connection
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                |_| Ok(1),
            )
            .unwrap();
        for sql in [
            include_str!("../../src/store/migration_v1_v2.sql"),
            include_str!("../../src/store/migration_v2_v3.sql"),
        ] {
            let transaction = connection.transaction().unwrap();
            transaction.execute_batch(sql).unwrap();
            transaction.commit().unwrap();
        }
        drop(connection);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let metadata = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&db).unwrap();
        assert!(
            writer
                .initialize_fresh_stop_authority(&guard, "registration-test", "test")
                .unwrap()
        );
        writer.migrate_search_v4(&guard).unwrap();
        drop(guard);
        write_private(&script, ADAPTER);
        Self {
            root,
            db,
            gate,
            script,
        }
    }

    pub(super) fn profile(&self, provider: &str, instance: &str) -> PathBuf {
        self.write_profile(
            provider,
            instance,
            &fs::canonicalize("/usr/bin/python3").unwrap(),
            Some(&self.script),
            json!({"AHAP_BROWSER_PAGE_ID":instance}),
        )
    }

    pub(super) fn native_profile(
        &self,
        provider: &str,
        instance: &str,
        binary: &Path,
        env: Value,
    ) -> PathBuf {
        // Cargo's target directory can be under /tmp; provision the actual
        // compiled artifact inside this owner's protected directory.
        let executable = self.root.join(binary.file_name().unwrap());
        if !executable.exists() {
            fs::copy(binary, &executable).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        }
        self.write_profile(provider, instance, &executable, None, env)
    }

    pub(super) fn write_profile(
        &self,
        provider: &str,
        instance: &str,
        executable: &Path,
        script: Option<&Path>,
        env: Value,
    ) -> PathBuf {
        let path = self.root.join(format!("{provider}-{instance}.json"));
        let mut owner = json!({
            "kind":provider,"principal":"owner","node":"browser-node","instance":instance,
            "executable":executable,"code_home":self.root,"cwd":self.root,"ahap_env":env,
        });
        if let Some(script) = script {
            owner["ahap_script"] = json!(script);
        }
        write_private(
            &path,
            json!({
                "database":self.db,"gate":self.gate,"generation":"registration-test",
                "owner":owner
            })
            .to_string(),
        );
        path
    }

    pub(super) fn native_calls(&self, method: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join("native.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["method"] == method)
            .collect()
    }

    pub(super) fn binding_count(&self) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT count(*) FROM session_bindings", [], |row| {
                row.get(0)
            })
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
pub(super) struct HttpFixture(pub(super) Child);
impl Drop for HttpFixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
