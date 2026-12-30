//! Pure: which skills a tool call opens, and what the openings of all chats add up to.
use super::Project;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A chat that opened more than this many skills was a review of the skills, not work.
const REVIEW: usize = 12;
const FILE: &str = "skill.md";

/// A chat opened a skill.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Opened {
    pub skill: String,
    pub chat: String,
    pub project: Option<String>,
    pub at: i64,
}

#[derive(Default)]
pub(super) struct Use {
    pub chats: BTreeSet<String>,
    pub projects: BTreeSet<String>,
    pub outside: bool,
    pub last: i64,
}

pub(super) struct Used {
    pub skills: BTreeMap<String, Use>,
    pub reviews: usize,
}

pub(super) fn chats(opened: &[Opened]) -> usize {
    opened.iter().map(|one| &one.chat).collect::<BTreeSet<_>>().len()
}

pub(super) fn count(opened: &[Opened]) -> Used {
    let mut per_chat: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for one in opened {
        per_chat.entry(&one.chat).or_default().insert(&one.skill);
    }
    let review = |chat: &str| per_chat.get(chat).is_some_and(|skills| skills.len() > REVIEW);
    let mut skills: BTreeMap<String, Use> = BTreeMap::new();
    for one in opened.iter().filter(|one| !review(&one.chat)) {
        let used = skills.entry(one.skill.clone()).or_default();
        used.chats.insert(one.chat.clone());
        used.outside |= one.project.is_none();
        used.projects.extend(one.project.clone());
        used.last = used.last.max(one.at);
    }
    Used { skills, reviews: per_chat.keys().filter(|chat| review(chat)).count() }
}

/// The skills one call opens: through the skill tool by name, or by reading SKILL.md, also
/// inside a shell command. Never from a result or from prose, those are not passed here.
pub(super) fn skills_opened(tool: &str, input: &Value, names: &BTreeSet<String>) -> BTreeSet<String> {
    let by_name = ["skill", "use_skill"].contains(&tool.to_lowercase().as_str());
    let mut texts = Vec::new();
    collect(input, &mut texts);
    texts
        .into_iter()
        .flat_map(|text| paths(text).into_iter().chain(by_name.then(|| text.to_owned())))
        .filter(|name| names.contains(name))
        .collect()
}

fn collect<'a>(value: &'a Value, into: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => into.push(text),
        Value::Array(items) => items.iter().for_each(|item| collect(item, into)),
        Value::Object(map) => map.values().for_each(|item| collect(item, into)),
        _ => {}
    }
}

/// `alpha` of every `/alpha/SKILL.md` in the text.
fn paths(text: &str) -> Vec<String> {
    let slash = |c: char| c == '/' || c == '\\';
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let low = text.to_ascii_lowercase();
    low.match_indices(FILE)
        .filter_map(|(at, _)| {
            let mut after = text[at + FILE.len()..].chars();
            let goes_on = match after.next() {
                Some('.') => after.next().is_some_and(word),
                Some(c) => word(c) || c == '-',
                None => false,
            };
            let folder = text[..at].strip_suffix(slash).filter(|_| !goes_on)?;
            let start = folder.rfind(slash)? + 1;
            Some(folder[start..].to_owned())
        })
        .collect()
}

/// The innermost project that the folder lies in.
pub(super) fn project_of(folder: &str, projects: &[Project]) -> Option<String> {
    projects
        .iter()
        .map(|project| project.folder.trim_end_matches('/'))
        .filter(|root| folder.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
        .max_by_key(|root| root.len())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names() -> BTreeSet<String> {
        ["alpha", "beta"].map(str::to_owned).into()
    }

    fn opens(tool: &str, input: Value) -> Vec<String> {
        skills_opened(tool, &input, &names()).into_iter().collect()
    }

    #[test]
    fn the_skill_tool_opens_by_name_and_other_tools_by_path() {
        assert_eq!(opens("skill", json!({"id": "alpha"})), ["alpha"]);
        assert_eq!(opens("exec", json!({"command": ["cat", "/skills/beta/SKILL.md"]})), ["beta"]);
        assert!(opens("exec", json!("alpha is useful")).is_empty());
        assert!(opens("skill", json!({"id": "gamma"})).is_empty());
    }

    #[test]
    fn a_path_inside_a_shell_command_counts() {
        for tail in ["`,max:900})", "'", "\\\" && ls", " | head -40", "\\nrg -n x", ")", ";", ""] {
            assert_eq!(opens("exec", json!(format!("exec({{cmd:`cat ~/.agents/skills/alpha/SKILL.md{tail}"))), ["alpha"], "{tail}");
        }
        assert!(opens("exec", json!("cat skills/alpha/SKILL.md.bak skills/$i/SKILL.md alpha/SKILL.md")).is_empty());
    }

    #[test]
    fn a_folder_belongs_to_the_innermost_project() {
        let projects = ["/work", "/work/shop/"].map(|folder| Project { name: "x".into(), folder: folder.into() });
        assert_eq!(project_of("/work/shop/sub", &projects).as_deref(), Some("/work/shop"));
        assert_eq!(project_of("/work/shopping", &projects).as_deref(), Some("/work"));
        assert_eq!(project_of("/tmp", &projects), None);
    }

    #[test]
    fn a_review_of_all_skills_leaves_no_trace_in_the_count() {
        let one = |skill: &str, chat: &str, project: Option<&str>, at| Opened { skill: skill.into(), chat: chat.into(), project: project.map(str::to_owned), at };
        let mut opened: Vec<_> = (0..12).map(|n| one(&format!("s{n}"), "review", Some("/a"), 9)).collect();
        opened.extend([one("alpha", "review", None, 9), one("alpha", "work", Some("/b"), 5), one("alpha", "work", Some("/b"), 7)]);
        let used = count(&opened);
        let alpha = &used.skills["alpha"];
        assert_eq!((alpha.chats.len(), alpha.projects.len(), alpha.outside, alpha.last), (1, 1, false, 7));
        assert_eq!((used.reviews, used.skills.len(), chats(&opened)), (1, 1, 2));
    }
}
