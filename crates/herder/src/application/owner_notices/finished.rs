//! The end of a session the owner started. Pure: the caller projects what the
//! adapters know into [`SessionView`]; nothing here names a harness.
//!
//! A turn ended, the session is quiet for `quiet_minutes`, with no further
//! turn, no open question, no unfinished children or waits. Never for a
//! session the owner stopped, never for a turn that ended before herder
//! started, never for an instance in `finished_without`. One turn gives one
//! notice id, so the store keeps it from going out twice.
use super::model::{
    first_line, Choice, Kind, Notice, Settings, State, Whose, LINE_CHARS, TITLE_CHARS,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnEnd {
    pub turn: String,
    pub ended_at: i64,
    /// The turn ended by an error: its text.
    pub error: Option<String>,
    pub last_answer: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionView {
    pub session: String,
    pub instance: String,
    pub title: String,
    pub project: Option<String>,
    pub whose: Whose,
    pub stopped_by_owner: bool,
    pub last_end: Option<TurnEnd>,
    pub turn_running: bool,
    pub open_question: bool,
    pub unfinished_children: bool,
    pub waiting: bool,
}

/// The summary and ways to continue, from the thread «Подсказывать, как
/// продолжить сессию». Optional: without it the notice goes out plain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extra {
    pub summary: Option<String>,
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finished {
    /// Nothing to say about this session now.
    Nothing,
    /// Look again at this time.
    Wait { until: i64 },
    /// The notice: it rings when `ring_at` is set, otherwise stands on the
    /// page under «Другие сессии».
    Notice(Notice),
}

pub const ENDED_BY_ERROR: &str = "Закончилась с ошибкой";

pub fn notice_id(session: &str, turn: &str) -> String {
    format!("finished:{session}:{turn}")
}

pub fn owner_session_finished(
    view: &SessionView,
    settings: &Settings,
    herder_started_at: i64,
    extra: Option<&Extra>,
    now: i64,
) -> Finished {
    let Some(end) = view.last_end.as_ref() else {
        return Finished::Nothing;
    };
    let busy = view.turn_running || view.open_question || view.unfinished_children || view.waiting;
    if !settings.finished
        || end.ended_at < herder_started_at
        || now.saturating_sub(end.ended_at) > super::store::KEEP_SECONDS
        || view.stopped_by_owner
        || view.whose == Whose::Agent
        || settings.silent_instance(&view.instance)
        || busy
    {
        return Finished::Nothing;
    }
    let quiet = end
        .ended_at
        .saturating_add(i64::from(settings.quiet_minutes).saturating_mul(60));
    if now < quiet {
        return Finished::Wait { until: quiet };
    }
    let limit = quiet.saturating_add(i64::from(settings.extra_wait_seconds));
    if extra.is_none() && now < limit {
        return Finished::Wait { until: limit };
    }
    let summary = extra
        .and_then(|e| e.summary.as_deref())
        .map(|s| first_line(s, LINE_CHARS));
    let text = match (summary.filter(|s| !s.is_empty()), end.error.as_deref()) {
        (summary, Some(error)) => {
            let why = summary.as_deref().unwrap_or(error).trim();
            if why.is_empty() { ENDED_BY_ERROR.to_owned() }
            else { first_line(&format!("{ENDED_BY_ERROR}: {why}"), LINE_CHARS) }
        }
        (Some(summary), None) => summary,
        (None, None) => first_line(&end.last_answer, LINE_CHARS),
    };
    let id = notice_id(&view.session, &end.turn);
    Finished::Notice(Notice {
        address: format!("/questions?notice={id}"),
        id,
        kind: Kind::Finished,
        session: view.session.clone(),
        title: first_line(&view.title, TITLE_CHARS),
        text,
        at: end.ended_at,
        state: State::Open,
        whose: view.whose,
        project: view.project.clone(),
        // The end of an unknown session never rings.
        ring_at: (view.whose == Whose::Owner).then_some(now),
        options: extra.map(|e| e.options.clone()).unwrap_or_default(),
        chosen: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(whose: Whose) -> SessionView {
        SessionView {
            session: "session:a".into(),
            instance: "codex-local".into(),
            title: "Release review".into(),
            project: Some("agent-herder".into()),
            whose,
            stopped_by_owner: false,
            last_end: Some(TurnEnd {
                turn: "t1".into(),
                ended_at: 1000,
                error: None,
                last_answer: "Merged the PR.\nDetails follow.".into(),
            }),
            turn_running: false,
            open_question: false,
            unfinished_children: false,
            waiting: false,
        }
    }
    fn outcome(f: &Finished) -> String {
        match f {
            Finished::Nothing => "nothing".into(),
            Finished::Wait { until } => format!("wait {until}"),
            Finished::Notice(n) => format!("{} rings={:?} text={}", n.id, n.ring_at, n.text),
        }
    }

    #[test]
    fn owner_session_finished_table() {
        let s = Settings::default();
        let after = 1000 + 3 * 60;
        let with = |f: fn(&mut SessionView)| {
            let mut v = view(Whose::Owner);
            f(&mut v);
            v
        };
        let rings = format!("finished:session:a:t1 rings=Some({after}) text=Merged the PR.");
        for (case, v, settings, started, now, want) in [
            ("owner's session quiet three minutes: one notice", view(Whose::Owner), s.clone(), 0, after, rings.clone()),
            ("still inside the quiet time", view(Whose::Owner), s.clone(), 0, after - 1, format!("wait {after}")),
            ("an agent's session never", view(Whose::Agent), s.clone(), 0, after, "nothing".into()),
            ("an unknown session stands on the page only", view(Whose::Unknown), s.clone(), 0, after,
                "finished:session:a:t1 rings=None text=Merged the PR.".into()),
            ("stopped by the owner never", with(|v| v.stopped_by_owner = true), s.clone(), 0, after, "nothing".into()),
            ("a turn that ended before herder started never", view(Whose::Owner), s.clone(), 1001, after, "nothing".into()),
            ("older than the send ledger cannot be published again", view(Whose::Owner), s.clone(), 0,
                1000 + super::super::store::KEEP_SECONDS + 1, "nothing".into()),
            ("a further turn runs", with(|v| v.turn_running = true), s.clone(), 0, after, "nothing".into()),
            ("an open question", with(|v| v.open_question = true), s.clone(), 0, after, "nothing".into()),
            ("unfinished children", with(|v| v.unfinished_children = true), s.clone(), 0, after, "nothing".into()),
            ("a wait", with(|v| v.waiting = true), s.clone(), 0, after, "nothing".into()),
            ("no turn ended yet", with(|v| v.last_end = None), s.clone(), 0, after, "nothing".into()),
            ("instance in finished_without", with(|v| v.instance = "claude-web".into()), s.clone(), 0, after, "nothing".into()),
            ("finished off", view(Whose::Owner), Settings { finished: false, ..s.clone() }, 0, after, "nothing".into()),
            ("quiet_minutes from the settings", view(Whose::Owner), Settings { quiet_minutes: 10, ..s.clone() }, 0, after,
                "wait 1600".into()),
            ("ended by an error says so", with(|v| v.last_end.as_mut().unwrap().error = Some("model overloaded".into())),
                s.clone(), 0, after,
                format!("finished:session:a:t1 rings=Some({after}) text=Закончилась с ошибкой: model overloaded")),
            ("waits for the extra no longer than the limit", view(Whose::Owner),
                Settings { extra_wait_seconds: 60, ..s.clone() }, 0, after, format!("wait {}", after + 60)),
            ("after the limit it goes out plain", view(Whose::Owner),
                Settings { extra_wait_seconds: 60, ..s.clone() }, 0, after + 60,
                format!("finished:session:a:t1 rings=Some({}) text=Merged the PR.", after + 60)),
        ] {
            assert_eq!(outcome(&owner_session_finished(&v, &settings, started, None, now)), want, "{case}");
        }
    }

    #[test]
    fn the_extra_replaces_the_line_and_brings_the_options() {
        let extra = Extra {
            summary: Some("PR merged, release is next.".into()),
            options: vec![Choice {
                label: "Выпустить".into(),
                text: "Выпусти релиз".into(),
            }],
        };
        let Finished::Notice(n) = owner_session_finished(
            &view(Whose::Owner),
            &Settings::default(),
            0,
            Some(&extra),
            2000,
        ) else {
            panic!("a notice")
        };
        assert_eq!(n.text, "PR merged, release is next.");
        assert_eq!(n.options, extra.options);
        assert_eq!(n.project.as_deref(), Some("agent-herder"));
        assert_eq!((n.title.as_str(), n.at), ("Release review", 1000));
        let mut error = view(Whose::Owner);
        error.last_end.as_mut().unwrap().error = Some("failed".into());
        let Finished::Notice(n) = owner_session_finished(&error, &Settings::default(), 0, Some(&extra), 2000)
            else { panic!("an error notice") };
        assert_eq!(n.text, "Закончилась с ошибкой: PR merged, release is next.");
    }
}
