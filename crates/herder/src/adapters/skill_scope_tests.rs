use super::*;
use std::fs;

const BASE: &str = "settings unmodified\n";

const EDITOR: Editor = Editor { capture, render };

fn capture(text: &str, name: &str, _: &Rule) -> Result<Entries> {
    Ok(serde_json::json!(text
        .lines()
        .filter(|line| line.starts_with(&format!("{name} ")))
        .collect::<Vec<_>>()))
}

fn render(text: &str, name: &str, rule: &Rule, patch: Patch<'_>) -> Result<String> {
    let own = format!("{name} ");
    let mut lines: Vec<_> = text
        .lines()
        .filter(|line| !line.starts_with(&own))
        .map(str::to_owned)
        .collect();
    match patch {
        Patch::Apply => lines.push(format!("{name} {rule:?}")),
        Patch::Restore(former) => {
            lines.extend(serde_json::from_value::<Vec<String>>(former.clone()).unwrap())
        }
        Patch::Enable => return Ok(text.to_owned()),
    }
    Ok(lines.into_iter().map(|line| format!("{line}\n")).collect())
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
        self.store.switch(
            "note",
            Some(&self.project),
            false,
            || self.policy(copy),
            EDITOR,
        )
    }

    fn restore(&self) -> ExtensionReceipt {
        self.store
            .switch(
                "note",
                None,
                false,
                || panic!("restore does not build"),
                EDITOR,
            )
            .unwrap()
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
fn plans_restore_only_the_former_entry_into_the_latest_text() {
    let path = PathBuf::from("/home/settings");
    let policy = Policy {
        project: Some(PathBuf::from("/project")),
        rules: BTreeMap::from([(path.clone(), Rule::DenyName)]),
        copy: None,
    };
    let original = format!("{BASE}a former\n");
    let installed = plan(
        &path,
        "a",
        None,
        Some(policy),
        &BTreeMap::from([(path.clone(), Some(original.clone()))]),
        EDITOR,
    )
    .unwrap();
    assert_eq!(
        installed.edits[0].render(&original, "a", EDITOR).unwrap(),
        format!("{BASE}a DenyName\n"),
    );
    let live = "a DenyName\nb DenyName\nexternal setting\n";
    let undo = plan(
        &path,
        "a",
        installed.next.as_ref(),
        None,
        &BTreeMap::from([(path.clone(), Some(live.to_owned()))]),
        EDITOR,
    )
    .unwrap();
    // Pending replay does not require the last output to still be present.
    let live = "b DenyName\nexternal setting\nnewer edit\n";
    assert_eq!(
        undo.edits[0].render(live, "a", EDITOR).unwrap(),
        format!("{live}a former\n"),
    );
    let saved = serde_json::to_string(&installed).unwrap();
    assert!(saved.contains("a former"));
    assert!(!saved.contains("settings unmodified"));
    assert!(!saved.contains("newer edit"));
}

#[test]
fn both_paths_recover_after_every_atomic_install_or_undo_step() {
    // Prefix length 0 is a lost process immediately after the journal write.
    // The final prefix is a lost process just before committing the receipt.
    for copy in [false, true] {
        for prefix in 0..=2 + (copy as usize) {
            let f = Fixture::new();
            let files = [(&f.global, Some(BASE.to_owned())), (&f.local, None)]
                .into_iter()
                .map(|(p, text)| (p.clone(), text))
                .collect();
            let pending = plan(
                &f.global,
                "note",
                None,
                Some(f.policy(copy).unwrap()),
                &files,
                EDITOR,
            )
            .unwrap();
            f.store
                .save(&Journal {
                    active: BTreeMap::new(),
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
                files::apply(edit, "note", EDITOR).unwrap();
            }
            assert!(f.only(copy).unwrap().changed);
            f.managed(copy);
            assert!(!f.only(copy).unwrap().changed);

            let journal = f.store.read().unwrap();
            let old = journal.active.get("note");
            let files = Edit::paths(&f.global, old, None)
                .into_iter()
                .map(|p| (p.clone(), read(&p).unwrap()))
                .collect();
            let undo = plan(&f.global, "note", old, None, &files, EDITOR).unwrap();
            f.store
                .save(&Journal {
                    active: journal.active,
                    pending: Some(undo.clone()),
                })
                .unwrap();
            for edit in undo.edits.iter().take(prefix) {
                files::apply(edit, "note", EDITOR).unwrap();
            }
            if let Some(retire) = &undo.retire
                && prefix > undo.edits.len()
            {
                retire.retire().unwrap();
            }
            // Let a harness write another setting while the journal is pending.
            use std::io::Write;
            writeln!(
                fs::OpenOptions::new().append(true).open(&f.global).unwrap(),
                "external setting"
            )
            .unwrap();
            assert!(f.restore().changed);
            assert_eq!(
                fs::read_to_string(&f.global).unwrap(),
                format!("{BASE}external setting\n")
            );
            assert_eq!(fs::read_to_string(&f.local).unwrap(), "");
            assert!(!f.target.exists());
            assert_eq!(fs::read(f.source.join("asset")).unwrap(), [0, 123, 255]);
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
    let restored = f.restore();
    assert_eq!(
        restored.error.as_deref(),
        Some("project_skill_edited_copy_kept")
    );
    assert_eq!(
        restored.source.as_deref().map(Path::new),
        Some(f.target.as_path())
    );
    assert_eq!(fs::read(f.target.join("SKILL.md")).unwrap(), b"edited");
    assert_eq!(fs::read_to_string(&f.global).unwrap(), BASE);
    assert_eq!(fs::read(f.source.join("SKILL.md")).unwrap(), b"sentinel");
}

#[test]
fn batch_keeps_scoped_receipts_and_native_order() {
    let scoped = receipt(None, false, true, None);
    let native = receipt(None, true, false, None);
    assert_eq!(
        finish_batch(
            vec![None, Some(Ok(scoped.clone())), None],
            Ok(vec![Err("not_present"), Ok(native.clone())]),
        ),
        vec![Err("not_present"), Ok(scoped.clone()), Ok(native)],
    );
    assert_eq!(
        finish_batch(vec![Some(Ok(scoped.clone())), None], Err("config_unreadable")),
        vec![Ok(scoped), Err("config_unreadable")],
    );
}
