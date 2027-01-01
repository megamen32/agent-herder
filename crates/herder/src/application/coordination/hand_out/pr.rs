//! Whether an answer that says done without a PR must be asked once more for
//! it. Changed code counts as done only with an open PR; a finding (the work
//! is already there, nothing to change) stays done.

use super::Ended;

/// The note a worker is asked again with, in the way unfinished work is.
pub const ASK_PR: &str = "Your answer says done but gives no pull request. Changed code counts as done only with an open PR: push the branch, open the pull request to the main branch, and answer again with its address in pr. Not being able to run the tests here is no reason to leave it out: GitHub runs them. If you changed no code, answer again and say plainly that no pull request is needed.";

/// What a worker that says done without a pr must still be asked: the note
/// for it, or none when the answer stands. An answer whose result names a
/// commit or a branch with changes is asked for the PR; a finding is not.
pub fn pr_ask(outcome: Ended, pr: Option<&str>, result: &str) -> Option<&'static str> {
    if outcome != Ended::Done || pr.is_some() { return None; }
    let said = result.to_lowercase();
    let code = ["commit", "branch", "ветк", "implemented", "added", "fixed", "changed",
        "created", "updated", "ported", "refactored", "реализ", "добав", "исправ"]
        .iter().any(|word| said.contains(word)) || said.split_whitespace().any(is_hash);
    (code && !is_finding(&said)).then_some(ASK_PR)
}

/// Words that say the item ended without code: a finding, the work is already there.
const FINDING: &[&str] = &[
    "already exists", "already there", "already contains", "already has",
    "already implements", "already handles", "already covers",
    "no code change", "no code changes", "no changes were made",
    "no changes needed", "nothing to change", "not needed", "not required",
    "no pull request needed", "no pr needed",
    "уже есть", "уже содержит", "не требуется", "не нужен", "без изменений",
];

fn is_finding(result: &str) -> bool {
    FINDING.iter().any(|mark| result.contains(mark))
}

/// A git hash: 7 to 40 hex digits with a letter among them; a plain number is not one.
fn is_hash(word: &str) -> bool {
    let word = word.trim_matches(|c: char| matches!(c, '`' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | '.' | ':' | ';'));
    (7..=40).contains(&word.len())
        && word.chars().all(|c| c.is_ascii_hexdigit())
        && word.chars().any(|c| c.is_ascii_hexdigit() && !c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real answer of bezbrowser/tab-limit-per-profile of 30.12, closed done with code on a branch and no PR.
    const TAB_LIMIT: &str = "В ветке `tab-limit-per-profile` (commit `711d459`) добавлен per-profile `tabLimit` через managed/bootstrap-конфигурацию. `tabs.create` теперь проверяет число открытых вкладок и при превышении возвращает `TAB_LIMIT_REACHED` с понятным сообщением; существующие вкладки по-прежнему можно переиспользовать. Проверка: `node v22.22.3 --test test/extension-tab-limit.test.mjs` — 2/2 теста прошли. Перед проверкой выполнены `git fetch origin main` и merge: `Already up to date.`";

    /// The real answer of agent-herder/auto-gram-mailbox-compact of 30.12, closed done with a commit and no PR.
    const AUTO_GRAM: &str = "Implemented and committed as c037117a on branch auto-gram-mailbox-compact. mailbox_read now returns compact members ({live, other}) by default and the full roster only with help:true; mailbox_list returns a compact coordinator field instead of a role roster. Added unit/integration coverage and updated docs/catalog. Final check passed: git diff --check, clean worktree, and expected fields found. Cargo tests could not run because only Cargo 1.75 is installed while the project requires 1.96.1.";

    /// The real answer of agent-herder/mail-wake-failure-notice of 30.12, a finding without code.
    const MAIL_WAKE: &str = "В текущем `origin/main` уже есть требуемое поведение: `channel/wake.rs` создаёт одно идемпотентное same-topic уведомление отправителю с nonce `wake-failure:<letter>:<member>`, указывая письмо, адресата и причину; `mailbox.rs` сразу возвращает `wakesMeaning` с явным указанием, что доставка пробуждения не подтверждена. Регрессионный тест `crates/herder-http/tests/mailbox_handover.rs` покрывает искусственный `unknown`, повторные раунды и ровно одно уведомление отправителю. Read-only проверка на изолированной ветке `mail-wake-failure-notice` прошла: PASS; ветка чистая, изменений и PR не требуется.";

    /// The real answer of agent-herder/mail-subscription-lifecycle of 30.12, a finding without code.
    const MAIL_SUBSCRIPTION: &str = "Current origin/main already contains the complete lifecycle; no code change or PR was needed. Proof from the current source: `channel::attend` marks a session finished after its item is done/cancelled or 24h without movement, while active work and fresh letters keep it subscribed; `channel::wake::wakes_for` suppresses ordinary mail for finished sessions and routes urgent mail to a lead/free model; `turn_end::hook` asks whether stale active work is finished or waiting and does not repeat the question. Existing tests cover active wake, closed-session routing/sleep, 24h expiry, re-subscription on a new item, and the end hook. The isolated `mail-subscription-lifecycle` worktree is clean and exactly matches origin/main (189b2c543). Rust tests were not rerun because repository rules prohibit compiling/testing Rust on server-100; the focused current-main test and implementation read supplied the requested proof.";

    #[test]
    fn done_answers_that_name_code_without_a_pr_are_asked_again() {
        for result in [TAB_LIMIT, AUTO_GRAM] {
            assert_eq!(pr_ask(Ended::Done, None, result), Some(ASK_PR), "{result}");
            assert_eq!(pr_ask(Ended::Done, Some("https://github.com/megamen32/bezbrowser/pull/91"), result), None);
        }
        assert_eq!(pr_ask(Ended::NotDone, None, TAB_LIMIT), None);
    }

    #[test]
    fn findings_without_code_stay_done() {
        for result in [MAIL_WAKE, MAIL_SUBSCRIPTION] {
            assert_eq!(pr_ask(Ended::Done, None, result), None, "{result}");
        }
    }

    #[test]
    fn ordinary_implementation_summaries_are_asked_for_a_pr() {
        assert_eq!(pr_ask(Ended::Done, None, "Implemented the requested behavior and added tests."), Some(ASK_PR));
    }

    #[test]
    fn mixed_code_and_api_summary_is_still_code_work() {
        assert_eq!(pr_ask(Ended::Done, None, "Committed abc1234 on branch fix; no changes to public API."), Some(ASK_PR));
    }

    #[test]
    fn punctuation_does_not_remove_hash_letters() {
        assert_eq!(pr_ask(Ended::Done, None, "Read-only verification succeeded."), None);
        assert_eq!(pr_ask(Ended::Done, None, "Committed 711d459."), Some(ASK_PR));
    }

    #[test]
    fn a_plain_number_or_an_unrelated_word_is_not_a_hash() {
        let said = "counts 1798604530537 ticks; the lock is held";
        assert_eq!(pr_ask(Ended::Done, None, said), None);
    }
}
