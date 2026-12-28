use super::*;

// Only skip work when the stored state and the delivery agree. In particular,
// cancelled waits may still have an uncertain delivery that needs reconciliation.
fn quiet(state: Result<(u64, WaitState)>, intent: Result<Option<String>>) -> bool {
    let (Ok((_, state)), Ok(intent)) = (state, intent) else {
        return false;
    };
    let intent = intent.as_deref();
    match intent {
        None => state.settled() && state.delivery_task.is_none(),
        Some(phase @ ("confirmed" | "rejected")) => {
            state.phase == phase && state.delivery_task.is_some() && state.completed_at.is_some()
        }
        _ => false,
    }
}

impl WaitAutomationApplication {
    fn tick_rules(
        writer: &Writer,
        principal: &str,
        instance: &InstanceRef,
    ) -> Result<Vec<WaitRule>> {
        let mut rules = Self::rules_locked(writer, principal, instance)?;
        rules.retain(|rule| {
            !quiet(
                Self::read_state_locked(writer, rule),
                Self::intent_state_locked(writer, rule),
            )
        });
        Ok(rules)
    }

    fn pending_rules(&self, principal: &str) -> Result<Vec<WaitRule>> {
        let reader = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        reader
            .connection()
            .execute_batch("BEGIN")
            .map_err(|_| "store_unavailable")?;
        Self::tick_rules(&reader, principal, &self.source.instance)
    }

    pub async fn reconcile_registered(&self, identity: &ConnectionIdentity) {
        let Ok(principal) = self.principal(identity) else {
            return;
        };
        if !super::super::automation_driver::has_rule_hint(&self.authority, &Self::scope(principal))
        {
            return;
        }
        let owner = &self.source.instance.instance_id;
        let rules = match self.pending_rules(principal) {
            Ok(rules) => rules,
            Err(reason) => {
                crate::application::log_queue::line(format!(
                    "wait rule reconciliation failed: owner={owner:?} stage=discovery reason={reason}"
                ));
                return;
            }
        };
        let capability = tokio::sync::OnceCell::new();
        for rule in rules {
            if let Err(reason) = self.reconcile_rule(identity, &rule, &capability).await {
                crate::application::log_queue::line(format!(
                    "wait rule reconciliation failed: rule_ref={} reason={reason} owner={owner:?} stage=reconcile",
                    rule.rule_ref
                ));
            }
        }
    }
}

#[test]
fn quiet_requires_a_finished_matching_delivery_or_an_inactive_wait() {
    let rule = super::resume_after::tests::timer();
    for (phase, intent, complete, skip) in [
        ("armed", None, false, false),
        ("cancelled", None, false, true),
        ("confirmed", Some("confirmed"), true, true),
        ("rejected", Some("rejected"), true, true),
        ("confirmed", Some("confirmed"), false, false),
        ("confirmed", Some("rejected"), true, false),
        ("cancelled", Some("unknown"), false, false),
        ("paused", Some("admitted"), false, false),
        ("failed", Some("dispatching"), false, false),
    ] {
        let mut state = WaitState::new(&rule);
        state.phase = phase.into();
        state.delivery_task = intent.map(|_| "task".into());
        state.completed_at = complete.then(|| "done".into());
        assert!(!quiet(Ok((1, state.clone())), Err("store_unavailable")));
        assert_eq!(
            quiet(Ok((1, state)), Ok(intent.map(String::from))),
            skip,
            "{phase} {intent:?}"
        );
    }
    for reason in ["missing_wait_state", "invalid_wait_state"] {
        assert!(!quiet(Err(reason), Ok(Some("confirmed".into()))));
    }
}

#[test]
fn tick_omits_finished_deliveries_but_keeps_unknown_and_missing_state() {
    use WaitAutomationApplication as App;
    use rusqlite::params;
    let mut store = Writer::temporary().unwrap();
    let scope = App::scope("p");
    let mut rule = super::resume_after::tests::timer();
    let instance = rule.target.owner.address().instance;
    for (key, phase, intent) in [
        ("a", "confirmed", "confirmed"),
        ("b", "rejected", "rejected"),
        ("c", "confirmed", "unknown"),
        ("d", "armed", "missing"),
    ] {
        rule.request_key = key.into();
        rule.rule_ref = App::rule_ref("p", "s", key);
        store
            .put_setting_once(
                &scope,
                &App::rule_key(&rule.rule_ref),
                &serde_json::to_string(&rule).unwrap(),
                "1",
            )
            .unwrap();
        if intent == "missing" {
            continue;
        }
        let task = App::task_id(&rule);
        let mut state = WaitState::new(&rule);
        state.phase = phase.into();
        state.delivery_task = Some(task.clone());
        state.completed_at = Some("2026-01-01T00:00:00Z".into());
        store
            .put_setting_once(
                &scope,
                &App::state_key(&rule.rule_ref),
                &serde_json::to_string(&state).unwrap(),
                "1",
            )
            .unwrap();
        let db = store.connection();
        db.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES(?1,'p','prepared','1','1')",[&task]).unwrap();
        db.execute(
            "INSERT INTO intents VALUES(?1,?1,'p','s',?2,'hash',?3,NULL,'1','1','9')",
            params![task, App::task_key(&rule), intent],
        )
        .unwrap();
    }
    let before = store.connection().total_changes();
    assert_eq!(App::rules_locked(&store, "p", &instance).unwrap().len(), 4);
    let mut keys: Vec<_> = App::tick_rules(&store, "p", &instance)
        .unwrap()
        .into_iter()
        .map(|r| r.request_key)
        .collect();
    keys.sort();
    assert_eq!(keys, ["c", "d"]);
    assert_eq!(store.connection().total_changes(), before);
}
