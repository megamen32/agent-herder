use super::*;

pub(in crate::application::scoped_stop) fn automation_disarm_held(
    state_dir: &Path,
    harness: &str,
    cwd: &Path,
) -> bool {
    match private_json::<Value>(&state_dir.join("automation-disarm.json")) {
        Ok(document) => disarm_decision(document, harness, cwd).unwrap_or(true),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct DisarmRecord {
    pub(in crate::application::scoped_stop) scope: String,
    pub(in crate::application::scoped_stop) forbidden: bool,
    #[serde(default)]
    pub(in crate::application::scoped_stop) work_keys: Vec<String>,
}

#[derive(Deserialize)]
pub(in crate::application::scoped_stop) struct ScopedDisarm {
    pub(in crate::application::scoped_stop) records: Vec<DisarmRecord>,
    // Validate the v2 mirror's shape. Only records make decisions.
    #[serde(default, rename = "blockedWorkKeys")]
    pub(in crate::application::scoped_stop) _blocked_work_keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct FlatDisarm {
    pub(in crate::application::scoped_stop) disarmed: bool,
    #[serde(default)]
    pub(in crate::application::scoped_stop) blocked_work_keys: Vec<String>,
}

pub(in crate::application::scoped_stop) fn disarm_decision(
    document: Value,
    harness: &str,
    cwd: &Path,
) -> io::Result<bool> {
    let records = match document.get("version").and_then(Value::as_u64) {
        Some(2)
            if document["records"]
                .as_array()
                .is_some_and(|records| records.iter().all(Value::is_object)) =>
        {
            serde_json::from_value::<ScopedDisarm>(document)
                .map_err(io::Error::other)?
                .records
        }
        Some(1) => {
            let flat: FlatDisarm = serde_json::from_value(document).map_err(io::Error::other)?;
            let mut records = vec![DisarmRecord {
                scope: "*".into(),
                forbidden: flat.disarmed,
                work_keys: Vec::new(),
            }];
            for key in flat.blocked_work_keys {
                let scope = WorkKey::parse(&key)?.directory.unwrap_or("*").to_owned();
                records.push(DisarmRecord {
                    scope,
                    forbidden: true,
                    work_keys: vec![key],
                });
            }
            records
        }
        _ => return Err(io::Error::other("unsupported automation disarm state")),
    };
    if records.is_empty() {
        return Ok(false);
    }
    let cwd = disarm_path(cwd)?;
    let mut decision = None;
    for record in records {
        let depth = if record.scope == "*" {
            0
        } else {
            let path = disarm_path(Path::new(&record.scope))?;
            if !cwd.starts_with(&path) {
                continue;
            }
            path.components().count()
        };
        let keyed = !record.work_keys.is_empty();
        // A permission applies to its scope. Named prohibitions only apply
        // when at least one named work could be this native session.
        if record.forbidden && keyed {
            let mut matches = false;
            for key in record.work_keys {
                if WorkKey::parse(&key)?.may_cover(harness, &cwd)? {
                    matches = true;
                    break;
                }
            }
            if !matches {
                continue;
            }
        }
        // Deeper scopes win, then keyed records. Equal-scope conflicts after
        // resolving aliases are held when both decisions could apply.
        decision = decision.max(Some((depth, keyed, record.forbidden)));
    }
    Ok(decision.is_some_and(|(_, _, forbidden)| forbidden))
}

pub(in crate::application::scoped_stop) struct WorkKey<'a> {
    pub(in crate::application::scoped_stop) harness: Option<&'a str>,
    pub(in crate::application::scoped_stop) directory: Option<&'a str>,
}

impl<'a> WorkKey<'a> {
    pub(in crate::application::scoped_stop) fn parse(key: &'a str) -> io::Result<Self> {
        let mut parts = key.split('\0');
        let (harness, directory) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("project"), Some(project), None, None) if !project.is_empty() => (None, project),
            (Some(harness), Some(cwd), Some(_), None) if !harness.is_empty() => {
                (Some(harness), cwd)
            }
            _ => return Err(io::Error::other("invalid automation disarm work key")),
        };
        Ok(Self {
            harness,
            directory: Path::new(directory).is_absolute().then_some(directory),
        })
    }

    pub(in crate::application::scoped_stop) fn may_cover(
        &self,
        harness: &str,
        cwd: &Path,
    ) -> io::Result<bool> {
        if self.harness.is_some_and(|expected| expected != harness) {
            return Ok(false);
        }
        let Some(directory) = self.directory else {
            // A name-only project key has no proven path beyond its record scope.
            return Ok(true);
        };
        let directory = disarm_path(Path::new(directory))?;
        // The boundary proves harness and cwd, but carries no logical name.
        Ok(if self.harness.is_some() {
            cwd == directory
        } else {
            cwd.starts_with(&directory)
        })
    }
}

pub(in crate::application::scoped_stop) fn disarm_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::other("automation disarm scope must be absolute"));
    }
    match path.canonicalize() {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && !path.components().any(|part| part == Component::ParentDir) =>
        {
            // A future directory can still have an existing aliased parent.
            for parent in path.ancestors().skip(1) {
                match parent.canonicalize() {
                    Ok(parent_real) => {
                        let suffix = path.strip_prefix(parent).map_err(io::Error::other)?;
                        return Ok(parent_real.join(suffix));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(error)
        }
        result => result,
    }
}
