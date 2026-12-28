//! Who is over the limit, who is allowed to be, and how to say it. Pure.

use crate::permit::{covering, Permit};
use crate::record::Record;
use std::collections::BTreeMap;

pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;
const GB: f64 = 1e9;

/// Limits per owner. The daily ones catch a small load that never stops.
const HOUR_CORES: f64 = 1.5;
const DAY_CORES: f64 = 0.5;
const HOUR_WRITTEN: f64 = 5.0 * GB;
const DAY_WRITTEN: f64 = 50.0 * GB;
const HOUR_READ: f64 = 50.0 * GB;
const DAY_READ: f64 = 300.0 * GB;
const HOUR_MEM: f64 = 10.0 * GB;
/// Less history than this says nothing about a daily average.
const MIN_DAY_SECS: f64 = 3.0 * 3600.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sum {
    pub cpu_s: f64,
    pub read: f64,
    pub written: f64,
    pub mem_secs: f64,
    /// Seconds of the records in which the owner used a noticeable amount of CPU.
    pub active_secs: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub who: String,
    pub hour: Sum,
    pub day: Sum,
    pub top: Vec<String>,
    pub reasons: Vec<String>,
    pub permit: Option<Permit>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub now_ms: i64,
    pub last_ms: Option<i64>,
    pub hour_secs: f64,
    pub day_secs: f64,
    pub cores: u32,
    pub hour_busy_s: Option<f64>,
    pub hour_known_s: f64,
    pub entries: Vec<Entry>,
}

fn num(x: f64) -> String {
    let text = if x >= 10.0 { format!("{x:.0}") } else { format!("{x:.1}") };
    text.replace('.', ",")
}

pub fn bytes(x: f64) -> String {
    match x {
        x if x >= 1e12 => format!("{} ТБ", num(x / 1e12)),
        x if x >= 1e9 => format!("{} ГБ", num(x / 1e9)),
        _ => format!("{:.0} МБ", x / 1e6),
    }
}

fn cores_text(x: f64) -> String {
    format!("{} {}", num(x), if x >= 10.0 { "ядер" } else { "ядра" })
}

fn reasons(hour: &Sum, hour_secs: f64, day: &Sum, day_secs: f64) -> Vec<String> {
    let mut out = Vec::new();
    if hour_secs > 0.0 {
        let cores = hour.cpu_s / hour_secs;
        if cores >= HOUR_CORES {
            out.push(format!("процессор {} в среднем за {}", cores_text(cores), span(hour_secs)));
        }
        if hour.mem_secs / hour_secs >= HOUR_MEM {
            out.push(format!("память {}", bytes(hour.mem_secs / hour_secs)));
        }
    }
    if day_secs >= MIN_DAY_SECS && day.cpu_s / day_secs >= DAY_CORES {
        let steady = if day.active_secs >= day_secs * 0.8 { ", без перерывов" } else { "" };
        out.push(format!("процессор {} в среднем за {}{steady}", cores_text(day.cpu_s / day_secs), span(day_secs)));
    }
    for (name, h, d, hour_limit, day_limit) in [
        ("записал на диск", hour.written, day.written, HOUR_WRITTEN, DAY_WRITTEN),
        ("прочитал с диска", hour.read, day.read, HOUR_READ, DAY_READ),
    ] {
        if h >= hour_limit || d >= day_limit {
            let longer = if day_secs > hour_secs { format!(", {} за {}", bytes(d), span(day_secs)) } else { String::new() };
            out.push(format!("{name} {} за {}{longer}", bytes(h), span(hour_secs)));
        }
    }
    out
}

pub fn span(secs: f64) -> String {
    match secs / 3600.0 {
        h if h >= 23.5 => "сутки".into(),
        h if (0.9..1.1).contains(&h) => "час".into(),
        h if h >= 1.0 => format!("{} ч", num(h)),
        _ => format!("{:.0} мин", secs / 60.0),
    }
}

/// Sorting weight: how many times over the limits.
fn weight(e: &Entry, hour_secs: f64, day_secs: f64) -> f64 {
    let (h, d) = (hour_secs.max(1.0), day_secs.max(1.0));
    [
        e.hour.cpu_s / h / HOUR_CORES,
        e.day.cpu_s / d / DAY_CORES,
        e.hour.written / HOUR_WRITTEN,
        e.day.written / DAY_WRITTEN,
        e.hour.read / HOUR_READ,
        e.day.read / DAY_READ,
        e.hour.mem_secs / h / HOUR_MEM,
    ]
    .into_iter()
    .fold(0.0, f64::max)
}

pub fn build(records: &[Record], permits: &[Permit], now_ms: i64) -> Report {
    let day: Vec<&Record> = records.iter().filter(|r| r.end_ms > now_ms - DAY_MS).collect();
    let in_hour = |r: &Record| r.end_ms > now_ms - HOUR_MS;
    let secs = |keep: &dyn Fn(&Record) -> bool| day.iter().filter(|r| keep(r)).map(|r| r.secs).sum::<f64>();
    let (hour_secs, day_secs) = (secs(&in_hour), secs(&|_| true));

    // A permit may cover only part of an owner's work, so the two parts are judged apart.
    type Parts = BTreeMap<String, f64>;
    let mut groups: BTreeMap<(String, Option<String>), (Entry, Parts)> = BTreeMap::new();
    let mut hour_known_s = 0.0;
    for r in &day {
        let mut cpu_here: BTreeMap<(String, Option<String>), f64> = BTreeMap::new();
        for row in &r.rows {
            let permit = covering(permits, &row.who, &row.what, now_ms);
            let key = (row.who.clone(), permit.map(|p| p.pattern.clone()));
            *cpu_here.entry(key.clone()).or_default() += row.cpu_s;
            let (entry, parts) = groups.entry(key).or_insert_with(|| {
                let (hour, day) = (Sum::default(), Sum::default());
                let who = row.who.clone();
                (Entry { who, hour, day, top: vec![], reasons: vec![], permit: permit.cloned() }, Parts::new())
            });
            for (sum, counted) in [(&mut entry.day, true), (&mut entry.hour, in_hour(r))] {
                if counted {
                    sum.cpu_s += row.cpu_s;
                    sum.read += row.read as f64;
                    sum.written += row.written as f64;
                    sum.mem_secs += row.mem as f64 * r.secs;
                }
            }
            if in_hour(r) {
                hour_known_s += row.cpu_s;
            }
            // One second of CPU weighs as much as 100 MB of disk when naming the main work.
            *parts.entry(row.what.clone()).or_default() += row.cpu_s + (row.read + row.written) as f64 / 1e8;
        }
        for (key, cpu) in cpu_here {
            if cpu >= r.secs * 0.05 {
                if let Some((entry, _)) = groups.get_mut(&key) {
                    entry.day.active_secs += r.secs;
                }
            }
        }
    }

    let mut entries: Vec<Entry> = groups
        .into_values()
        .map(|(mut e, parts)| {
            e.reasons = reasons(&e.hour, hour_secs, &e.day, day_secs);
            let total: f64 = parts.values().sum();
            let mut parts: Vec<_> = parts.into_iter().filter(|(_, w)| *w >= total * 0.15).collect();
            parts.sort_by(|a, b| b.1.total_cmp(&a.1));
            e.top = parts.into_iter().take(3).map(|(name, _)| name).collect();
            e
        })
        .collect();
    entries.sort_by(|a, b| weight(b, hour_secs, day_secs).total_cmp(&weight(a, hour_secs, day_secs)));

    let busy: Vec<f64> = day.iter().filter(|r| in_hour(r)).filter_map(|r| r.busy_s).collect();
    Report {
        now_ms,
        last_ms: day.iter().map(|r| r.end_ms).max(),
        hour_secs,
        day_secs,
        cores: day.last().map_or(0, |r| r.cores),
        hour_busy_s: (!busy.is_empty()).then(|| busy.iter().sum()),
        hour_known_s,
        entries,
    }
}

/// "23.12 02:40" for a UTC time and the offset of the local zone.
pub fn clock(ms: i64, offset_s: i64) -> String {
    let local = ms.div_euclid(1000) + offset_s;
    let (days, secs) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let (_, month, day) = civil(days);
    format!("{day:02}.{month:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// Year, month and day of a day number since 1970-01-01.
pub fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, doy - (153 * mp + 2) / 5 + 1)
}

pub fn until(p: &Permit, offset_s: i64) -> String {
    let end = p.until_ms.map_or("без срока".to_string(), |ms| format!("до {}", clock(ms, offset_s)));
    let why = if p.why.is_empty() { String::new() } else { format!(" ({})", p.why) };
    format!("разрешено {end}{why}")
}

fn usage(e: &Entry, r: &Report) -> String {
    let h = r.hour_secs.max(1.0);
    format!(
        "процессор {}, запись {}, чтение {}, память {}",
        cores_text(e.hour.cpu_s / h),
        bytes(e.hour.written),
        bytes(e.hour.read),
        bytes(e.hour.mem_secs / h)
    )
}

fn main_work(e: &Entry) -> String {
    let top: Vec<&str> = e.top.iter().map(String::as_str).filter(|t| *t != "прочее").collect();
    if top.is_empty() { String::new() } else { format!("\n   в основном: {}", top.join("; ")) }
}

pub fn text(host: &str, r: &Report, offset_s: i64) -> String {
    let Some(last) = r.last_ms else {
        return format!("{host}: замеров за сутки нет. Проверьте: loadwatch status\n");
    };
    let mut out = format!("{host}, {}. История: {}.\n", clock(last, offset_s), span(r.day_secs));
    if r.now_ms - last > 15 * 60_000 {
        out += "Внимание: свежих замеров нет больше 15 минут, данные старые.\n";
    }
    if let Some(busy) = r.hour_busy_s {
        let known = (r.hour_known_s / busy.max(0.01) * 100.0).min(100.0);
        let cores = cores_text(busy / r.hour_secs.max(1.0));
        out += &format!("Занято {cores} из {} (в среднем за {}), опознано {known:.0}%.\n", r.cores, span(r.hour_secs));
    }
    let over: Vec<&Entry> = r.entries.iter().filter(|e| !e.reasons.is_empty() && e.permit.is_none()).collect();
    out += if over.is_empty() { "\nНикто не превышает пороги.\n" } else { "\nПревышают пороги:\n" };
    for (i, e) in over.iter().enumerate() {
        out += &format!("{}. {}: {}{}\n", i + 1, e.who, e.reasons.join("; "), main_work(e));
    }
    // An allowed load stays visible even when it is quiet now.
    let allowed: Vec<(&Entry, &Permit)> = r.entries.iter().filter_map(|e| Some((e, e.permit.as_ref()?))).collect();
    if !allowed.is_empty() {
        out += "\nРазрешённые:\n";
        for (e, p) in allowed {
            out += &format!("- {}: {}; {}{}\n", e.who, until(p, offset_s), usage(e, r), main_work(e));
        }
    }
    out += &format!("\nБлижайшие ниже порога, за {}:\n", span(r.hour_secs));
    for e in r.entries.iter().filter(|e| e.reasons.is_empty() && e.permit.is_none()).take(5) {
        out += &format!("- {}: {}\n", e.who, usage(e, r));
    }
    out
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
