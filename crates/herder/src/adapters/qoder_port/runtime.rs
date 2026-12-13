use super::{models, project_session, resume_args, stop_owned, valid_id};
use crate::adapters::ahap_dispatch::{Call, Fault};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    runtime::Runtime,
};

pub const METHODS: &[&str] = &[
    "init",
    "listSessions",
    "getSession",
    "listModels",
    "changeModel",
    "resumeSession",
    "sendMessage",
    "stopSession",
];

pub struct Qoder {
    pub bin: String,
    pub args: Vec<String>,
    pub profile: PathBuf,
    pub cwd: PathBuf,
    pub host: String,
    pub default_model: Option<String>,
    overrides: HashMap<String, String>,
    children: HashMap<String, Child>,
    rt: Runtime,
}

impl Qoder {
    pub fn new(
        bin: String,
        args: Vec<String>,
        profile: PathBuf,
        cwd: PathBuf,
        host: String,
        default_model: Option<String>,
    ) -> std::io::Result<Self> {
        Ok(Self {
            bin,
            args,
            profile,
            cwd,
            host,
            default_model,
            overrides: HashMap::new(),
            children: HashMap::new(),
            rt: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        })
    }

    fn command(&self, args: &[String], cwd: &std::path::Path) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    fn run(&self, args: &[String], cwd: &std::path::Path, seconds: u64) -> Result<String, String> {
        let mut cmd = self.command(args, cwd);
        cmd.stdout(Stdio::piped());
        self.rt.block_on(async {
            let mut child = cmd.spawn().map_err(|e| e.to_string())?;
            let mut stdout = child.stdout.take().ok_or("missing stdout")?.take(65537);
            let mut bytes = Vec::new();
            let status = tokio::time::timeout(Duration::from_secs(seconds), async {
                stdout.read_to_end(&mut bytes).await?;
                child.wait().await
            })
            .await
            .map_err(|_| "CLI timed out".to_string())?
            .map_err(|e| e.to_string())?;
            if bytes.len() > 65536 {
                return Err("CLI output too large".into());
            }
            if !status.success() {
                return Err(format!("CLI exited with {status}"));
            }
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
    }

    fn sessions(&mut self) -> Vec<Value> {
        self.children
            .retain(|_, child| matches!(child.try_wait(), Ok(None)));
        let mut rows = Vec::new();
        let Ok(projects) = std::fs::read_dir(self.profile.join("projects")) else {
            return rows;
        };
        for project in projects
            .flatten()
            .filter(|p| p.file_type().is_ok_and(|t| t.is_dir()))
        {
            let Ok(files) = std::fs::read_dir(project.path()) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl") || !valid_id(id) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let mtime = file
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
                    .unwrap_or_default();
                let mut row = project_session(
                    id,
                    &text,
                    &self.cwd.to_string_lossy(),
                    &mtime,
                    &self.host,
                    self.children.contains_key(id),
                );
                if let Some(model) = self.overrides.get(id) {
                    row["model"] = model.clone().into();
                }
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
        rows
    }

    pub fn invoke(&mut self, call: &Call) -> Result<Value, Fault> {
        let id = call.params.id.as_deref().unwrap_or("");
        let result = match call.method() {
            "init" => self
                .run(
                    &[self.args.clone(), vec!["--version".into()]].concat(),
                    &self.cwd,
                    10,
                )
                .map(|_| Value::Null),
            "listModels" => self
                .run(
                    &[self.args.clone(), vec!["--list-models".into()]].concat(),
                    &self.cwd,
                    3,
                )
                .map(|s| json!(models(&s))),
            "listSessions" => Ok(json!(self.sessions())),
            "getSession" => Ok(self
                .sessions()
                .into_iter()
                .find(|v| v["id"] == id)
                .unwrap_or(Value::Null)),
            "resumeSession" => Ok(control(
                self.sessions().iter().any(|v| v["id"] == id),
                &format!("Qoder session '{id}' not found"),
            )),
            "changeModel" => {
                let found = self.sessions().iter().any(|v| v["id"] == id);
                if found {
                    self.overrides
                        .insert(id.to_owned(), call.params.model.clone().unwrap_or_default());
                }
                Ok(control(found, &format!("Qoder session '{id}' not found")))
            }
            "stopSession" => {
                self.sessions();
                if let Some(error) = stop_owned(self.children.contains_key(id), id) {
                    Ok(control(false, &error))
                } else {
                    let child = self.children.get_mut(id).unwrap();
                    Ok(match child.start_kill() {
                        Ok(()) => control(true, ""),
                        Err(e) => control(false, &e.to_string()),
                    })
                }
            }
            "sendMessage" => {
                let session = self.sessions().into_iter().find(|v| v["id"] == id);
                if let Some(session) = session {
                    if self.children.contains_key(id) {
                        return Ok(control(false, "Qoder session already running"));
                    }
                    let opts = call.params.options.as_ref().unwrap();
                    let args = resume_args(
                        &self.args,
                        id,
                        opts["message"].as_str().unwrap_or(""),
                        self.overrides
                            .get(id)
                            .or(self.default_model.as_ref())
                            .map(String::as_str),
                    );
                    let cwd = PathBuf::from(session["cwd"].as_str().unwrap_or(""));
                    if opts["queue"] == true {
                        let mut cmd = self.command(&args, &cwd);
                        cmd.stdout(Stdio::null());
                        let spawned = {
                            let _guard = self.rt.enter();
                            cmd.spawn()
                        };
                        Ok(match spawned {
                            Ok(child) => {
                                self.children.insert(id.to_owned(), child);
                                control(true, "")
                            }
                            Err(e) => control(false, &e.to_string()),
                        })
                    } else {
                        Ok(match self.run(&args, &cwd, 300) {
                            Ok(_) => control(true, ""),
                            Err(e) => control(false, &e),
                        })
                    }
                } else {
                    Ok(control(false, &format!("Qoder session '{id}' not found")))
                }
            }
            _ => Err("unsupported method".into()),
        };
        result.map_err(|_| Fault {
            code: -32000,
            message: "Qoder CLI failed",
            data: None,
        })
    }
}

fn control(ok: bool, error: &str) -> Value {
    if ok {
        json!({"ok":true})
    } else {
        json!({"ok":false,"error":error})
    }
}
