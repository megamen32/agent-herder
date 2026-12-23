use super::*;
use crate::record::Row;

const MIN5: i64 = 300_000;
const NOW: i64 = 1_797_979_628_000;

fn row(who: &str, what: &str, cpu_s: f64, written: u64) -> Row {
    Row { who: who.into(), what: what.into(), cpu_s, read: 0, written, mem: 0 }
}

/// One record every five minutes, `ago` counted back from now.
fn history(hours: i64, rows: impl Fn(i64) -> Vec<Row>) -> Vec<Record> {
    (0..hours * 12)
        .rev()
        .map(|ago| Record { end_ms: NOW - ago * MIN5, secs: 300.0, cores: 104, busy_s: Some(1000.0), rows: rows(ago) })
        .collect()
}

fn find<'a>(r: &'a Report, who: &str) -> &'a Entry {
    r.entries.iter().find(|e| e.who == who).unwrap()
}

#[test]
fn a_quiet_rewrite_every_few_seconds_is_caught_by_the_daily_sum() {
    // 28 MB every 8 s is about 1 GB in five minutes: small at any moment, 300 GB a day.
    let r = build(&history(24, |_| vec![row("сервис agent-herder", "herder-http", 20.0, 1_050_000_000)]), &[], NOW);
    let e = find(&r, "сервис agent-herder");
    assert_eq!(e.reasons, vec!["записал на диск 13 ГБ за час, 302 ГБ за сутки"]);
}

#[test]
fn a_small_load_that_never_stops_is_told_from_a_burst() {
    let steady = build(&history(24, |_| vec![row("a", "x", 200.0, 0)]), &[], NOW);
    assert_eq!(find(&steady, "a").reasons, vec!["процессор 0,7 ядра в среднем за сутки, без перерывов"]);
    let burst = build(&history(24, |ago| vec![row("a", "x", if ago < 12 { 6000.0 } else { 0.0 }, 0)]), &[], NOW);
    let reasons = &find(&burst, "a").reasons;
    assert_eq!(reasons[0], "процессор 20 ядер в среднем за час");
    assert!(!reasons[1].contains("без перерывов"));
}

#[test]
fn an_old_burst_and_a_short_history_do_not_accuse_anyone() {
    let old = build(&history(20, |ago| vec![row("a", "x", if ago > 200 { 300.0 } else { 0.0 }, 0)]), &[], NOW);
    assert!(find(&old, "a").reasons.is_empty());
    let short = build(&history(1, |_| vec![row("a", "x", 200.0, 0)]), &[], NOW);
    assert!(find(&short, "a").reasons.is_empty());
}

#[test]
fn records_older_than_a_day_are_ignored() {
    let r = build(&history(48, |_| vec![row("a", "x", 1.0, 0)]), &[], NOW);
    assert_eq!((r.hour_secs, r.day_secs), (3600.0, 86_400.0));
}

#[test]
fn an_allowed_load_stays_in_the_report_with_its_end_date_until_it_expires() {
    let records = history(24, |_| vec![row("сервис falco", "falco", 600.0, 0), row("b", "y", 600.0, 0)]);
    let permit = |until| [Permit { pattern: "falco".into(), until_ms: Some(until), why: "пока чиним".into() }];
    let shown = text("server-100", &build(&records, &permit(NOW + DAY_MS), NOW), 10_800);
    let (over, allowed) = shown.split_once("Разрешённые:").unwrap();
    assert!(over.contains("1. b:") && !over.contains("falco"));
    assert!(allowed.contains("сервис falco: разрешено до 24.12 01:47 (пока чиним)"), "{allowed}");
    let expired = text("server-100", &build(&records, &permit(NOW - 1), NOW), 10_800);
    assert!(expired.contains("сервис falco: процессор") && !expired.contains("Разрешённые"));
}

#[test]
fn a_permit_for_one_job_does_not_excuse_the_rest_of_its_owner() {
    let rows = |_| vec![row("s", "сборка cargo · atv", 600.0, 0), row("s", "grep · tg", 600.0, 0)];
    let permits = [Permit { pattern: "atv".into(), until_ms: None, why: String::new() }];
    let r = build(&history(2, rows), &permits, NOW);
    let (allowed, rest): (Vec<_>, Vec<_>) = r.entries.iter().partition(|e| e.permit.is_some());
    assert_eq!((allowed[0].top.clone(), rest[0].top.clone()), (vec!["сборка cargo · atv".into()], vec!["grep · tg".to_string()]));
    assert!(!rest[0].reasons.is_empty());
}

#[test]
fn missing_and_stale_measurements_are_said_out_loud() {
    assert!(text("h", &build(&[], &[], NOW), 0).contains("замеров за сутки нет"));
    let stale = build(&history(1, |_| vec![]), &[], NOW + 20 * 60_000);
    assert!(text("h", &stale, 0).contains("данные старые"));
}

#[test]
fn local_clock() {
    assert_eq!(clock(NOW, 10_800), "23.12 01:47");
    assert_eq!(clock(0, -3600), "31.12 23:00");
    assert_eq!(civil(20_809), (2026, 12, 22));
    assert_eq!(civil(19_782), (2024, 2, 29));
}

#[test]
fn five_minutes_of_history_are_not_called_an_hour() {
    let records = &history(1, |_| vec![row("a", "x", 900.0, 0)])[11..];
    let shown = text("h", &build(records, &[], NOW), 0);
    assert!(shown.contains("a: процессор 3,0 ядра в среднем за 5 мин") && !shown.contains("час"), "{shown}");
}
