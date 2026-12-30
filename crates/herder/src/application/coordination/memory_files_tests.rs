use super::*;
use std::os::unix::fs::symlink;

#[test]
fn concurrent_edits_preserve_index_and_never_follow_a_write_link() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("memory");
    let files = MemoryFiles::new(&root, "fixture").unwrap();
    fs::create_dir_all(files.project_dir()).unwrap();
    let index = files.project_dir().join(INDEX);
    let manual =
        "# preserved\r\nIntro and trailing spaces  \r\n- [Manual](plain.md): untouched\r\n";
    fs::write(&index, manual).unwrap();
    fs::write(files.project_dir().join("plain.md"), "A plain note.").unwrap();
    std::thread::scope(|scope| {
        for i in 0..16 {
            let files = &files;
            scope.spawn(move || {
                let id = format!("sample-{i}");
                files
                    .change(&id, "2026-12-30", |_| {
                        Ok(Some(Memory {
                            id: id.clone(),
                            text: "Synthetic note".into(),
                            ..Memory::default()
                        }))
                    })
                    .unwrap()
                    .unwrap();
            });
        }
    });
    let text = fs::read_to_string(&index).unwrap();
    assert!(text.starts_with(manual));
    assert_eq!(text.lines().count(), manual.lines().count() + 16);
    files.change("sample-0", "", |_| Ok(None)).unwrap().unwrap();
    assert!(!files.project_dir().join("sample-0.md").exists());
    let text = fs::read_to_string(&index).unwrap();
    assert!(text.starts_with(manual));
    assert_eq!(text.lines().count(), manual.lines().count() + 15);

    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let target = outside.join("external.md");
    fs::write(&target, "outside").unwrap();
    symlink(&target, files.project_dir().join("link.md")).unwrap();
    assert!(files
        .change("link", "", |_| panic!("must not look through the link"))
        .is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside");
    symlink(&outside, root.join("outside")).unwrap();
    let linked_dir = MemoryFiles::new(&root, "outside").unwrap();
    assert!(linked_dir
        .change("external", "", |_| panic!(
            "must not open the linked directory"
        ))
        .is_err());
    fs::rename(&index, files.project_dir().join("backup-index")).unwrap();
    symlink(&target, &index).unwrap();
    // No file is removed if the index is unsafe.
    assert!(files.change("sample-1", "", |_| Ok(None)).is_err());
    assert!(files.project_dir().join("sample-1.md").exists());
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside");
}
