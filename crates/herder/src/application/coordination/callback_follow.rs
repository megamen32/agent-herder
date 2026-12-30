//! An open shared-list follow is an explicit request for news.
use super::{channel::Channel, channel_store::ChannelStore};
use crate::application::coordination::channel::session::canonical;
use std::{collections::BTreeSet, io};

#[derive(Default)]
pub struct CallbackFollows(BTreeSet<(String, String)>);

impl CallbackFollows {
    pub fn read(store: &ChannelStore) -> io::Result<Self> {
        let mut follows = Self::default();
        for topic in store.topics()? {
            if let Some(path) = store.topic_path(&topic) {
                follows.0.extend(open_pairs(&store.read(&path)?));
            }
        }
        Ok(follows)
    }

    pub fn contains(
        &self,
        parent: &str,
        parent_native: &str,
        child: &str,
        child_native: &str,
    ) -> bool {
        [parent, parent_native].into_iter().any(|parent| {
            [child, child_native]
                .into_iter()
                .any(|child| self.0.contains(&(canonical(parent), canonical(child))))
        })
    }
}

fn open_pairs(channel: &Channel) -> BTreeSet<(String, String)> {
    let address = |member| {
        channel
            .members
            .get(member)
            .and_then(|member| member.session.as_deref())
            .map(canonical)
    };
    let mut pairs = BTreeSet::new();
    for task in channel.tasks.values().filter(|task| task.goal.state.open()) {
        for child in task
            .assignee
            .iter()
            .chain(std::iter::once(&task.goal.from))
            .filter_map(|member| address(member))
        {
            for parent in task.followers.iter().filter_map(|member| address(member)) {
                pairs.insert((parent, child.clone()));
            }
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::super::channel::{Goal, GoalState, Member, Task};
    use super::*;

    #[test]
    fn only_an_open_follow_of_the_child_protects_the_parent() {
        let mut channel = Channel::default();
        for (name, session) in [
            ("worker", "ses_child"),
            ("calling", "https://claude.ai/code/session_parent"),
        ] {
            channel.members.insert(
                name.into(),
                Member {
                    from: name.into(),
                    session: Some(session.into()),
                    ..Member::default()
                },
            );
        }
        channel.tasks.insert(
            "task".into(),
            Task {
                id: "task".into(),
                goal: Goal {
                    from: "calling".into(),
                    ..Goal::default()
                },
                assignee: Some("worker".into()),
                followers: vec!["calling".into()],
                ..Task::default()
            },
        );
        let follows = CallbackFollows(open_pairs(&channel));
        assert!(follows.contains(
            "claude-web:session_parent",
            "session_parent",
            "session:c",
            "ses_child"
        ));
        assert!(!follows.contains("another", "", "session:c", "ses_child"));
        assert!(!follows.contains(
            "claude-web:session_parent",
            "session_parent",
            "session:other",
            "ses_other"
        ));
        channel.tasks.get_mut("task").unwrap().goal.state = GoalState::Done;
        assert!(open_pairs(&channel).is_empty());
    }
}
