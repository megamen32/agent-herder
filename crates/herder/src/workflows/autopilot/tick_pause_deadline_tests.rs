#[test]
fn autopilot_tick_pause_deadline_and_manual_resume() {
    for (now, expired) in [(86_399_999, false), (86_400_000, true)] {
        let mut h = history();
        let (c, _) = step(record(), &h, None, 0);
        let (c, _) = step(c.clone(), &h, reply(&c, "goal"), 0);
        let (c, e) = step(c.clone(), &h, reply(&c, BLOCK), 0);
        assert!(matches!(
            &e[..],
            [Effect::NotifyPaused(_), Effect::CallbackClaude { .. }]
        ));
        h.push(msg("own", "notice"));
        h.push(msg("reply2", "ignore"));
        let (c, e) = step(c.clone(), &h, reply(&c, "own"), 10);
        assert!(e.is_empty());
        assert!(c.runtime.pending.is_empty());
        assert_eq!(c.runtime.callbacks.len(), 1, "the pause callback stays owed until it is confirmed");
        h.extend([msg("h1", "one"), msg("h2", "two"), msg("r2", "new")]);
        let (c, e) = step(c, &h, None, now);
        if expired {
            assert!(matches!(&e[..],[Effect::StopRun{reason,..}, Effect::CallbackFinish{..}] if reason=="pause expired"));
        } else {
            assert!(matches!(&e[..],[Effect::AskLeader{result_id,..}] if result_id=="r2"));
            assert_eq!(c.runtime.run.unwrap().human, ["one", "two"]);
        }
    }
}
