//! A watched chat whose page shows no message at all: the site refused the chat to the page (429) and the page does not ask
//! again by itself. The tab is loaded again, ever more rarely, and never while the account is told to wait.

/// The pauses before each reload, in units of the first (`stall::FIRST_S`): 1, 2, 5, 10 and 20 minutes, then every 20.
const PAUSES: [u64; 5] = [1, 2, 5, 10, 20];

/// Pure: a reload is due, `since_s` seconds after the page was first seen without a message or after the last reload,
/// `loads` of them made so far, provided neither account cooldown nor the page's Retry-After is active.
pub fn load_due(first_s: u64, loads: u32, since_s: u64, cooling: bool, retry_ms: u64) -> bool {
    let pause = PAUSES[(loads as usize).min(PAUSES.len() - 1)];
    !cooling && retry_ms == 0 && since_s >= first_s.max(1).saturating_mul(pause)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_an_empty_page_is_loaded_again_ever_more_rarely_and_never_against_the_site() {
        for (first, loads, since, cooling, retry_ms, due) in [
            (60, 0, 59, false, 0, false),
            (60, 0, 60, false, 0, true),
            (60, 0, 6_000, true, 0, false),
            (60, 0, 75, false, 1, false),
            (60, 0, 75, false, 0, true),
            (60, 1, 119, false, 0, false),
            (60, 1, 120, false, 0, true),
            (60, 2, 299, false, 0, false),
            (60, 2, 300, false, 0, true),
            (60, 3, 600, false, 0, true),
            (60, 4, 1_199, false, 0, false),
            (60, 4, 1_200, false, 0, true),
            (60, 90, 1_199, false, 0, false),
            (60, 90, 1_200, false, 0, true),
            (0, 0, 0, false, 0, false),
            (0, 0, 1, false, 0, true),
        ] {
            assert_eq!(load_due(first, loads, since, cooling, retry_ms), due, "first={first} loads={loads} since={since} cooling={cooling} retry_ms={retry_ms}");
        }
    }
}
