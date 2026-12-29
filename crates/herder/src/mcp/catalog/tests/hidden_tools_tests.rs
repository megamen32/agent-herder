use super::*;

    /// Raise it only for a tool that no advertised one can cover, and say so in the PR.
    /// 89: `progress_show` opens the progress window; the page belongs to a tool of
    /// its own because clients would open it at every call of `goal_list`.
    const MAX_ADVERTISED_TOOLS: usize = 89;

    #[test]
    fn the_advertised_list_does_not_grow_unnoticed() {
        assert!(
            ADVERTISED.len() <= MAX_ADVERTISED_TOOLS,
            "{} tools are advertised, the limit is {MAX_ADVERTISED_TOOLS}: extend an existing tool, retire one, or raise the limit and explain why",
            ADVERTISED.len()
        );
    }

    #[test]
    fn the_overview_names_every_advertised_tool_and_no_hidden_one() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/overview.md");
        let text = std::fs::read_to_string(path).unwrap();
        for (at, row) in FLAT.iter().enumerate() {
            assert_eq!(
                text.contains(&format!("`{}`", row.name)),
                at < ADVERTISED.len(),
                "docs/overview.md and the catalog disagree about {}",
                row.name
            );
        }
    }

    #[test]
    fn retired_groups_name_exactly_the_retired_rows() {
        let mut rows: Vec<_> = FLAT_ROWS_RETIRED.iter().map(|row| row.name).collect();
        let mut names: Vec<_> = RETIRED.iter().flat_map(|group| group.names).copied().collect();
        rows.sort_unstable();
        names.sort_unstable();
        assert_eq!(rows, names);
    }

    #[test]
    fn a_retired_tool_answers_with_its_replacement_and_date() {
        assert_eq!(
            legacy_deprecation("session_recent", &json!({"session_ref":"s"})),
            Some(json!({"use":"session_messages","removed_after":"2027-03-24"}))
        );
        assert!(dispatch("session_recent", json!({"session_ref":"s"})).is_ok());
        for row in FLAT_ROWS_INTERNAL.iter().chain(ADVERTISED) {
            assert_eq!(legacy_deprecation(row.name, &json!({})), None, "{}", row.name);
        }
    }

    #[test]
    fn transcript_search_of_one_session_is_the_session_search() {
        let schema = discovery()
            .into_iter()
            .find(|tool| tool.name == "search_transcripts")
            .unwrap()
            .input_schema;
        let args = json!({"query":"x","session_ref":"s","limit":3,"around":0});
        assert!(jsonschema::validator_for(&schema).unwrap().is_valid(&args));
        assert_eq!(
            dispatch("search_transcripts", args.clone()).unwrap().request,
            dispatch("session_search", args).unwrap().request
        );
        assert_eq!(
            dispatch("search_transcripts", json!({"query":"x","session_ref":"s","around":null})).unwrap(),
            dispatch("session_search", json!({"query":"x","session_ref":"s"})).unwrap()
        );
        for session in [json!({"query":"x"}), json!({"query":"x","session_ref":null})] {
            assert!(matches!(
                dispatch("search_transcripts", session).unwrap().request,
                Request::Search(Search::Indexed(_))
            ));
        }
    }
    #[test]
    fn the_short_guides_name_only_catalogue_tools() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let catalogue: std::collections::BTreeSet<_> = FLAT.iter().map(|row| row.name).collect();
        for guide in ["docs/guide.md", "docs/guide.ru.md"] {
            let path = root.join(guide);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("cannot read {guide}: {error}"));
            for name in text.split('`').skip(1).step_by(2) {
                if name.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')
                    && name.contains('_')
                {
                    assert!(catalogue.contains(name), "{guide} names unknown tool {name}");
                }
            }
        }
    }
