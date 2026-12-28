use super::*;

pub(super) fn recovery_gate_observation() -> Observation {
    Observation {
        boundary: RecoveryBoundary {
            turn_id: "turn".into(),
            input_item_id: "input".into(),
            cwd: "/fixture".into(),
            provider: "fixture".into(),
            model: Some("main".into()),
            started_at_ms: 100,
            last_work_at_ms: Some(100),
            failure: RecoveryFailure::Interrupted,
            ancestors: Vec::new(),
        },
        model: ModelRef {
            provider: "fixture".into(),
            id: "main".into(),
            variant: None,
        },
        idle_at: Some(200),
        project_id: "project".into(),
    }
}

#[test]
fn recovery_gate_input_table() {
    let route = |provider: &str, model: Option<&str>| RecoveryRoute {
        provider: provider.into(),
        model: model.map(str::to_owned),
    };
    let maximum_model = "я".repeat(256);
    let oversized_model = format!("{maximum_model}x");
    for (name, valid_key, message, reserve, route, expected) in [
        (
            "valid",
            true,
            "resume".to_owned(),
            50,
            route("fixture", Some("main")),
            Ok(()),
        ),
        (
            "bad-key",
            false,
            "resume".into(),
            50,
            route("fixture", Some("main")),
            Err(RecoveryRefusal::InvalidKey),
        ),
        (
            "key-first",
            false,
            "".into(),
            101,
            route("", None),
            Err(RecoveryRefusal::InvalidKey),
        ),
        (
            "empty",
            true,
            "".into(),
            50,
            route("fixture", Some("main")),
            Err(RecoveryRefusal::InvalidInput),
        ),
        (
            "whitespace",
            true,
            " \n\t".into(),
            50,
            route("fixture", Some("main")),
            Err(RecoveryRefusal::InvalidInput),
        ),
        (
            "maximum-message",
            true,
            "x".repeat(MAX_MESSAGE_BYTES),
            50,
            route("fixture", Some("main")),
            Ok(()),
        ),
        (
            "oversized-message",
            true,
            "x".repeat(MAX_MESSAGE_BYTES + 1),
            50,
            route("fixture", Some("main")),
            Err(RecoveryRefusal::InvalidInput),
        ),
        (
            "maximum-reserve",
            true,
            "resume".into(),
            100,
            route("fixture", Some("main")),
            Ok(()),
        ),
        (
            "oversized-reserve",
            true,
            "resume".into(),
            101,
            route("fixture", Some("main")),
            Err(RecoveryRefusal::InvalidInput),
        ),
        (
            "missing-model",
            true,
            "resume".into(),
            50,
            route("fixture", None),
            Err(RecoveryRefusal::ExactModelRequired),
        ),
        (
            "empty-model",
            true,
            "resume".into(),
            50,
            route("fixture", Some("")),
            Err(RecoveryRefusal::ExactModelRequired),
        ),
        (
            "maximum-model-bytes",
            true,
            "resume".into(),
            50,
            route("fixture", Some(&maximum_model)),
            Ok(()),
        ),
        (
            "oversized-model-bytes",
            true,
            "resume".into(),
            50,
            route("fixture", Some(&oversized_model)),
            Err(RecoveryRefusal::ExactModelRequired),
        ),
        (
            "model-whitespace",
            true,
            "resume".into(),
            50,
            route("fixture", Some("a\u{2003}b")),
            Err(RecoveryRefusal::ExactModelRequired),
        ),
        (
            "model-control",
            true,
            "resume".into(),
            50,
            route("fixture", Some("a\u{0001}b")),
            Err(RecoveryRefusal::ExactModelRequired),
        ),
        (
            "empty-provider",
            true,
            "resume".into(),
            50,
            route("", Some("main")),
            Err(RecoveryRefusal::InvalidRouteOrPermit),
        ),
        (
            "provider-whitespace",
            true,
            "resume".into(),
            50,
            route("bad provider", Some("main")),
            Err(RecoveryRefusal::InvalidRouteOrPermit),
        ),
        (
            "provider-control",
            true,
            "resume".into(),
            50,
            route("bad\nprovider", Some("main")),
            Err(RecoveryRefusal::InvalidRouteOrPermit),
        ),
        (
            "input-before-model",
            true,
            "".into(),
            50,
            route("", None),
            Err(RecoveryRefusal::InvalidInput),
        ),
        (
            "model-before-provider",
            true,
            "resume".into(),
            50,
            route("", None),
            Err(RecoveryRefusal::ExactModelRequired),
        ),
    ] {
        assert_eq!(
            recovery_step(RecoveryStepInput::Input {
                valid_key,
                message: &message,
                reserve,
                route: &route,
            }),
            expected,
            "{name}"
        );
    }
}

#[test]
fn recovery_gate_plan_table() {
    for (name, provider, target_model, boundary_model, failure, expected) in [
        (
            "same",
            "fixture",
            "main",
            Some("main"),
            RecoveryFailure::Interrupted,
            RecoveryPlan {
                switch: false,
                needs_quota: false,
            },
        ),
        (
            "same-quota",
            "fixture",
            "main",
            Some("main"),
            RecoveryFailure::Quota,
            RecoveryPlan {
                switch: false,
                needs_quota: true,
            },
        ),
        (
            "same-overloaded",
            "fixture",
            "main",
            Some("main"),
            RecoveryFailure::Overloaded,
            RecoveryPlan {
                switch: false,
                needs_quota: false,
            },
        ),
        (
            "new-provider",
            "other",
            "main",
            Some("main"),
            RecoveryFailure::Interrupted,
            RecoveryPlan {
                switch: true,
                needs_quota: true,
            },
        ),
        (
            "new-model",
            "fixture",
            "next",
            Some("main"),
            RecoveryFailure::Interrupted,
            RecoveryPlan {
                switch: true,
                needs_quota: true,
            },
        ),
        (
            "absent-source-model",
            "fixture",
            "main",
            None,
            RecoveryFailure::Interrupted,
            RecoveryPlan {
                switch: true,
                needs_quota: true,
            },
        ),
    ] {
        let mut boundary = recovery_gate_observation().boundary;
        boundary.model = boundary_model.map(str::to_owned);
        boundary.failure = failure;
        let route = RecoveryRoute {
            provider: provider.into(),
            model: Some(target_model.into()),
        };
        assert_eq!(
            recovery_plan(&boundary, &route, target_model),
            expected,
            "{name}"
        );
    }
}

