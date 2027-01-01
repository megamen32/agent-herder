use super::*;

    #[tokio::test]
    async fn public_facade_uses_real_ahap_bridge_and_rejects_mismatched_adapter_before_fetch() {
        use herder::adapters::ahap::{AhapClient, AhapConfig};
        let f = Fixture::new();
        f.own();
        f.index(&[]);
        let script = f.root.join("read_fixture.py");
        fs::write(&script,r#"import json,sys,os,base64
for line in sys.stdin:
 r=json.loads(line); method=r['method']; p=r.get('params',{})
 with open(os.environ['TRACE'],'a') as trace: trace.write(method+'\n')
 if method=='initialize': value={'harness':'opencode','capabilities':{'methods':['getRawTranscript','listSessions','listProjects','getSessionMessages']}}
 elif method=='getRawTranscript':
  assert p['id']=='native-owned'
  value={'bytes_base64':base64.b64encode(b'publicneedle').decode(),'complete':True,'source':{'kind':'native-api','location':'fixture','format':'text'},'timestampCoverage':'none'}
 elif method=='listSessions': value=[{'id':'native-owned','cwd':'/allowed'},{'id':'unregistered','cwd':'/secret'}]
 elif method=='listProjects': value=[{'path':'/allowed','id':'project'},{'path':'/secret','id':'secret'}]
 elif method=='getSessionMessages': value=[{'id':'message','role':'assistant','text':'publicneedle'}]
 else: raise RuntimeError('unexpected method')
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':value}),flush=True)
"#).unwrap();
        let make_adapter = |instance: InstanceRef| {
            let client = AhapClient::open(AhapConfig {
                instance_id: instance.instance_id.clone(),
                harness: "opencode".into(),
                executable: fs::canonicalize("/usr/bin/python3").unwrap(),
                args: vec![script.to_string_lossy().into_owned()],
                cwd: f.root.clone(),
                env: vec![(
                    "TRACE".into(),
                    f.root.join("trace").to_string_lossy().into_owned(),
                )],
                timeout: std::time::Duration::from_secs(3),
            })
            .unwrap();
            Arc::new(
                AhapOpenCode::new(
                    Arc::new(client),
                    instance,
                    f.root.clone(),
                    "read fixture".into(),
                )
                .unwrap(),
            )
        };
        let policy = Arc::new(OwnerPolicy {
            callback_cache: Default::default(),
            semantic_profile: None,
            existing_sessions: Vec::new(),
            principal: f.policy.principal.clone(),
            harness: f.policy.harness.clone(),
            instance: f.policy.instance.clone(),
            generation: f.policy.generation.clone(),
            db: f.policy.db.clone(),
            gate: f.policy.gate.clone(),
        });
        let mut other = f.policy.instance.clone();
        other.instance_id = "wrong-adapter".into();
        let wrong = make_adapter(other);
        let result = payload(
            call(
                &identity("alice"),
                None,
                &export("owned", catalog::ExportFormat::Native),
                &wrong,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["code"], "source_unavailable");
        drop(wrong);
        assert!(
            !fs::read_to_string(f.root.join("trace"))
                .unwrap()
                .contains("getRawTranscript")
        );
        assert_eq!(
            read_store(&policy)
                .unwrap()
                .query_row("SELECT count(*) FROM session_search_state", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let adapter = make_adapter(policy.instance.clone());
        let denied = payload(
            call(
                &identity("bob"),
                None,
                &export("owned", catalog::ExportFormat::Native),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(denied["code"], "unauthorized");
        let result = payload(
            call(
                &identity("alice"),
                None,
                &export("owned", catalog::ExportFormat::Native),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["bytes_base64"], STANDARD.encode("publicneedle"));
        assert_eq!(result["indexing"]["status"], "indexed");
        let result = payload(
            call(
                &identity("alice"),
                None,
                &search("publicneedle"),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert_eq!(result["coverage"], "complete");
        let listed = payload(
            call(
                &identity("alice"),
                None,
                &sessions(),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
        let projects = payload(
            call(
                &identity("alice"),
                None,
                &catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(projects["projects"][0]["project_ref"], "/allowed");
        assert!(!projects.to_string().contains("secret"));
        drop(adapter);
        assert_eq!(
            fs::read_to_string(f.root.join("trace"))
                .unwrap()
                .lines()
                .filter(|m| *m == "getRawTranscript")
                .count(),
            2
        );
    }
    #[test]
    fn projects_use_authorized_observation_and_not_config_or_foreign_inventory() {
        let f = Fixture::new();
        let request =
            catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None });
        // Premutation discovery cannot attribute a project to an unregistered
        // session. Its empty receipt must not replace post-registration readback.
        let before = payload(f.invoke(request.clone(), never));
        assert_eq!(before["projects"], json!([]));
        assert_eq!(before["complete"], false);
        f.own();
        f.create("bob", "bob-owned", &f.policy.instance, "native-bob");
        let other_instance = InstanceRef {
            instance_id: "other-instance".into(),
            ..f.policy.instance.clone()
        };
        f.create("alice", "elsewhere", &other_instance, "native-elsewhere");
        for inventory_available in [true, false] {
            let result = payload(f.invoke(request.clone(), |method, params| match method {
                // The existing TS adapter maps OpenCode location.directory to
                // AgentSession.cwd before returning this AHAP response.
                "listSessions" => {
                    assert_eq!(params, json!({"options":{"limit":NATIVE_PAGE}}));
                    Ok(json!([
                        {"id":"native-owned","harness":"opencode","cwd":"/allowed"},
                        {"id":"native-bob","cwd":"/secret-principal"},
                        {"id":"native-elsewhere","cwd":"/secret-instance"},
                        {"id":"unregistered","cwd":"/secret-unregistered"}
                    ]))
                }
                "listProjects" if inventory_available => Ok(json!([
                    {"worktree":"/allowed","id":"real-project"},
                    {"worktree":"/secret-unregistered","id":"secret-project"}
                ])),
                "listProjects" => Err(ReadError("inventory unavailable".into())),
                _ => panic!("unexpected native operation: {method}"),
            }));
            assert_eq!(result["projects"].as_array().unwrap().len(), 1);
            assert_eq!(result["projects"][0]["project_ref"], "/allowed");
            if inventory_available {
                assert_eq!(result["projects"][0]["source"], "native_project_inventory");
                assert_eq!(result["projects"][0]["native"]["id"], "real-project");
            } else {
                assert_eq!(result["projects"][0]["source"], "authorized_native_session");
                assert_eq!(result["projects"][0]["native"], Value::Null);
            }
            assert!(!result.to_string().contains("secret"));
            assert_eq!(result["complete"], false);
            assert_eq!(result["scope"], "authorized_registered_sessions");
            assert!(result["limitations"].as_array().unwrap().iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.contains("not globally exhaustive"))
            }));
        }
    }

    /// A native source that cannot be read still answers with its cause and the
    /// call that helps, never with a bare refusal (2026-12-27 owner wish).
    #[test]
    fn discover_projects_names_the_cause_when_the_native_source_is_unreadable() {
        let f = Fixture::new();
        f.own();
        let result = payload(f.invoke(
            catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
            |method, _| {
                assert_eq!(method, "listSessions");
                Err(ReadError("not connected".into()))
            },
        ));
        assert_eq!(result["projects"], json!([]));
        assert_eq!(result["complete"], false);
        assert!(result["reason"].as_str().is_some_and(|reason| reason.contains("unreachable")));
        assert_eq!(result["help"], json!(herder::application::fleet::meshd::fanout::PROJECTS_HELP));
        assert_eq!(result.get("code"), None);
    }

    #[test]
    fn discover_projects_preserves_root_and_nested_observed_paths() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "nested", &f.policy.instance, "native-nested");
        let result = payload(f.invoke(
            catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
            |method, _| match method {
                "listSessions" => Ok(json!([
                    {"id":"native-owned","cwd":"/repo"},
                    {"id":"native-nested","cwd":"/repo/sub"}
                ])),
                "listProjects" => Ok(json!([])),
                _ => panic!("unexpected native operation: {method}"),
            },
        ));
        let refs: Vec<_> = result["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["project_ref"].as_str().unwrap())
            .collect();
        assert_eq!(refs, vec!["/repo", "/repo/sub"]);
    }

    #[test]
    fn nested_project_filter_is_symmetric_but_respects_component_boundary() {
        let workspace = catalog::SessionWorkspace {
            node_ref: "node".into(),
            path: "/repo/sub".into(),
            project_ref: None,
            purpose: None,
        };
        assert!(session_matches_project(None, Some(&workspace), "/repo"));
        assert!(session_matches_project(None, Some(&workspace), "/repo/sub"));
        assert!(!session_matches_project(
            None,
            Some(&workspace),
            "/repo-other"
        ));
    }

    #[test]
    fn sessions_list_exposes_independent_root_and_nested_workspace_peers() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "nested", &f.policy.instance, "native-nested");
        let request = |project_ref: &str| {
            catalog::Request::Sessions(catalog::Sessions::List {
                project_ref: Some(project_ref.into()),
                node_ref: None,
                instance_ref: None,
                cursor: None,
                scope: None,
                archived: None,
                parent: None,
                limit: None,
                status: None, panel_snapshot: false, cost_days: None,
            })
        };
        let native = |method: &str, _: Value| {
            assert_eq!(method, "listSessions");
            Ok(json!([
                {"id":"native-owned","cwd":"/repo"},
                {"id":"native-nested","cwd":"/repo/sub"}
            ]))
        };
        for project in ["/repo", "/repo/sub"] {
            let result = payload(f.invoke(request(project), native));
            let sessions = result["sessions"].as_array().unwrap();
            assert_eq!(sessions.len(), 2, "{result}");
            assert_eq!(result["complete"], true);
        }
    }

    #[test]
    fn a_project_known_only_from_the_oldest_registration_is_found() {
        let f = Fixture::new();
        let count = NATIVE_PAGE + 1;
        for i in 0..count {
            f.create("alice", &format!("registered-{i}"), &f.policy.instance, &format!("native-{i}"));
        }
        let result = payload(f.invoke(
            catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
            |method, params| match method {
                "listSessions" => {
                    assert_eq!(params, json!({"options":{"limit":count}}));
                    Ok((0..count)
                        .map(|i| json!({"id":format!("native-{i}"),"cwd":if i == 0 { "/old" } else { "/new" }}))
                        .collect())
                }
                "listProjects" => Ok(json!([])),
                _ => panic!("unexpected native operation: {method}"),
            },
        ));
        let mut refs: Vec<_> = result["projects"].as_array().unwrap().iter().map(|row| row["project_ref"].as_str().unwrap()).collect();
        refs.sort_unstable();
        assert_eq!(refs, ["/new", "/old"]);
    }
