//! Pure decision for a post-click attachment receipt observation.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step { Known(usize), Retry, Unknown }

pub(super) fn step(count: Option<usize>, time_left: bool) -> Step {
    match count { Some(count) => Step::Known(count), None if time_left => Step::Retry, None => Step::Unknown }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_persisted_row_is_retried_only_inside_the_receipt_window() {
        assert_eq!(step(None,true),Step::Retry);
        assert_eq!(step(None,false),Step::Unknown);
        assert_eq!(step(Some(0),true),Step::Known(0));
        assert_eq!(step(Some(2),false),Step::Known(2));
    }
}
