use super::*;

const BASE: &str = "settings unmodified\n";

fn render(text: &str, name: &str, rule: &Rule) -> Result<String> {
    Ok(format!("{text}{name} {rule:?}\n"))
}

struct Fixture {
    _tmp: tempfile::TempDir,
    global: PathBuf,
    project: PathBuf,
    local: PathBuf,
    source: PathBuf,
    target: PathBuf,
    store: Store,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let global = root.join("home");
        let project = root.join("project");
        let local = project.join("settings");
        let source = root.join("store");
        let target = project.join(".agents/skills/note");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&source).unwrap();
        fs::write(source.join("SKILL.md"), b"sentinel").unwrap();
        fs::write(source.join("asset"), [0, 123, 255]).unwrap();
        fs::write(&global, BASE).unwrap();
        let store = Store::new(&root, &global);
        Self {
            _tmp: tmp,
            global,
            project,
            local,
            source,
            target,
            store,
        }
    }

    fn policy(&self, copy: bool) -> Result<Policy> {
        Ok(Policy {
            project: Some(self.project.clone()),
            rules: BTreeMap::from([
                (self.global.clone(), Rule::DenyName),
                (self.local.clone(), Rule::Allow),
            ]),
            copy: if copy {
                Copy::plan(&self.source, &self.target)?
            } else {
                None
            },
        })
    }

    fn only(&self, copy: bool) -> Result<ExtensionReceipt> {
        self.store
            .switch(
                "note",
                Some(&self.project),
                false,
                |_| self.policy(copy),
                render,
            )
            .map(Option::unwrap)
    }

    fn restore(&self) -> ExtensionReceipt {
        self.store
            .switch(
                "note",
                None,
                false,
                |_| panic!("restore does not build"),
                render,
            )
            .unwrap()
            .unwrap()
    }

    fn originals(&self) {
        assert_eq!(fs::read_to_string(&self.global).unwrap(), BASE);
        assert!(!self.local.exists());
        assert!(!self.target.exists());
        assert_eq!(fs::read(self.source.join("asset")).unwrap(), [0, 123, 255]);
    }

    fn managed(&self, copy: bool) {
        assert_eq!(
            fs::read_to_string(&self.global).unwrap(),
            format!("{BASE}note DenyName\n")
        );
        assert_eq!(fs::read_to_string(&self.local).unwrap(), "note Allow\n");
        if copy {
            assert_eq!(fs::read(self.target.join("asset")).unwrap(), [0, 123, 255]);
        } else {
            assert!(!self.target.exists());
        }
    }
}

#[test]
fn plan_replays_active_rules_and_never_adopts_external_config_edits() {
    let a = PathBuf::from("/home/settings");
    let make = |rule| Policy {
        project: None,
        rules: BTreeMap::from([(a.clone(), rule)]),
        copy: None,
    };
    let mut current = BTreeMap::from([(a.clone(), Some(BASE.to_owned()))]);
    let first = plan(
        &Active::default(),
        "a",
        Some(make(Rule::DenyName)),
        &current,
        render,
    )
    .unwrap();
    assert_eq!(first.edits[0].before.as_deref(), Some(BASE));
    current.insert(a.clone(), first.edits[0].after.clone());
    let second = plan(
        &first.next,
        "b",
        Some(make(Rule::DenyName)),
        &current,
        render,
    )
    .unwrap();
    current.insert(a.clone(), second.edits[0].after.clone());
    let remove = plan(&second.next, "a", None, &current, render).unwrap();
    assert_eq!(
        remove.edits[0].after.as_deref(),
        Some("settings unmodified\nb DenyName\n")
    );
    current.insert(a.clone(), Some("foreign edit".into()));
    assert_eq!(
        plan(&second.next, "a", None, &current, render),
        Err("skill_scope_config_changed_meanwhile")
    );
}

#[test]
fn both_paths_recover_after_every_atomic_install_or_undo_step() {
    // Prefix length 0 is a lost process immediately after the journal write.
    // The final prefix is a lost process just before committing the receipt.
    for copy in [false, true] {
        for prefix in 0..=2 + (copy as usize) {
            let f = Fixture::new();
            let active = Active::default();
            let files = [(&f.global, Some(BASE.to_owned())), (&f.local, None)]
                .into_iter()
                .map(|(p, text)| (p.clone(), text))
                .collect();
            let pending = plan(
                &active,
                "note",
                Some(f.policy(copy).unwrap()),
                &files,
                render,
            )
            .unwrap();
            drop(f.store.lock().unwrap());
            f.store
                .save(&Journal {
                    active,
                    pending: Some(pending.clone()),
                })
                .unwrap();
            if let Some(install) = &pending.install
                && prefix > 0
            {
                install.install().unwrap();
            }
            for edit in pending
                .edits
                .iter()
                .take(prefix.saturating_sub(copy as usize))
            {
                apply_edit(edit).unwrap();
            }
            assert!(f.only(copy).unwrap().changed);
            f.managed(copy);
            assert!(!f.only(copy).unwrap().changed);
            let journal = f.store.read().unwrap();
            let files = journal
                .active
                .configs
                .keys()
                .map(|p| (p.clone(), read(p).unwrap()))
                .collect();
            let undo = plan(&journal.active, "note", None, &files, render).unwrap();
            f.store
                .save(&Journal {
                    active: journal.active,
                    pending: Some(undo.clone()),
                })
                .unwrap();
            for edit in undo.edits.iter().take(prefix) {
                apply_edit(edit).unwrap();
            }
            if let Some(retire) = &undo.retire
                && prefix > undo.edits.len()
            {
                retire.retire().unwrap();
            }
            assert!(f.restore().changed);
            f.originals();
            assert!(!f.restore().changed);
        }
    }
}

#[test]
fn foreign_content_is_neither_written_nor_removed() {
    let f = Fixture::new();
    fs::create_dir_all(&f.target).unwrap();
    fs::write(f.target.join("SKILL.md"), b"foreign").unwrap();
    assert_eq!(f.only(true), Err("project_skill_has_other_content"));
    assert_eq!(fs::read(f.target.join("SKILL.md")).unwrap(), b"foreign");
    assert_eq!(fs::read_to_string(&f.global).unwrap(), BASE);
    fs::remove_dir_all(&f.target).unwrap();
    assert!(f.only(true).unwrap().changed);
    fs::write(f.target.join("SKILL.md"), b"edited").unwrap();
    assert_eq!(
        f.restore().error.as_deref(),
        Some("project_skill_edited_copy_kept")
    );
    assert_eq!(fs::read(f.target.join("SKILL.md")).unwrap(), b"edited");
    assert_eq!(fs::read_to_string(&f.global).unwrap(), BASE);
    assert_eq!(fs::read(f.source.join("SKILL.md")).unwrap(), b"sentinel");
}
