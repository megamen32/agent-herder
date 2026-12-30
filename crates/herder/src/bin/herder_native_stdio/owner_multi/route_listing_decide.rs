//! Pure control-flow decisions for owner listing fan-out.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum InitialFailure {
    SkipOwner,
    PropagateTransport,
    ReturnUnavailable,
    ContinueWithPartial,
    ReturnToolError,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PageFailure {
    SkipOwner,
    PropagateTransport,
    ReturnUnavailable,
    ReturnToolError,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PageLimit {
    Continue,
    Reject,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FinalFailure {
    Continue,
    ReturnFleetUnavailable,
}

pub(super) fn initial_transport_failure(sessions: bool) -> InitialFailure {
    if sessions {
        InitialFailure::SkipOwner
    } else {
        InitialFailure::PropagateTransport
    }
}

pub(super) fn initial_incomplete_response(sessions: bool) -> InitialFailure {
    if sessions {
        InitialFailure::SkipOwner
    } else {
        InitialFailure::ReturnUnavailable
    }
}

pub(super) fn initial_tool_error(partial_source: bool) -> InitialFailure {
    if partial_source {
        InitialFailure::ContinueWithPartial
    } else {
        InitialFailure::ReturnToolError
    }
}

pub(super) fn page_transport_failure() -> PageFailure {
    PageFailure::PropagateTransport
}

pub(super) fn page_incomplete_response() -> PageFailure {
    PageFailure::ReturnUnavailable
}

pub(super) fn page_tool_error(partial_source: bool) -> PageFailure {
    if partial_source {
        PageFailure::SkipOwner
    } else {
        PageFailure::ReturnToolError
    }
}

/// The initial page is not counted; the 42nd additional page is rejected.
pub(super) fn page_limit(additional_pages: usize) -> PageLimit {
    if additional_pages > 41 {
        PageLimit::Reject
    } else {
        PageLimit::Continue
    }
}

pub(super) fn final_failure(
    sessions: bool,
    successful_sources: usize,
    failed_sources: usize,
) -> FinalFailure {
    if !sessions && successful_sources == 0 && failed_sources > 0 {
        FinalFailure::ReturnFleetUnavailable
    } else {
        FinalFailure::Continue
    }
}

/// The cleanup hook is effective only for session listings. It is called
/// after the initial response and all requested pages have succeeded.
pub(super) fn should_maintain_registry(field: &str) -> bool {
    field == "sessions"
}

/// A page is requested only for a string cursor; null, absent and other
/// JSON types terminate the source's pagination exactly as `as_str()` did.
pub(super) fn next_page(cursor: Option<&str>) -> bool {
    cursor.is_some()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ResponseShape {
    Accept,
    ReturnUnavailable,
}

pub(super) fn structured_content_present(present: bool) -> ResponseShape {
    if present {
        ResponseShape::Accept
    } else {
        ResponseShape::ReturnUnavailable
    }
}

pub(super) fn page_items_are_array(is_array: bool) -> ResponseShape {
    if is_array {
        ResponseShape::Accept
    } else {
        ResponseShape::ReturnUnavailable
    }
}

pub(super) fn accumulated_items_are_array(is_array: bool) -> ResponseShape {
    if is_array {
        ResponseShape::Accept
    } else {
        ResponseShape::ReturnUnavailable
    }
}
