//! Pure rules: what the use of a skill in the chats says about where it should be.
use super::{DAY_MS, Project, Request, Skill, read::Text, uses::Use};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const FRESH_DAYS: i64 = 14;
const RARE: [&str; 4] = ["release", "deploy", "operate", "rollout"];
/// Descriptions name these to say where a skill runs, so a project of such a name says nothing.
const HARNESSES: [&str; 12] = [
    "opencode", "codex", "claude", "hermes", "openchamber", "chatgpt",
    "zcode", "qoder", "fast-agent", "deepseek", "minimax-code", "browser-chat",
];
const CLAUDE_APP: [&str; 6] = ["claude app", "claude desktop", "claude in chrome", "mcp__claude", "mcp__remote-devices", "mcp__computer-use"];

pub(super) struct Facts<'a> {
    pub request: &'a Request,
    pub days: i64,
    pub uses: &'a BTreeMap<String, Use>,
    pub texts: &'a BTreeMap<String, Text>,
    /// Harnesses whose chats could not be read.
    pub failed: &'a [&'static str],
    /// The common rules of all agents.
    pub rules: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Do {
    Off,
    Project,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub id: String,
    pub skills: Vec<String>,
    #[serde(rename = "do")]
    pub action: Do,
    pub project: Option<String>,
    pub chats: usize,
    pub last_used_ms: i64,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct Kept {
    pub name: String,
    pub reason: String,
}

#[derive(Clone, PartialEq)]
enum Verdict {
    Keep,
    Off,
    Project(String),
}

/// One skill per name; it is on when it is on in any harness.
struct One<'a> {
    skill: &'a Skill,
    harnesses: BTreeSet<&'a str>,
    on: bool,
}

struct Judged<'a> {
    one: One<'a>,
    verdict: Verdict,
    reason: String,
}

pub(super) fn decide(facts: &Facts) -> (Vec<Proposal>, Vec<Kept>) {
    let skills = merged(&facts.request.skills);
    let names: BTreeSet<&str> = skills.keys().copied().collect();
    let needed = needed(facts, &names);
    let judged: Vec<_> = skills
        .into_values()
        .map(|one| {
            let (verdict, reason) = judge(&one, facts, &names, &needed);
            Judged { one, verdict, reason }
        })
        .collect();
    let kept = judged
        .iter()
        .filter(|one| one.verdict == Verdict::Keep)
        .map(|one| Kept { name: one.one.skill.name.clone(), reason: one.reason.clone() })
        .collect();
    (proposals(&judged, facts.uses), kept)
}

fn merged(rows: &[Skill]) -> BTreeMap<&str, One<'_>> {
    let mut out: BTreeMap<&str, One> = BTreeMap::new();
    for row in rows {
        let one = out.entry(&row.name).or_insert(One { skill: row, harnesses: BTreeSet::new(), on: false });
        one.harnesses.insert(&row.harness);
        one.on |= row.enabled != Some(false);
    }
    out
}

/// Skills that the common rules or a used skill send the reader to: `name` in backticks or
/// name/SKILL.md, not a word in passing.
fn needed<'a>(facts: &Facts, names: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
    let used = facts.texts.iter().filter(|(name, _)| facts.uses.contains_key(*name)).map(|(_, text)| text.text.as_str());
    let texts: Vec<&str> = used.collect();
    let sent = |name: &str| {
        let (ticks, file) = (format!("`{name}`"), format!("/{name}/SKILL.md"));
        facts.rules.contains(&ticks) || texts.iter().any(|text| text.contains(&ticks) || text.contains(&file))
    };
    names.iter().copied().filter(|name| sent(name)).collect()
}

/// The first rule that fits decides.
fn judge(one: &One, facts: &Facts, names: &BTreeSet<&str>, needed: &BTreeSet<&str>) -> (Verdict, String) {
    let name = one.skill.name.as_str();
    let keep = |why: &str| (Verdict::Keep, why.to_owned());
    let now = facts.request.now;
    if !one.on {
        return keep("Уже выключен");
    }
    if facts.request.kept.get(name).is_some_and(|until| *until > now) {
        return keep("Вы просили не предлагать");
    }
    let nobody = Use::default();
    let used = facts.uses.get(name).unwrap_or(&nobody);
    if used.projects.len() > 1 {
        return keep("Открывали в нескольких проектах");
    }
    if one.harnesses.iter().any(|harness| facts.failed.contains(harness)) {
        return keep("Чаты не прочитаны, решать не по чему");
    }
    let chats = chats_text(used.chats.len());
    match used.projects.first() {
        Some(folder) if used.chats.len() > 2 && !used.outside => {
            let project = folder.rsplit('/').next().unwrap_or(folder);
            return (Verdict::Project(folder.clone()), format!("Открывали только в {project}, {chats}"));
        }
        _ if !used.chats.is_empty() => return keep(&format!("Открывали, {chats}")),
        _ => {}
    }
    let description = one.skill.description.as_deref().unwrap_or_default().trim();
    let Some(text) = facts.texts.get(name).filter(|_| !description.is_empty()) else {
        return keep("По тексту не понять, для чего он");
    };
    if text.changed > now - FRESH_DAYS * DAY_MS {
        return keep("Новый или недавно изменён");
    }
    if needed.contains(name) {
        return keep("Назван в общих правилах или в нужном скилле");
    }
    if about_messages(description) {
        return keep("Правило о сообщениях людям");
    }
    if let Some(other) = made_for(name, description) {
        return (Verdict::Off, format!("Сделан для {other}"));
    }
    if let Some(project) = project_named(name, description, &facts.request.projects, names) {
        return (Verdict::Project(project.folder.clone()), format!("Не открывали, но по описанию он для {}", project.name));
    }
    if RARE.iter().any(|word| name.to_lowercase().contains(word)) {
        return keep("Нужен редко: выпуск или обслуживание");
    }
    (Verdict::Off, format!("За {} дней не понадобился ни разу", facts.days))
}

fn about_messages(description: &str) -> bool {
    let low = description.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| low.contains(word));
    has(&["message", "сообщен"]) && has(&["approv", "to people", "real person", "соглас", "людям"])
}

fn made_for(name: &str, description: &str) -> Option<&'static str> {
    let head = format!("{name} {description}").to_lowercase();
    let hermes = head.split(|c: char| !c.is_alphanumeric()).any(|word| word == "hermes");
    match CLAUDE_APP.iter().any(|sign| head.contains(sign)) {
        true => Some("приложения Claude"),
        false => hermes.then_some("Hermes"),
    }
}

/// The one project that the skill's name or description speaks of. A project whose name is
/// also a skill's or a harness's says nothing.
fn project_named<'a>(name: &str, description: &str, projects: &'a [Project], skills: &BTreeSet<&str>) -> Option<&'a Project> {
    let head = format!("{name} {description}");
    let begins = |project: &str| one_dash(name).strip_prefix(&one_dash(project)).is_some_and(|rest| rest.starts_with('-'));
    let mut found = projects.iter().filter(|project| {
        project.name.chars().count() > 3 && !skills.contains(project.name.as_str()) && !HARNESSES.contains(&one_dash(&project.name).as_str()) && (names_word(&head, &project.name) || begins(&project.name))
    });
    found.next().filter(|_| found.next().is_none())
}

/// `video_watching`, `video-watching` and `video watching` are one name.
fn one_dash(text: &str) -> String {
    text.chars().map(|c| if c == '_' || c == ' ' { '-' } else { c.to_ascii_lowercase() }).collect()
}

/// The whole name stands in the text, not a part of a longer one.
fn names_word(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let (low, name) = (one_dash(text), one_dash(name));
    // one_dash changes ASCII only, so positions in both texts are the same.
    low.match_indices(&name).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(|c| word(c) || c == '.') && !text[at + name.len()..].chars().next().is_some_and(word)
    })
}

/// One proposal per skill; a pack is one when all its skills got the same verdict.
fn proposals(judged: &[Judged], uses: &BTreeMap<String, Use>) -> Vec<Proposal> {
    let mut packs: BTreeMap<(&str, &str), Vec<&Judged>> = BTreeMap::new();
    for one in judged {
        let name = one.one.skill.name.as_str();
        packs.entry(one.one.skill.pack.as_deref().map_or(("", name), |pack| (pack, ""))).or_default().push(one);
    }
    let mut out: Vec<_> = packs
        .values()
        .flat_map(|pack| match pack.iter().all(|one| one.verdict == pack[0].verdict) {
            true => vec![pack.clone()],
            false => pack.iter().map(|one| vec![*one]).collect(),
        })
        .filter_map(|part| proposal(&part, uses))
        .collect();
    out.sort_by(|a, b| (&a.action, &a.project, &a.skills).cmp(&(&b.action, &b.project, &b.skills)));
    out
}

fn proposal(part: &[&Judged], uses: &BTreeMap<String, Use>) -> Option<Proposal> {
    let (action, project) = match &part[0].verdict {
        Verdict::Keep => return None,
        Verdict::Off => (Do::Off, None),
        Verdict::Project(folder) => (Do::Project, Some(folder.clone())),
    };
    let skills: Vec<_> = part.iter().map(|one| one.one.skill.name.clone()).collect();
    let used: Vec<_> = skills.iter().filter_map(|name| uses.get(name)).collect();
    let chats = used.iter().flat_map(|used| &used.chats).collect::<BTreeSet<_>>().len();
    let same = part.iter().all(|one| one.reason == part[0].reason);
    let reason = if same { part[0].reason.clone() } else { format!("Весь набор: {}", chats_text(chats)) };
    let id = stable_id(&skills, &action, project.as_deref());
    let last_used_ms = used.iter().map(|used| used.last).max().unwrap_or(0);
    Some(Proposal { id, skills, action, project, chats, last_used_ms, reason })
}

/// The same proposal keeps its id from run to run.
fn stable_id(skills: &[String], action: &Do, project: Option<&str>) -> String {
    let raw = serde_json::json!([skills, action, project]).to_string();
    Sha256::digest(raw.as_bytes()).iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

fn chats_text(n: usize) -> String {
    let word = match (n % 100, n % 10) {
        (11..=14, _) => "чатов",
        (_, 1) => "чат",
        (_, 2..=4) => "чата",
        _ => "чатов",
    };
    format!("{n} {word}")
}

#[cfg(test)]
#[path = "decide_tests.rs"]
mod tests;
