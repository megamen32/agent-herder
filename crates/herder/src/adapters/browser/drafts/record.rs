use super::*;

pub(super) fn conflict() -> io::Error {
    io::Error::new(
        ErrorKind::AlreadyExists,
        "draft first-send reservation changed",
    )
}

pub(super) fn invalid_record() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "invalid browser draft record")
}

pub(super) fn sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

pub(in super::super) fn new_uuid() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let n = u128::from_be_bytes(bytes);
    Ok(format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        n >> 96,
        (n >> 80) as u16,
        (n >> 64) as u16,
        (n >> 48) as u16,
        n & 0xffff_ffff_ffff
    ))
}

pub(super) fn filename(id: &str) -> io::Result<String> {
    let suffix = id
        .strip_prefix("draft:")
        .filter(|s| uuid(s))
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "invalid browser draft ID"))?;
    Ok(format!("{suffix}.json"))
}

pub(super) fn hex_route(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

pub(super) fn valid_remote(provider: Provider, raw: &str) -> bool {
    let min = match provider {
        Provider::ChatGpt | Provider::DeepSeek => 28,
        Provider::Zai => 12,
    };
    (min..=80).contains(&raw.len()) && hex_route(raw)
}

impl Record {
    pub(super) fn with_title(self, provider: Provider, remote: &str, title: &str) -> Option<Self> {
        (self.raw_remote(provider) == Some(remote) && self.title != title).then(|| Self {
            title: title.to_owned(),
            ..self
        })
    }

    pub(super) fn pending(provider: Provider, title: &str, uuid: String, now: SystemTime) -> Self {
        let mut units = 0;
        let mut title: String = title
            .trim()
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= 120
            })
            .collect();
        if title.is_empty() {
            title = match provider {
                Provider::ChatGpt => "Новый чат ChatGPT",
                Provider::DeepSeek => "Новый чат DeepSeek",
                Provider::Zai => "Новый чат Z.ai",
            }
            .into();
        }
        Self {
            id: format!("draft:{uuid}"),
            title,
            state: DraftState::Pending,
            created_at: DateTime::<Utc>::from(now).to_rfc3339_opts(SecondsFormat::Nanos, true),
            remote_id: None,
            native_input_message_id: None,
            native_message_id: None,
            target_id: None,
            target_binding: None,
            native_reservation: None,
            zai_attempt: None,
            chatgpt_attempt: None,
            extra: Default::default(),
        }
    }

    pub(super) fn transition(
        mut self,
        provider: Provider,
        change: Transition<'_>,
    ) -> io::Result<Self> {
        use DraftState::{Admitted, Pending, Sending, Uncertain};
        match (self.state, change) {
            (Pending, Transition::Reserve(owner)) => Ok(Self {
                state: Sending,
                native_reservation: Some(owner.into()),
                ..self
            }),
            (Sending, Transition::ArmZai(owner, attempt))
                if provider == Provider::Zai
                    && self.zai_attempt.is_none()
                    && self.native_reservation.as_deref() == Some(owner) =>
            {
                Ok(Self {
                    zai_attempt: Some(attempt),
                    ..self
                })
            }
            (Sending, Transition::ArmChatGpt(owner, attempt))
                if provider == Provider::ChatGpt
                    && self.chatgpt_attempt.is_none()
                    && self.native_reservation.as_deref() == Some(owner) =>
            {
                Ok(Self {
                    chatgpt_attempt: Some(attempt),
                    ..self
                })
            }
            (Sending | Uncertain, Transition::MarkChatGptUncertain(remote))
                if provider == Provider::ChatGpt
                    && valid_route(remote)
                    && self
                        .chatgpt_attempt
                        .as_ref()
                        .is_some_and(|attempt| attempt.remote.is_none()) =>
            {
                let mut attempt = self.chatgpt_attempt.take().ok_or_else(conflict)?;
                attempt.remote = Some(remote.into());
                Ok(Self {
                    state: Uncertain,
                    native_reservation: None,
                    chatgpt_attempt: Some(attempt),
                    ..self
                })
            }
            // Only the instance which observed the pre-click failure may reopen a draft.
            (Sending, Transition::ResetBeforeClick(owner))
                if self.native_reservation.as_deref() == Some(owner) =>
            {
                Ok(Self {
                    state: Pending,
                    native_reservation: None,
                    zai_attempt: None,
                    chatgpt_attempt: None,
                    ..self
                })
            }
            (Admitted, Transition::Retarget(target))
                if provider == Provider::ChatGpt
                    && valid_route(target)
                    && self.target_id.is_some() =>
            {
                Ok(Self {
                    target_id: Some(target.into()),
                    ..self
                })
            }
            (Sending, Transition::MarkUncertain) => Ok(Self {
                state: Uncertain,
                native_reservation: None,
                ..self
            }),
            (
                Sending | Uncertain,
                Transition::Confirm {
                    remote,
                    message,
                    target,
                    binding,
                },
            ) => {
                if !valid_remote(provider, remote)
                    || !valid_message(message)
                    || !valid_route(target)
                    || match provider {
                        Provider::ChatGpt => self
                            .chatgpt_attempt
                            .as_ref()
                            .is_some_and(|a| a.target != target || a.binding != binding),
                        Provider::DeepSeek => false,
                        Provider::Zai => self
                            .zai_attempt
                            .as_ref()
                            .is_some_and(|a| a.target != target || a.binding != binding),
                    }
                {
                    return Err(io::Error::new(
                        ErrorKind::InvalidInput,
                        "invalid browser first-send receipt",
                    ));
                }
                let legacy_id = message.len() == 36 && hex_route(message);
                Ok(Self {
                    state: Admitted,
                    remote_id: Some(match provider {
                        Provider::ChatGpt => remote.into(),
                        Provider::DeepSeek => remote.into(),
                        Provider::Zai => format!("route:{remote}"),
                    }),
                    native_input_message_id: legacy_id.then(|| message.into()),
                    native_message_id: (!legacy_id).then(|| message.into()),
                    target_id: Some(target.into()),
                    target_binding: Some(binding.into()),
                    native_reservation: None,
                    ..self
                })
            }
            _ => Err(conflict()),
        }
    }

    pub(super) fn raw_remote(&self, provider: Provider) -> Option<&str> {
        let stored = self.remote_id.as_deref()?;
        match provider {
            Provider::ChatGpt => Some(stored),
            Provider::DeepSeek => Some(stored),
            Provider::Zai => stored.strip_prefix("route:"),
        }
    }

    pub(super) fn validate(&self, provider: Provider, expected_id: &str) -> io::Result<()> {
        let admitted = self.state == DraftState::Admitted;
        let valid_binding = match self.remote_id {
            Some(_) => {
                admitted
                    && self
                        .raw_remote(provider)
                        .is_some_and(|s| valid_remote(provider, s))
            }
            None => !admitted,
        };
        let legacy_receipt = self.native_input_message_id.as_deref();
        if self.id != expected_id
            || self.zai_attempt.as_ref().is_some_and(|a| {
                provider != Provider::Zai
                    || self.state == DraftState::Pending
                    || !uuid(&a.ticket)
                    || !valid_route(&a.target)
                    || !sha256_hex(&a.key_sha256)
                    || !sha256_hex(&a.binding)
                    || admitted
                        && (self.target_id.as_ref() != Some(&a.target)
                            || self.target_binding.as_ref() != Some(&a.binding))
            })
            || self.chatgpt_attempt.as_ref().is_some_and(|a| {
                provider != Provider::ChatGpt
                    || self.state == DraftState::Pending
                    || !valid_message(&a.input)
                    || a.text.len() > 16_000
                    || a.text.contains('\0')
                    || a.ticket
                        .as_deref()
                        .is_some_and(|ticket| !valid_route(ticket))
                    || !valid_route(&a.target)
                    || a.remote
                        .as_deref()
                        .is_some_and(|remote| !valid_route(remote))
                    || a.boundary.len() > 180
                    || a.boundary.iter().any(|id| !valid_route(id))
                    || !sha256_hex(&a.binding)
            })
            || self.title.encode_utf16().count() > 180
            || !valid_binding
            || legacy_receipt.is_some_and(|s| !admitted || s.len() != 36 || !hex_route(s))
            || self
                .native_message_id
                .as_deref()
                .is_some_and(|s| !admitted || !valid_message(s))
            || self
                .target_id
                .as_deref()
                .is_some_and(|s| !admitted || !valid_route(s))
            || self
                .target_binding
                .as_deref()
                .is_some_and(|s| self.target_id.is_none() || !sha256_hex(s))
            || self.native_reservation.as_deref().is_some_and(|s| !uuid(s))
            || self
                .extra
                .get("inputDigest")
                .is_some_and(|v| !v.as_str().is_some_and(sha256_hex))
            || self.extra.get("commandId").is_some_and(|v| {
                !v.as_str().is_some_and(|s| {
                    (1..=256).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
                })
            })
        {
            return Err(invalid_record());
        }
        Ok(())
    }

    pub(super) fn into_draft(
        self,
        provider: Provider,
        target_binding: &str,
        legacy_target_binding: Option<&str>,
    ) -> Draft {
        let remote_id = self.raw_remote(provider).map(str::to_owned);
        // The store supplies only a target ID for the caller's pinned endpoint.
        // The caller still verifies the live page origin, account, context and route.
        let matches_binding = |binding: Option<&String>| {
            binding.is_some_and(|binding| {
                binding == target_binding || Some(binding.as_str()) == legacy_target_binding
            })
        };
        let target_id = self
            .target_id
            .filter(|_| matches_binding(self.target_binding.as_ref()));
        Draft {
            id: self.id,
            title: self.title,
            state: self.state,
            remote_id,
            target_id,
            first_message: self.native_input_message_id.or(self.native_message_id),
            zai_attempt: self.zai_attempt.filter(|a| {
                a.binding == target_binding || Some(a.binding.as_str()) == legacy_target_binding
            }),
            chatgpt_attempt: self.chatgpt_attempt.filter(|a| {
                a.binding == target_binding || Some(a.binding.as_str()) == legacy_target_binding
            }),
        }
    }
}

pub(super) fn valid_message(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}
