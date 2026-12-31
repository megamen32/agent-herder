//! One source of notices for the owner that knows nothing of its channels.
//! Questions and ends of the owner's sessions become [`Notice`]s kept on
//! disk ([`store`]); each channel ([`fanout::Channel`]: Web Push first,
//! Telegram next) reads them and remembers what it sent per device.
//! Decisions are pure: [`ring::question_ring`], [`finished::owner_session_finished`],
//! [`look::plan`], [`fanout::plan`], [`page`]. See docs/owner-notices.md.
pub mod fanout;
pub mod finished;
pub mod look;
pub mod model;
pub mod ring;
pub mod store;

pub use model::{Choice, Kind, Notice, Settings, State, Whose};

/// «Закончили» stays on the page this long.
pub const FINISHED_ON_PAGE_SECONDS: i64 = 24 * 60 * 60;

/// The page «Вопросы»: open questions on top, then «Закончили» of the last
/// 24 hours, then «Другие сессии» (ends of sessions whose owner is unknown).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub questions: Vec<Notice>,
    pub finished: Vec<Notice>,
    pub other: Vec<Notice>,
}

pub fn page(notices: &[Notice], now: i64) -> Page {
    let mut out = Page::default();
    for n in notices {
        match n.kind {
            Kind::Question if n.state == State::Open => out.questions.push(n.clone()),
            Kind::Finished
                if now.saturating_sub(n.at) <= FINISHED_ON_PAGE_SECONDS
                    && n.state != State::Closed =>
            {
                if n.whose == Whose::Owner {
                    out.finished.push(n.clone())
                } else {
                    out.other.push(n.clone())
                }
            }
            _ => {}
        }
    }
    out.questions.sort_by_key(|n| n.at);
    out.finished.sort_by_key(|n| std::cmp::Reverse(n.at));
    out.other.sort_by_key(|n| std::cmp::Reverse(n.at));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: &str, kind: Kind, whose: Whose, at: i64, state: State) -> Notice {
        Notice {
            id: id.into(),
            kind,
            session: "s".into(),
            title: "t".into(),
            text: "x".into(),
            address: "/".into(),
            at,
            state,
            whose,
            project: None,
            ring_at: None,
            options: vec![],
            chosen: None,
        }
    }

    #[test]
    fn page_table() {
        let day = FINISHED_ON_PAGE_SECONDS;
        let now = 10 * day;
        let notices = [
            n("q-old", Kind::Question, Whose::Agent, 5, State::Open),
            n("q-new", Kind::Question, Whose::Owner, now - 1, State::Open),
            n(
                "q-answered",
                Kind::Question,
                Whose::Owner,
                now - 1,
                State::Answered,
            ),
            n(
                "f-today",
                Kind::Finished,
                Whose::Owner,
                now - 60,
                State::Open,
            ),
            n(
                "f-chosen",
                Kind::Finished,
                Whose::Owner,
                now - 30,
                State::Answered,
            ),
            n(
                "f-yesterday",
                Kind::Finished,
                Whose::Owner,
                now - day - 1,
                State::Open,
            ),
            n(
                "f-unknown",
                Kind::Finished,
                Whose::Unknown,
                now - 60,
                State::Open,
            ),
            n(
                "f-not-mine",
                Kind::Finished,
                Whose::Unknown,
                now - 60,
                State::Closed,
            ),
        ];
        let got = page(&notices, now);
        let ids = |v: &[Notice]| v.iter().map(|n| n.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&got.questions), ["q-old", "q-new"]);
        assert_eq!(ids(&got.finished), ["f-chosen", "f-today"]);
        assert_eq!(ids(&got.other), ["f-unknown"]);
    }
}
