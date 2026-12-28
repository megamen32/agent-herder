//! Work that was started and not finished, as every harness reports it: an open
//! goal or open to-do items. Only decisions live here; the adapters read the stores.
//! Nothing in this module can resume a session.
use serde::Serialize;

const GOAL_CHARS: usize = 400;
const ITEM_CHARS: usize = 160;
const SHOWN_ITEMS: usize = 5;

/// Why the work counts as unfinished.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The goal is still open in the harness.
    Active,
    Paused,
    Blocked,
    /// A quota or a token budget ended the work.
    Limited,
    /// The run stopped before its end.
    Stopped,
    /// No goal, only open to-do items.
    OpenItems,
}

/// The state of a goal by the name its harness stores. A finished or cancelled goal
/// yields nothing; an unknown name counts as open, so no work silently disappears.
pub fn goal_state(status: &str) -> Option<State> {
    match status {
        "complete" | "completed" | "done" | "cancelled" | "canceled" | "cleared" => None,
        "paused" => Some(State::Paused),
        "blocked" => Some(State::Blocked),
        "usage_limited" | "budget_limited" => Some(State::Limited),
        _ => Some(State::Active),
    }
}

/// One to-do item as a store keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Todo {
    pub text: String,
    pub status: String,
}

/// One session with the evidence its harness holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub moved_at_ms: i64,
    /// The goal text and the state that `goal_state` gave.
    pub goal: Option<(String, State)>,
    pub todos: Vec<Todo>,
}

/// One row of the screen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unfinished {
    pub harness: String,
    pub id: String,
    pub title: String,
    pub goal: Option<String>,
    pub state: State,
    pub cwd: Option<String>,
    pub project: Option<String>,
    /// The checkout around `cwd`, when the reader found one.
    pub root: Option<String>,
    pub moved_at_ms: i64,
    /// The first open items; `open_count` counts all of them.
    pub remaining: Vec<String>,
    pub open_count: usize,
    pub done_count: usize,
}

/// One line of at most `limit` characters.
pub fn clip(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= limit {
        return line;
    }
    let head: String = line.chars().take(limit.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

/// The project of a session is the last name of its folder.
pub fn project(cwd: &str) -> Option<String> {
    cwd.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn is_open(todo: &Todo) -> bool {
    !matches!(
        todo.status.as_str(),
        "completed" | "complete" | "done" | "cancelled" | "canceled"
    )
}

fn is_done(todo: &Todo) -> bool {
    matches!(todo.status.as_str(), "completed" | "complete" | "done")
}

/// The row of a session, or nothing when neither a goal nor an item is open.
pub fn row(harness: &str, evidence: Evidence) -> Option<Unfinished> {
    let open: Vec<&Todo> = evidence.todos.iter().filter(|t| is_open(t)).collect();
    let state = match &evidence.goal {
        Some((_, state)) => *state,
        None if !open.is_empty() => State::OpenItems,
        None => return None,
    };
    let goal = evidence
        .goal
        .as_ref()
        .map(|(text, _)| clip(text, GOAL_CHARS))
        .filter(|text| !text.is_empty());
    let title = clip(&evidence.title, ITEM_CHARS);
    Some(Unfinished {
        harness: harness.to_owned(),
        title: if title.is_empty() { clip(&evidence.id, ITEM_CHARS) } else { title },
        goal,
        state,
        project: evidence.cwd.as_deref().and_then(project),
        root: None,
        moved_at_ms: evidence.moved_at_ms,
        remaining: open
            .iter()
            .take(SHOWN_ITEMS)
            .map(|t| clip(&t.text, ITEM_CHARS))
            .collect(),
        open_count: open.len(),
        done_count: evidence.todos.iter().filter(|t| is_done(t)).count(),
        cwd: evidence.cwd,
        id: evidence.id,
    })
}

/// Joins the evidence of one session that a harness keeps in two places: the goal of
/// either side, all items, and the latest movement. The order of first sight stays.
pub fn join(parts: impl IntoIterator<Item = Evidence>) -> Vec<Evidence> {
    let mut joined: Vec<Evidence> = Vec::new();
    let mut index = std::collections::HashMap::new();
    for part in parts {
        let at = *index.entry(part.id.clone()).or_insert(joined.len());
        let Some(seen) = joined.get_mut(at) else {
            joined.push(part);
            continue;
        };
        seen.goal = seen.goal.take().or(part.goal);
        seen.cwd = seen.cwd.take().or(part.cwd);
        if seen.title.is_empty() {
            seen.title = part.title;
        }
        seen.moved_at_ms = seen.moved_at_ms.max(part.moved_at_ms);
        seen.todos.extend(part.todos);
    }
    joined
}

/// The rows of every harness, the latest movement first.
pub fn newest_first(mut rows: Vec<Unfinished>) -> Vec<Unfinished> {
    rows.sort_by(|a, b| {
        b.moved_at_ms
            .cmp(&a.moved_at_ms)
            .then_with(|| (&a.harness, &a.id).cmp(&(&b.harness, &b.id)))
    });
    rows
}

/// The last good rows of each harness and when they were read.
pub type Good = std::collections::HashMap<&'static str, (i64, Vec<Unfinished>)>;

/// A harness that could not be read; its last good rows stay in the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failed {
    pub harness: &'static str,
    pub error: &'static str,
    /// When the rows that are still shown were read; none were seen without it.
    pub last_read_at_ms: Option<i64>,
}

/// The work every harness holds, the latest movement first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub rows: Vec<Unfinished>,
    pub failed: Vec<Failed>,
}

/// Takes the good reads and names the failed ones; a failed harness shows its last good rows.
pub fn settle(
    good: &mut Good,
    reads: Vec<(&'static str, Result<Vec<Unfinished>, &'static str>)>,
    now_ms: i64,
) -> Vec<Failed> {
    let mut failed = Vec::new();
    for (harness, read) in reads {
        match read {
            Ok(rows) => {
                good.insert(harness, (now_ms, rows));
            }
            Err(error) => failed.push(Failed {
                harness,
                error,
                last_read_at_ms: good.get(harness).map(|(at, _)| *at),
            }),
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(text: &str, status: &str) -> Todo {
        Todo { text: text.into(), status: status.into() }
    }

    #[test]
    fn a_goal_is_open_unless_it_is_finished_or_cancelled() {
        for (status, expected) in [
            ("active", Some(State::Active)),
            ("paused", Some(State::Paused)),
            ("blocked", Some(State::Blocked)),
            ("usage_limited", Some(State::Limited)),
            ("budget_limited", Some(State::Limited)),
            ("something new", Some(State::Active)),
            ("complete", None),
            ("done", None),
            ("cancelled", None),
        ] {
            assert_eq!(goal_state(status), expected, "{status}");
        }
    }

    #[test]
    fn a_session_without_open_work_is_not_listed() {
        for todos in [vec![], vec![todo("a", "completed"), todo("b", "cancelled")]] {
            let evidence = Evidence { id: "s".into(), todos, ..Evidence::default() };
            assert_eq!(row("h", evidence), None);
        }
    }

    #[test]
    fn a_row_shows_the_first_open_items_and_counts_all() {
        let mut todos: Vec<Todo> = (0..7).map(|n| todo(&format!("item {n}"), "pending")).collect();
        todos.push(todo("ready", "completed"));
        todos.push(todo("dropped", "cancelled"));
        let shown = row(
            "h",
            Evidence {
                id: "s".into(),
                cwd: Some("/work/shop/".into()),
                moved_at_ms: 5,
                todos,
                ..Evidence::default()
            },
        )
        .unwrap();
        assert_eq!(shown.state, State::OpenItems);
        assert_eq!(shown.title, "s");
        assert_eq!(shown.project.as_deref(), Some("shop"));
        assert_eq!(shown.remaining.len(), SHOWN_ITEMS);
        assert_eq!((shown.open_count, shown.done_count), (7, 1));
    }

    #[test]
    fn the_state_of_the_goal_wins_over_the_items() {
        let shown = row(
            "h",
            Evidence {
                id: "s".into(),
                goal: Some(("ship\n it".into(), State::Blocked)),
                todos: vec![todo("a", "in_progress")],
                ..Evidence::default()
            },
        )
        .unwrap();
        assert_eq!((shown.goal.as_deref(), shown.state), (Some("ship it"), State::Blocked));
    }

    #[test]
    fn clip_counts_characters_and_keeps_one_line() {
        for (text, limit, expected) in [
            ("a\n  b", 9, "a b"),
            ("цель", 4, "цель"),
            ("цели дня", 6, "цели…"),
        ] {
            assert_eq!(clip(text, limit), expected);
        }
    }

    #[test]
    fn project_is_the_last_folder_name() {
        for (cwd, expected) in [("/a/b", Some("b")), ("/a/b/", Some("b")), ("/", None), ("", None)] {
            assert_eq!(project(cwd).as_deref(), expected, "{cwd}");
        }
    }

    #[test]
    fn join_merges_one_session_from_two_stores() {
        let goal = Evidence {
            id: "s".into(),
            title: "t".into(),
            moved_at_ms: 1,
            goal: Some(("g".into(), State::Paused)),
            ..Evidence::default()
        };
        let items = Evidence {
            id: "s".into(),
            moved_at_ms: 3,
            todos: vec![todo("a", "pending")],
            ..Evidence::default()
        };
        let other = Evidence { id: "o".into(), ..Evidence::default() };
        let joined = join([goal, other, items]);
        assert_eq!(joined.len(), 2);
        assert_eq!((joined[0].moved_at_ms, joined[0].todos.len()), (3, 1));
        assert!(joined[0].goal.is_some());
    }

    #[test]
    fn the_latest_movement_comes_first() {
        let at = |id: &str, moved_at_ms| {
            let todos = vec![todo("a", "pending")];
            row("h", Evidence { id: id.into(), moved_at_ms, todos, ..Evidence::default() }).unwrap()
        };
        let ids: Vec<String> = newest_first(vec![at("b", 1), at("c", 2), at("a", 1)])
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["c", "a", "b"]);
    }
}
