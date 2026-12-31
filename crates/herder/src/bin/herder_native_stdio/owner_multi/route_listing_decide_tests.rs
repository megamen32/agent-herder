use super::route_listing_decide::*;

#[test]
fn initial_transport_failure_table() {
    for (sessions, expected) in [
        (true, InitialFailure::SkipOwner),
        (false, InitialFailure::PropagateTransport),
    ] {
        assert_eq!(initial_transport_failure(sessions), expected);
    }
}

#[test]
fn initial_incomplete_response_table() {
    for (sessions, expected) in [
        (true, InitialFailure::SkipOwner),
        (false, InitialFailure::ReturnUnavailable),
    ] {
        assert_eq!(initial_incomplete_response(sessions), expected);
    }
}

#[test]
fn initial_tool_error_table() {
    for (partial, expected) in [
        (true, InitialFailure::ContinueWithPartial),
        (false, InitialFailure::ReturnToolError),
    ] {
        assert_eq!(initial_tool_error(partial), expected);
    }
}

#[test]
fn page_failure_table() {
    assert_eq!(page_transport_failure(), PageFailure::PropagateTransport);
    assert_eq!(page_incomplete_response(), PageFailure::ReturnUnavailable);
    for (partial, expected) in [
        (true, PageFailure::SkipOwner),
        (false, PageFailure::ReturnToolError),
    ] {
        assert_eq!(page_tool_error(partial), expected);
    }
}

#[test]
fn page_limit_table_counts_only_additional_pages() {
    for (count, expected) in [
        (0, PageLimit::Continue),
        (1, PageLimit::Continue),
        (40, PageLimit::Continue),
        (41, PageLimit::Continue),
        (42, PageLimit::Reject),
        (100, PageLimit::Reject),
    ] {
        assert_eq!(page_limit(count), expected, "{count}");
    }
}

#[test]
fn final_failure_table_keeps_sessions_exception() {
    for (sessions, successful, failed, expected) in [
        (false, 0, 0, FinalFailure::Continue),
        (false, 0, 1, FinalFailure::ReturnFleetUnavailable),
        (false, 0, 2, FinalFailure::ReturnFleetUnavailable),
        (false, 1, 1, FinalFailure::Continue),
        (false, 2, 0, FinalFailure::Continue),
        (true, 0, 1, FinalFailure::Continue),
        (true, 0, 2, FinalFailure::Continue),
        (true, 1, 2, FinalFailure::Continue),
    ] {
        assert_eq!(final_failure(sessions, successful, failed), expected);
    }
}

#[test]
fn registry_maintenance_table_preserves_listing_scope() {
    for (field, expected) in [
        ("sessions", true),
        ("hits", false),
        ("results", false),
        ("workflow", false),
        ("jobs", false),
    ] {
        assert_eq!(should_maintain_registry(field), expected, "{field}");
    }
}

#[test]
fn pagination_end_table_matches_string_cursor_detection() {
    for (cursor, expected) in [
        (Some("next"), true),
        (Some(""), true),
        (None, false),
    ] {
        assert_eq!(next_page(cursor), expected);
    }
}

#[test]
fn structured_content_shape_table() {
    for (present, expected) in [
        (true, ResponseShape::Accept),
        (false, ResponseShape::ReturnUnavailable),
    ] {
        assert_eq!(structured_content_present(present), expected);
    }
    for (is_array, expected) in [
        (true, ResponseShape::Accept),
        (false, ResponseShape::ReturnUnavailable),
    ] {
        assert_eq!(page_items_are_array(is_array), expected);
        assert_eq!(accumulated_items_are_array(is_array), expected);
    }
}
