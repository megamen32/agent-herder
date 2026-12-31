//! Coverage of the source plan. The explicit inventory is separate from the
//! children: deleting or moving a child must not erase the point it served.

use super::{Channel, Task, task_key, tree};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanPoint {
    /// The point from the plan or specification, in its own words.
    pub text: String,
    /// ID of a descendant item that covers this point, even if already done.
    pub item: Option<String>,
    /// A concrete reason this point will not be done. Blank counts as missing.
    pub not_done_because: Option<String>,
}

pub(super) fn uncovered<'a>(channel: &Channel, task: &'a Task) -> Vec<&'a str> {
    if task.plan_points.is_empty() {
        return vec![];
    }
    let ids: std::collections::BTreeSet<_> = tree::below(channel, task).iter().map(|t| task_key(&t.id)).collect();
    task.plan_points.iter().filter(|point| {
        !point.not_done_because.as_deref().is_some_and(|why| !why.trim().is_empty())
            && !point.item.as_deref().is_some_and(|id| ids.contains(&task_key(id)))
    }).map(|point| point.text.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn coverage_requires_a_descendant_or_a_reason() {
        let c = fold(concat!(
            r#"{"type":"task","id":"p","from":"a","text":"Plan","planPoints":[{"text":"Covered","item":"leaf"},{"text":"Skipped","notDoneBecause":"Replaced"},{"text":"Missing","item":"elsewhere","notDoneBecause":" "}]}"#, "\n",
            r#"{"type":"task","id":"leaf","from":"a","text":"Done","parent":"p","state":"done"}"#, "\n",
            r#"{"type":"task","id":"elsewhere","from":"a","text":"Not in this plan"}"#, "\n",
        ));
        assert_eq!(uncovered(&c, &c.tasks["p"]), vec!["Missing"]);
    }
}
