use super::*;

/// Advisory payload for a fresh, already authorized handoff. The caller keeps
/// the original message for the durable idempotency binding and calls this
/// only at native submission, after the existing HumanStop and mode gates.
pub struct DeliveryContext {
    pub message: String,
    pub notes_unavailable: bool,
}

impl Store {
    pub fn delivery_context(
        &self,
        host: &str,
        cwd: &str,
        session: &str,
        active_workspace: bool,
        message: &str,
    ) -> DeliveryContext {
        let original = || DeliveryContext {
            message: message.into(),
            notes_unavailable: false,
        };
        if message.contains("<agent-herder-coordination")
            || message.contains("<agent-herder-repo-peers")
        {
            return original();
        }
        let notes = self.transaction(|db| {
            init(db)?;
            let mut filter = Filter {
                host_id: Some(host.into()),
                cwd: Some(cwd.into()),
                ..Filter::default()
            };
            filter.normalize(host)?;
            let now = now_ms();
            let mut workspace = list(db, &filter, now)?;
            if !active_workspace {
                workspace.retain(|note| note.cwd == filter.cwd);
            }
            filter.scope = Scope::Global;
            filter.normalize(host)?;
            let mut global = list(db, &filter, now)?;
            global.extend(workspace);
            Ok(global)
        });
        let notes = match notes {
            Ok(notes) => notes,
            Err(_) => {
                return DeliveryContext {
                    notes_unavailable: true,
                    ..original()
                };
            }
        };
        let notes = notes
            .iter()
            .filter(|note| note.author_session_id != session);
        let mut context = String::new();
        let mut working = 0;
        for note in notes {
            if note.kind == Kind::Working {
                working += 1;
                continue;
            }
            let kind = match note.kind {
                Kind::Avoid => "avoid",
                Kind::Handoff => "handoff",
                Kind::Info => "info",
                Kind::Question => "question",
                _ => unreachable!(),
            };
            let excerpt: String = note.message.chars().take(100).collect();
            let line = format!(
                "- [{kind}] author={} noteId={} :: {excerpt}\n",
                note.author_session_id, note.id
            );
            if context.len() + line.len() > 1600 {
                break;
            }
            context.push_str(&line);
        }
        if working != 0 {
            context.insert_str(0, &format!("- Owners +{working}, -0.\n"));
        }
        if context.is_empty() {
            return original();
        }
        DeliveryContext {
            message: format!(
                "<agent-herder-coordination>\n{context}Details: coordination_note_get(noteId).\n</agent-herder-coordination>\n\n{message}"
            ),
            notes_unavailable: false,
        }
    }
}
