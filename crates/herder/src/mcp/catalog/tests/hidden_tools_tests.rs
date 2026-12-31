use super::*;

    /// Raise it only for a tool that no advertised one can cover, and say so in the PR.
    /// 63 since the joins of joins.rs and the retired watch and automation tools
    /// (owner, 2026-12-13 and 2026-12-24: fewer tools, each more universal).
    const MAX_ADVERTISED_TOOLS: usize = 63;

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
    fn an_error_of_a_retired_tool_names_its_replacement() {
        let deprecated = legacy_deprecation("worker_list", &json!({})).unwrap();
        let mut answer = json!({"code":"unsupported","effect":"none","message":"operation is not connected"});
        with_deprecation(&mut answer, &deprecated);
        assert_eq!(answer["deprecated"], deprecated);
        assert!(answer["hint"].as_str().unwrap().contains("use goal_list and goal_set"), "{answer}");
        let mut success = json!({"pins": []});
        with_deprecation(&mut success, &deprecated);
        assert!(success.get("hint").is_none() && success["deprecated"] == deprecated);
    }

    /// Every session that loads herder pays for the whole list once. 89 tools
    /// cost about 80,000 characters of names, descriptions and schemas; the
    /// 63 left after the joins cost 64,370 on 31.12.2026, of which the mail
    /// border's `cwd`/`ownerSaid` fields and hints are a few hundred.
    #[test]
    fn the_advertised_list_stays_small() {
        let chars: usize = discovery()
            .iter()
            .map(|tool| tool.name.len() + tool.description.len() + tool.input_schema.to_string().len())
            .sum();
        assert!(chars < 65_000, "tools/list costs {chars} characters");
    }
