//! Explicit ChatGPT model choices belong to a session, not to its tab or the runner process.
use super::*;

fn model_filename(binding: &str, session: &str) -> String {
    let digest: String = Sha256::digest(format!("{binding}:{session}"))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{digest}.json")
}

impl DraftStore {
    /// Record the requested preference before sending, or recover the prior preference for an
    /// implicit send (a continuation, callback, or a reply without a model override).
    pub(in super::super) fn model_preference(
        &self,
        session: &str,
        requested: Option<&str>,
    ) -> io::Result<Option<String>> {
        let preference = || -> io::Result<Option<String>> {
            let (_, account, guard) = self.directory(requested.is_some())?;
            let path = account.join("models");
            let dir = owned_directory(&path, requested.is_some(), 0o077)?;
            let file = path.join(model_filename(&self.target_binding, session));
            if let Some(model) = requested {
                guard.lock()?;
                let bytes = serde_json::to_vec(model).map_err(io::Error::other)?;
                write_atomic(&path, &dir, &file, &bytes)?;
                Ok(Some(model.to_owned()))
            } else {
                guard.lock_shared()?;
                let bytes = read_owned(&file)?;
                serde_json::from_slice(&bytes).map_err(|_| invalid_record())
            }
        };
        match preference() {
            Err(error) if requested.is_none() && error.kind() == ErrorKind::NotFound => Ok(None),
            result => result,
        }
    }
}

#[test]
fn model_files_distinguish_owner_target_and_session() {
    let path = model_filename("owner-one", "draft:session");
    assert_eq!(path, model_filename("owner-one", "draft:session"));
    assert_ne!(path, model_filename("owner-two", "draft:session"));
    assert_ne!(path, model_filename("owner-one", "session"));
}
