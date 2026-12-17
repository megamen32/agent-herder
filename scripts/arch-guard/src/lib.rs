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
        let ts = change.path.starts_with("src/")
            && (change.path.ends_with(".ts") || change.path.ends_with(".tsx"));
        if ts && new {
            result.push(format!("{}: new TypeScript file in src/", change.path));
        } else if ts && change.path.ends_with(".ts") && change.head > change.base {
            result.push(format!(
                "{}: TypeScript file grew ({} -> {})",
                change.path, change.base, change.head
            ));
        }
        if change.status == Status::Added && change.head > 600 {
            result.push(format!(
                "{}: new file exceeds 600 lines ({})",
                change.path, change.head
            ));
        } else if change.status != Status::Added && change.base > 600 && change.head > change.base {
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
            ("src/a.ts", Status::Modified, 10, 11, true),
            ("src/a.tsx", Status::Modified, 10, 11, false),
            ("src/a.ts", Status::Modified, 10, 10, false),
            ("src/a.ts", Status::Modified, 10, 9, false),
            ("other/a.rs", Status::Added, 0, 600, false),
            ("other/a.rs", Status::Added, 0, 601, true),
            ("other/a.rs", Status::Modified, 600, 601, false),
            ("other/a.rs", Status::Modified, 601, 602, true),
            ("other/a.rs", Status::Modified, 601, 601, false),
            ("other/a.rs", Status::Modified, 601, 600, false),
            ("src/renamed.ts", Status::Renamed, 20, 20, true),
            ("other/renamed.rs", Status::Renamed, 601, 602, true),
            ("src/deleted.ts", Status::Deleted, 900, 0, false),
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
