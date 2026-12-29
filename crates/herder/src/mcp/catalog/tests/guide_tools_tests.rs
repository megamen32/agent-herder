use super::*;

    const GUIDES: [(&str, &str); 2] = [
        ("docs/guide.md", include_str!("../../../../../../docs/guide.md")),
        ("docs/guide.ru.md", include_str!("../../../../../../docs/guide.ru.md")),
    ];

    /// About three printed pages; a guide that grows past it is no longer short.
    const MAX_GUIDE_CHARS: usize = 11_000;

    /// Bare `snake_case` words in backticks name tools; arguments are written with a value (`kind: "block"`).
    fn named_tools(section: &str) -> Vec<&str> {
        section
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|word| {
                word.contains('_')
                    && word.split('_').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
            })
            .collect()
    }

    /// The text of each `## ` section with whether it is the old-names one.
    fn sections(text: &str) -> Vec<(bool, &str)> {
        text.split("\n## ")
            .map(|section| (section.starts_with("Old names") || section.starts_with("Старые имена"), section))
            .collect()
    }

    #[test]
    fn the_guide_finds_tools_and_skips_arguments() {
        assert_eq!(
            named_tools("`goal_set` with `size: \"S\"`, `example.api`, `hand-out`, `MAX_X`, `job_id: …`"),
            ["goal_set"]
        );
        assert_eq!(sections("a\n## Old names\nb\n## Next")[1].0, true);
        assert_eq!(sections("a\n## Old names\nb\n## Next")[2].0, false);
    }

    #[test]
    fn every_tool_the_guides_name_is_in_the_catalogue() {
        let advertised: std::collections::HashSet<_> = TOOL_NAMES.iter().copied().collect();
        let retired: std::collections::HashSet<_> = FLAT_ROWS_RETIRED.iter().map(|row| row.name).collect();
        for (path, text) in GUIDES {
            let mut named = 0;
            for (old_names, section) in sections(text) {
                for tool in named_tools(section) {
                    named += 1;
                    let known = advertised.contains(tool) || (old_names && retired.contains(tool));
                    assert!(known, "{path} names `{tool}`, which the catalogue does not advertise (old names belong under «Old names»)");
                }
            }
            assert!(named > 0 || path.ends_with(".ru.md"), "{path} names no tool");
        }
    }

    #[test]
    fn the_guides_stay_three_pages() {
        for (path, text) in GUIDES {
            let chars = text.chars().count();
            assert!(chars <= MAX_GUIDE_CHARS, "{path} has {chars} characters, at most {MAX_GUIDE_CHARS}: delete before adding");
        }
    }
