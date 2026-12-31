#[derive(Debug, PartialEq)]
pub enum Status {
    Added,
    Modified,
    Renamed,
    Deleted,
}

pub struct Change<'a> {
    pub path: &'a str,
    pub status: Status,
    pub base: usize,
    pub head: usize,
}

pub fn violations(changes: &[Change<'_>]) -> Vec<String> {
    let mut result = Vec::new();
    for change in changes {
        if change.status == Status::Deleted {
            continue;
        }
        let new = matches!(change.status, Status::Added | Status::Renamed);
        let ts = change.path.starts_with("src/") && change.path.ends_with(".ts");
        let non_ui_tsx = change.path.starts_with("src/")
            && change.path.ends_with(".tsx")
            && !change.path.starts_with("src/web-ui/");
        if new && (ts || non_ui_tsx) {
            result.push(format!("{}: new TypeScript file in src/", change.path));
        } else if ts && change.head > change.base {
            result.push(format!(
                "{}: TypeScript file grew ({} -> {})",
                change.path, change.base, change.head
            ));
        }
        if new
            && change.path.starts_with("crates/herder/src/adapters/")
            && (change.path.ends_with(".js") || change.path.ends_with(".mjs"))
            && !change.path.ends_with(".test.mjs")
        {
            result.push(format!(
                "{}: new JavaScript file in adapters (keep decisions in Rust)",
                change.path
            ));
        }
        if change.status == Status::Added && change.head > 800 {
            result.push(format!(
                "{}: new file exceeds 800 lines ({})",
                change.path, change.head
            ));
        } else if change.status != Status::Added && change.head > 800 && change.head > change.base {
            result.push(format!(
                "{}: oversized file grew ({} -> {})",
                change.path, change.base, change.head
            ));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_and_boundaries() {
        let cases = [
            ("src/new.ts", Status::Added, 0, 1, true),
            ("src/new.test.tsx", Status::Added, 0, 1, true),
            ("src/web-ui/new.ts", Status::Added, 0, 1, true),
            ("src/web-ui/new.tsx", Status::Added, 0, 1, false),
            ("src/web-ui/new.tsx", Status::Added, 0, 801, true),
            ("src/web-ui/renamed.tsx", Status::Renamed, 20, 25, false),
            ("src/a.ts", Status::Modified, 10, 11, true),
            ("src/a.tsx", Status::Modified, 10, 11, false),
            ("src/a.ts", Status::Modified, 10, 10, false),
            ("src/a.ts", Status::Modified, 10, 9, false),
            ("other/a.rs", Status::Added, 0, 800, false),
            ("other/a.rs", Status::Added, 0, 801, true),
            ("other/a.rs", Status::Modified, 799, 800, false),
            ("other/a.rs", Status::Modified, 799, 801, true),
            ("other/a.rs", Status::Modified, 800, 801, true),
            ("other/a.rs", Status::Modified, 801, 802, true),
            ("other/a.rs", Status::Modified, 801, 801, false),
            ("other/a.rs", Status::Modified, 801, 800, false),
            ("src/renamed.ts", Status::Renamed, 20, 20, true),
            ("other/renamed.rs", Status::Renamed, 801, 802, true),
            ("src/deleted.ts", Status::Deleted, 900, 0, false),
            ("crates/herder/src/adapters/a.js", Status::Added, 0, 1, true),
            (
                "crates/herder/src/adapters/a.mjs",
                Status::Added,
                0,
                1,
                true,
            ),
            (
                "crates/herder/src/adapters/a.test.mjs",
                Status::Added,
                0,
                1,
                false,
            ),
            (
                "crates/herder/src/adapters/a.js",
                Status::Modified,
                1,
                2,
                false,
            ),
            (
                "crates/herder/src/adapters/a.js",
                Status::Renamed,
                1,
                1,
                true,
            ),
            (
                "crates/herder/src/adapters/a.js",
                Status::Deleted,
                1,
                0,
                false,
            ),
            ("crates/herder/src/other/a.js", Status::Added, 0, 1, false),
        ];
        for (path, status, base, head, expected) in cases {
            assert_eq!(
                !violations(&[Change {
                    path,
                    status,
                    base,
                    head
                }])
                .is_empty(),
                expected,
                "{path} {base} -> {head}"
            );
        }
    }
}
