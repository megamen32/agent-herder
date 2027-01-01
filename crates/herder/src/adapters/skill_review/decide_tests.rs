use super::*;

const NOW: i64 = 1_800_000_000_000;
const SHOP: &str = "/work/alpha_shop";
const BETA: &str = "/work/beta";

/// Skills by name and description, what each chat opened, and nothing else unless a test sets it.
struct Case {
    request: Request,
    uses: BTreeMap<String, Use>,
    texts: BTreeMap<String, Text>,
    failed: Vec<&'static str>,
    rules: &'static str,
}

fn case(skills: &[(&str, &str)]) -> Case {
    let project = |name: &str, folder: &str| Project { name: name.into(), folder: folder.into() };
    let skill = |(name, description): &(&str, &str)| Skill {
        name: (*name).into(),
        harness: "codex".into(),
        description: Some((*description).into()),
        ..Skill::default()
    };
    let text = |(name, _): &(&str, &str)| ((*name).to_owned(), Text { text: String::new(), changed: NOW - 30 * DAY_MS });
    Case {
        request: Request {
            now: NOW,
            skills: skills.iter().map(skill).collect(),
            projects: vec![project("alpha_shop", SHOP), project("beta", BETA), project("notify", "/work/notify")],
            kept: BTreeMap::new(),
        },
        uses: BTreeMap::new(),
        texts: skills.iter().map(text).collect(),
        failed: Vec::new(),
        rules: "",
    }
}

impl Case {
    /// One chat in each folder; an empty one lies outside every project.
    fn used(mut self, name: &str, folders: &[&str]) -> Self {
        let used = self.uses.entry(name.into()).or_default();
        for folder in folders {
            used.chats.insert(format!("{name}{}", used.chats.len()));
            used.outside |= folder.is_empty();
            used.projects.extend((!folder.is_empty()).then(|| (*folder).to_owned()));
        }
        self
    }

    fn row(&mut self, name: &str) -> &mut Skill {
        self.request.skills.iter_mut().find(|skill| skill.name == name).unwrap()
    }

    fn says(&self, name: &str, text: &str) -> BTreeMap<String, Text> {
        let old = self.texts.iter().map(|(name, text)| (name.clone(), Text { text: text.text.clone(), changed: text.changed }));
        old.chain([(name.to_owned(), Text { text: text.into(), changed: NOW - 30 * DAY_MS })]).collect()
    }

    fn decide(&self) -> (Vec<Proposal>, Vec<Kept>) {
        decide(&Facts { request: &self.request, days: 35, uses: &self.uses, texts: &self.texts, failed: &self.failed, rules: self.rules })
    }

    /// `skills: action project reason`
    fn proposed(&self) -> Vec<String> {
        let line = |one: &Proposal| format!("{}: {:?} {} {}", one.skills.join("+"), one.action, one.project.as_deref().unwrap_or("-"), one.reason);
        self.decide().0.iter().map(line).collect()
    }

    fn kept(&self) -> Vec<String> {
        self.decide().1.into_iter().map(|one| format!("{}: {}", one.name, one.reason)).collect()
    }
}

#[test]
fn a_skill_nobody_opened_goes_off() {
    let case = case(&[("yuan", "Draws tables for a general message to the owner")]);
    assert_eq!(case.proposed(), ["yuan: Off - За 35 дней не понадобился ни разу"]);
}

#[test]
fn use_decides_between_everywhere_and_one_project() {
    let case = case(&[("both", "x"), ("few", "x"), ("one", "x"), ("stray", "x")])
        .used("both", &[SHOP, SHOP, BETA])
        .used("few", &[SHOP, SHOP])
        .used("one", &[SHOP, SHOP, SHOP])
        .used("stray", &[SHOP, SHOP, SHOP, ""]);
    assert_eq!(case.proposed(), ["one: Project /work/alpha_shop Открывали только в alpha_shop, 3 чата"]);
    assert_eq!(case.kept(), ["both: Открывали в нескольких проектах", "few: Открывали, 2 чата", "stray: Открывали, 4 чата"]);
}

#[test]
fn an_unused_skill_that_names_one_project_goes_there() {
    let case = case(&[("alpha-shop-reports", "Monthly numbers"), ("prices", "Compares prices for beta"), ("two", "From beta to alpha shop")]);
    let proposed = case.proposed();
    assert!(proposed.iter().any(|line| line.starts_with("alpha-shop-reports: Project /work/alpha_shop")), "{proposed:?}");
    assert!(proposed.iter().any(|line| line.starts_with("prices: Project /work/beta")), "{proposed:?}");
    assert!(proposed.iter().any(|line| line.starts_with("two: Off")), "{proposed:?}");
}

#[test]
fn a_project_is_no_clue_when_only_the_text_or_a_skill_bears_its_name() {
    let mut one = case(&[("news", "Send news with notify."), ("notify", "x"), ("paint", "Paints")]).used("notify", &["", ""]);
    one.texts = one.says("paint", "see beta");
    assert_eq!(one.proposed().iter().filter(|line| line.contains(": Off")).count(), 2);
    assert!(case(&[("news", "Send news with notify.")]).proposed()[0].contains("/work/notify"));
}

#[test]
fn a_project_named_after_a_harness_is_no_clue() {
    for harness in ["opencode", "zcode", "qoder", "fast-agent", "deepseek", "minimax-code", "browser-chat"] {
        let description = format!("Configure {harness} access to Chrome.");
        let mut case = case(&[("stack", description.as_str())]);
        case.request.projects.push(Project { name: harness.into(), folder: format!("/work/{harness}") });
        assert!(case.proposed()[0].starts_with("stack: Off"), "{harness}: {:?}", case.proposed());
    }
}

#[test]
fn skills_made_for_another_program_go_off() {
    let case = case(&[("hermes-cron", "Watchers"), ("morning", "Brief for the Claude app"), ("review", "Asks Claude for a second look")]);
    let ends: Vec<_> = case.proposed().iter().map(|line| line.split(" - ").nth(1).unwrap().to_owned()).collect();
    assert_eq!(ends, ["Сделан для Hermes", "Сделан для приложения Claude", "За 35 дней не понадобился ни разу"]);
}

#[test]
fn what_is_kept_although_nobody_opened_it() {
    let mut case = case(&[
        ("blank", " "), ("called", "x"), ("caller", "x"), ("fresh", "x"), ("gone", "x"), ("in-rules", "x"),
        ("outbound", "Approval of a message to people"), ("said", "x"), ("unread", "x"), ("white-release", "Ships it"),
    ])
    .used("caller", &[BETA]);
    case.rules = "Skill `in-rules`.";
    case.request.kept = [("said".to_owned(), NOW + DAY_MS)].into();
    case.row("gone").enabled = Some(false);
    case.texts = case.says("caller", "then open `called`");
    case.texts.remove("unread");
    case.texts.get_mut("fresh").unwrap().changed = NOW - 13 * DAY_MS;
    assert_eq!(case.proposed(), [""; 0]);
    assert_eq!(case.kept().len(), 10);
}

#[test]
fn a_word_in_passing_does_not_keep_a_skill() {
    let mut case = case(&[("caller", "x"), ("docs", "Writes documents")]).used("caller", &[BETA]);
    case.rules = "read the docs";
    case.texts = case.says("caller", "see docs");
    assert_eq!(case.proposed().len(), 1);
}

#[test]
fn unread_chats_hold_back_only_the_skills_of_that_harness() {
    let mut case = case(&[("here", "x"), ("there", "x")]);
    case.row("there").harness = "opencode".into();
    case.failed = vec!["opencode"];
    assert_eq!(case.proposed().len(), 1);
    assert_eq!(case.kept(), ["there: Чаты не прочитаны, решать не по чему"]);
}

#[test]
fn a_pack_is_one_proposal_only_when_all_agree() {
    let pack = |mut case: Case| {
        case.request.skills.iter_mut().for_each(|skill| skill.pack = Some("p".into()));
        case.proposed().iter().map(|line| line.split(':').next().unwrap().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(pack(case(&[("p-a", "x"), ("p-b", "x")])), ["p-a+p-b"]);
    assert_eq!(pack(case(&[("p-a", "x"), ("p-b", "x"), ("p-c", "x")]).used("p-c", &[BETA])), ["p-a", "p-b"]);
}

#[test]
fn a_skill_of_two_harnesses_is_one_and_on_when_on_anywhere() {
    let mut case = case(&[("s", "x"), ("s", "x")]);
    case.request.skills[0].enabled = Some(false);
    assert_eq!(case.proposed().len(), 1);
    case.request.skills[1].enabled = Some(false);
    assert_eq!(case.kept(), ["s: Уже выключен"]);
}

#[test]
fn an_id_stays_the_same_until_the_proposal_changes() {
    let id = |skill: &str, project| stable_id(&[skill.to_owned()], &Do::Project, project);
    assert_eq!(id("a", Some(BETA)), id("a", Some(BETA)));
    assert_ne!(id("a", Some(BETA)), id("a", Some(SHOP)));
    assert_ne!(id("a", Some(BETA)), id("b", Some(BETA)));
    assert_eq!(id("a", None).len(), 16);
}

#[test]
fn russian_counts() {
    let words: Vec<_> = [1, 3, 5, 11, 21, 112].into_iter().map(chats_text).collect();
    assert_eq!(words, ["1 чат", "3 чата", "5 чатов", "11 чатов", "21 чат", "112 чатов"]);
}
