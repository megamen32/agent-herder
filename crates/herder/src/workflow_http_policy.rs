#[path = "workflow_http_policy/request.rs"] pub(super) mod request;

pub(super) fn uncertain_response(status: u16, mutation_dispatched: bool) -> bool {
    mutation_dispatched && status == 504
}

#[cfg(test)]
mod tests {
    use super::uncertain_response;
    #[test]
    fn gateway_timeout_requires_a_dispatched_mutation() {
        for (status, mutation, expected) in [(504, true, true), (504, false, false), (500, true, false), (200, true, false)] {
            assert_eq!(uncertain_response(status, mutation), expected);
        }
    }
}
