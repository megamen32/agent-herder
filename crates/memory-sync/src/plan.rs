//! Decisions over immutable Git trees. A generated index is never merged.
use std::collections::{BTreeMap, BTreeSet};

pub type Tree = BTreeMap<String, String>;

#[derive(PartialEq, Eq)]
pub enum Kind {
    Fact,
    Index,
    Readme,
}

pub fn kind(path: &str) -> Option<Kind> {
    fn component(part: &str) -> bool {
        !part.is_empty()
            && part.len() <= 240
            && !part.starts_with('.')
            && part.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b)
            })
            // APFS/NTFS must be able to check out the same tree.
            && !matches!(
                part.split('.').next().unwrap_or_default(),
                "con" | "prn" | "aux" | "nul" | "com1" | "com2" | "com3" | "com4"
                    | "com5" | "com6" | "com7" | "com8" | "com9" | "lpt1" | "lpt2"
                    | "lpt3" | "lpt4" | "lpt5" | "lpt6" | "lpt7" | "lpt8" | "lpt9"
            )
            && !part.ends_with('.')
    }
    if path == "README.md" {
        return Some(Kind::Readme);
    }
    let (project, file) = path.split_once('/')?;
    if !component(project) {
        return None;
    }
    if file == "MEMORY.md" {
        return Some(Kind::Index);
    }
    let stem = file.strip_suffix(".md")?;
    (component(stem) && !matches!(stem, "memory" | "readme")).then_some(Kind::Fact)
}

pub fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn tree(raw: &str) -> Result<Tree, &'static str> {
    raw.split_terminator('\0')
        .map(|row| {
            let (meta, path) = row.split_once('\t').ok_or("invalid Git tree entry")?;
            let hash = meta
                .strip_prefix("100644 blob ")
                .or_else(|| meta.strip_prefix("100755 blob "))
                .filter(|hash| oid(hash))
                .ok_or("memory tree contains a non-regular file")?;
            kind(path).ok_or("memory tree contains an unsupported path")?;
            Ok((path.to_owned(), hash.to_owned()))
        })
        .collect()
}

pub fn merge(base: &Tree, ours: &Tree, theirs: &Tree) -> Result<Tree, &'static str> {
    let paths: BTreeSet<_> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    let mut result = Tree::new();
    let mut copies = Vec::new();
    for path in paths {
        let role = kind(path).ok_or("invalid memory path")?;
        if role == Kind::Index {
            continue;
        }
        let (before, left, right) = (base.get(path), ours.get(path), theirs.get(path));
        let chosen = if left == right || right == before {
            left
        } else if left == before {
            right
        } else if role == Kind::Readme {
            return Err("README.md was changed on both sides; resolve it before syncing");
        } else if let (Some(left), Some(right)) = (left, right) {
            // Keep the published version at the old name. The other version remains
            // independently readable, even for edits to different lines of one fact.
            copies.push((path, left));
            Some(right)
        } else {
            // A simultaneous edit wins over a deletion.
            left.or(right)
        };
        if let Some(hash) = chosen {
            result.insert(path.clone(), hash.clone());
        }
    }
    for (path, hash) in copies {
        let (project, file) = path.split_once('/').ok_or("invalid memory path")?;
        let stem = file.strip_suffix(".md").ok_or("invalid fact name")?;
        let prefix = &stem[..stem.len().min(45)];
        for attempt in 0u32.. {
            let name = format!("{project}/{prefix}-conflict-{hash}-{attempt}.md");
            match result.get(&name) {
                Some(existing) if existing == hash => break,
                Some(_) => continue,
                None => {
                    result.insert(name, hash.clone());
                    break;
                }
            }
        }
    }
    Ok(result)
}

pub fn index_line(file: &str, text: &str) -> String {
    let mut lines = text.lines();
    let header = (lines.next() == Some("---"))
        .then(|| lines.by_ref().map_while(|line| (line != "---").then_some(line)).collect::<Vec<_>>());
    let header = header.unwrap_or_default();
    let parsed = serde_yaml_ng::from_str::<serde_yaml_ng::Mapping>(&header.join("\n"));
    let field = |key| match &parsed {
        Ok(fields) => fields
            .get(key)
            .or_else(|| fields.get("metadata")?.as_mapping()?.get(key))
            .and_then(serde_yaml_ng::Value::as_str),
        // Preserve the best effort for handwritten headers like `description: A: B`.
        Err(_) => header.iter().filter_map(|line| line.split_once(':')).rev()
            .find_map(|(name, value)| (name == key).then(|| value.trim().trim_matches(['\'', '"']))),
    };
    let flatten = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = flatten(field("name").unwrap_or(file))
        .replace('\\', "\\\\")
        .replace(']', "\\]");
    let desc = flatten(field("description").unwrap_or_default());
    format!("- [{title}]({file}): {desc}\n")
}

// Pin the SSH namespace; GIT_ALLOW_PROTOCOL separately rejects URL rewrites
// to external helpers/HTTP. The operator verifies the SSH host key.
pub fn origin(url: &str) -> bool {
    let Some((host, path)) = url
        .strip_prefix("ssh://roomhacker@")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    matches!(
        host,
        "192.168.2.100" | "roomhacker-server-100" | "server-100.bezrabotnyi.com"
    ) && path == "home/roomhacker/.local/share/herder-memory.git"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_paths_and_trees_are_portable() {
        assert!(kind("agent-herder/first-fact.md") == Some(Kind::Fact));
        assert!(kind("common/MEMORY.md") == Some(Kind::Index));
        assert!(kind("README.md") == Some(Kind::Readme));
        for path in [
            "common/.memory.lock",
            "X/a.md",
            "common/a/b.md",
            "common/con.md",
            "a/.x.md",
        ] {
            assert!(kind(path).is_none());
        }
        let hash = "1".repeat(40);
        assert!(oid(&hash));
        assert!(!oid("head"));
        assert!(tree(&format!("100644 blob {hash}\tcommon/a.md\0")).is_ok());
        assert!(tree(&format!("120000 blob {hash}\tcommon/a.md\0")).is_err());
    }

    #[test]
    fn facts_merge_by_identity_not_lines() {
        let hash = "2".repeat(40);
        let path = "common/fact.md";
        let base = Tree::from([(path.into(), "base".into())]);
        let ours = Tree::from([
            (path.into(), hash.clone()),
            ("common/ours.md".into(), "x".into()),
        ]);
        let theirs = Tree::from([
            (path.into(), "theirs".into()),
            ("common/theirs.md".into(), "y".into()),
            ("common/MEMORY.md".into(), "index".into()),
        ]);
        let merged = merge(&base, &ours, &theirs).unwrap();
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[path], "theirs");
        assert_eq!(merged[&format!("common/fact-conflict-{hash}-0.md")], hash);
        assert_eq!(merge(&base, &Tree::new(), &theirs).unwrap()[path], "theirs");
        assert!(!merge(&base, &base, &Tree::new())
            .unwrap()
            .contains_key(path));
    }

    #[test]
    fn index_uses_header_only_and_escapes_links() {
        assert_eq!(
            index_line(
                "a.md",
                "---\r\nname: 'A]'\r\ndescription:  B: C\r\n---\r\nname: ignored"
            ),
            "- [A\\]](a.md): B: C\n"
        );
        assert_eq!(index_line("a.md", "name: ignored"), "- [a.md](a.md): \n");
    }

    #[test]
    fn index_reads_nested_metadata_and_prefers_top_level_fields() {
        assert_eq!(
            index_line("a.md", "---\nmetadata: {name: Nested, description: 'A: B'}\n---\n"),
            "- [Nested](a.md): A: B\n"
        );
        assert_eq!(
            index_line("a.md", "---\nname: Top\nmetadata:\n  name: Nested\n  description: >\n    A\n    B\n---\n"),
            "- [Top](a.md): A B\n"
        );
    }

    #[test]
    fn ssh_destination_is_pinned() {
        assert!(origin(
            "ssh://roomhacker@192.168.2.100/home/roomhacker/.local/share/herder-memory.git"
        ));
        assert!(!origin(
            "ssh://roomhacker@github.com/home/roomhacker/.local/share/herder-memory.git"
        ));
        assert!(!origin(
            "https://server-100.bezrabotnyi.com/home/roomhacker/.local/share/herder-memory.git"
        ));
    }
}
