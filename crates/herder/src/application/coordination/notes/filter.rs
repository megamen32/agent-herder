use super::*;

impl Filter {
    pub(super) fn normalize(&mut self, local_host: &str) -> Result<()> {
        if self.scope == Scope::Global {
            self.host_id = None;
            self.cwd = None;
            return Ok(());
        }
        let host =
            required(self.host_id.as_deref().unwrap_or(local_host), 512)?.to_ascii_lowercase();
        if host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
        {
            return Err(Error("invalid_host"));
        }
        let host = match host.as_str() {
            "localhost" | "127.0.0.1" | "::1" | "[::1]" => local_host.to_ascii_lowercase(),
            "104.bezrabotnyi.com" | "remote-ssh-discovered:104.bezrabotnyi.com" => {
                "roomhacker-server-100".into()
            }
            "44.bezrabotnyi.com" | "remote-ssh-discovered:44.bezrabotnyi.com" => "server-44".into(),
            "88.bezrabotnyi.com" | "remote-ssh-discovered:88.bezrabotnyi.com" => {
                "roomhacker-server-88".into()
            }
            _ => host,
        };
        self.cwd = self
            .cwd
            .as_deref()
            .map(|p| absolute(p, host.eq_ignore_ascii_case(local_host)))
            .transpose()?;
        self.host_id = Some(host);
        Ok(())
    }

    pub(super) fn matches(&self, note: &Note) -> bool {
        if self.scope != note.scope
            || self.host_id != note.host_id
            || (!self.include_closed && note.question.status.as_deref() == Some("closed"))
            || self
                .author_session_id
                .as_ref()
                .is_some_and(|a| a != &note.author_session_id)
        {
            return false;
        }
        let workspaces = note.cwd.as_deref().zip(self.cwd.as_deref());
        if workspaces.is_some_and(|(a, b)| !overlaps(Path::new(a), Path::new(b))) {
            return false;
        }
        self.path
            .as_deref()
            .filter(|p| !p.is_empty())
            .is_none_or(|path| {
                note.paths.is_empty()
                    || note.paths.iter().any(|candidate| {
                        if let Some((a, b)) = workspaces {
                            overlaps(
                                &normal(&Path::new(a).join(candidate)),
                                &normal(&Path::new(b).join(path)),
                            )
                        } else {
                            overlaps(Path::new(candidate), Path::new(path))
                        }
                    })
            })
    }
}
