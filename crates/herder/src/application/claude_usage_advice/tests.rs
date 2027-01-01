use super::*;

fn plan() -> Plan {
    Plan {
        context_tokens: Some(300_000),
        idle_ms: Some(15_000),
        cooling_ms: Some(60_000),
        context_limit: Some(380_000),
        step_tokens: 10_000,
        brief_tokens: Some(45_000.),
        prices: Some(ContextPrices {
            write: 8.,
            read: 0.2,
        }),
        fresh_max_fraction: 1.,
        smaller_quote_usd: None,
        max_step_usd: None,
        can_file: false,
    }
}

#[test]
fn warm_context_is_cheaper_to_read() {
    let estimate = advise(plan());
    assert_eq!(estimate.advice, Advice::Continue);
    assert_eq!(estimate.continue_usd, Some(0.06));
    assert_eq!(estimate.fresh_usd, Some(0.36));
}

#[test]
fn cold_context_is_compared_at_its_write_price() {
    let estimate = advise(Plan {
        idle_ms: Some(60_000),
        ..plan()
    });
    assert_eq!(estimate.advice, Advice::FreshBrief);
    assert_eq!(estimate.continue_usd, Some(2.4));
    let expensive_brief = advise(Plan {
        idle_ms: Some(60_000),
        brief_tokens: Some(310_000.),
        ..plan()
    });
    assert_eq!(expensive_brief.advice, Advice::Continue);
}

#[test]
fn near_full_context_favors_a_brief_that_fits_even_when_cache_is_warm() {
    let near_full = Plan {
        context_tokens: Some(375_000),
        ..plan()
    };
    assert_eq!(advise(near_full).advice, Advice::FreshBrief);
    assert_eq!(
        advise(Plan {
            brief_tokens: Some(375_000.),
            ..near_full
        })
        .advice,
        Advice::Continue
    );
}

#[test]
fn small_eligible_step_uses_a_cheaper_model_or_is_filed_if_it_can_wait() {
    assert_eq!(
        advise(Plan {
            smaller_quote_usd: Some(0.04),
            ..plan()
        })
        .advice,
        Advice::SmallerModel
    );
    assert_eq!(
        advise(Plan {
            smaller_quote_usd: Some(0.08),
            ..plan()
        })
        .advice,
        Advice::Continue
    );
    assert_eq!(
        advise(Plan {
            max_step_usd: Some(0.01),
            can_file: true,
            ..plan()
        })
        .advice,
        Advice::FileItem
    );
    assert_eq!(
        advise(Plan {
            max_step_usd: Some(0.01),
            ..plan()
        })
        .advice,
        Advice::Continue
    );
}

#[test]
fn unknown_or_invalid_prices_are_not_a_reason_to_engineer_a_handoff() {
    for prices in [
        None,
        Some(ContextPrices {
            write: f64::NAN,
            read: -1.,
        }),
    ] {
        assert_eq!(advise(Plan { prices, ..plan() }).advice, Advice::Continue);
    }
    assert_eq!(
        advise(Plan {
            idle_ms: None,
            ..plan()
        })
        .advice,
        Advice::Continue
    );
}

#[test]
fn a_new_step_compares_the_smaller_model_with_a_fresh_brief() {
    let pending = Plan {
        context_tokens: None,
        idle_ms: None,
        smaller_quote_usd: Some(0.1),
        ..plan()
    };
    assert_eq!(advise(pending).advice, Advice::SmallerModel);
    assert_eq!(
        advise(Plan {
            smaller_quote_usd: None,
            ..pending
        })
        .advice,
        Advice::FreshBrief
    );
}
