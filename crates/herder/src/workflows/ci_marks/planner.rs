use super::{conditions::*, model::*, NAME};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const WAIT_PREFIX: &str = "CI-метки ждут: ";

fn clean(s: &str, max: usize) -> String {
    let line: String = s
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    line.trim().chars().take(max).collect()
}

fn label(mark: &Mark) -> Option<&'static str> {
    Some(match mark.kind.as_str() {
        "remove" => "Убрать",
        "frozen" => "Заменить",
        "change" => "Изменить",
        "no-new-use" => "Убрать оставшиеся применения",
        "count" => "Довести счётчик",
        "grow" => "Добавить недостающее",
        _ => return None,
    })
}

fn facts(track: &Track) -> String {
    let m = &track.mark;
    let number = |n: Option<u64>| n.map_or_else(|| "не измерено".into(), |n| n.to_string());
    format!("Метка {}: {}\nМесто: {}; замена: {}.\nСтрок: {}; применений: {}; счётчик: {}.\nПоследнее изменение: {}; переносов: {}.",
        m.id, clean(&m.text, 350), clean(&m.r#where, 200), clean(m.to.as_deref().unwrap_or("не указана"), 200),
        m.scope_lines, number(m.uses_left), number(m.count), track.last_change, m.moved)
}

fn note(previous: &str, old: &str, block: &str) -> String {
    if previous.contains(block) {
        return previous.into();
    }
    let base = if old.is_empty() {
        previous.into()
    } else {
        previous.replacen(old, "", 1)
    };
    if base.trim().is_empty() {
        block.into()
    } else {
        format!("{}\n\n{block}", base.trim_end())
    }
}

fn valid(report: &Report) -> bool {
    let mut ids = BTreeSet::new();
    slug(&report.repo)
        && sha(&report.commit)
        && report.parent.as_deref().is_none_or(sha)
        && report.marks.iter().all(|m| ids.insert(&m.id))
}
fn valid_mark(repo: &str, mark: &Mark) -> bool {
    slug(&mark.id)
        && target(repo, mark).len() <= 128
        && mark.size.is_some()
        && label(mark).is_some()
        && mark.problems.is_empty()
        && mark.item.as_deref().is_none_or(slug)
        && mark.parent.as_deref().is_none_or(slug)
}

fn update_evidence(metrics: &mut Metrics, events: &[Evidence]) {
    for event in events {
        if event.id.is_empty()
            || event.id.len() > 160
            || metrics.policy_events.contains_key(&event.id)
        {
            continue;
        }
        metrics
            .policy_events
            .insert(event.id.clone(), event.clone());
        let counter = match &event.outcome {
            Some(Outcome::Red) => event
                .rule
                .as_ref()
                .map(|key| (&mut metrics.reds_by_rule, key)),
            Some(Outcome::Fixed) => event
                .rule
                .as_ref()
                .map(|key| (&mut metrics.fixes_by_rule, key)),
            Some(Outcome::Exemption) => event
                .mark
                .as_ref()
                .map(|key| (&mut metrics.exemptions_by_mark, key)),
            None => None,
        };
        if let Some((counts, key)) = counter {
            *counts.entry(key.clone()).or_default() += 1;
        }
        metrics.frozen_lines_added = metrics
            .frozen_lines_added
            .saturating_add(event.frozen_lines_added);
    }
}

struct Entry<'a> {
    mark: &'a Mark,
    wait: Wait<'a>,
    urgent: bool,
    late: bool,
}

/// Reconcile one complete scanner snapshot against the current goal list.
/// Neither the current clock nor any I/O is consulted inside the planner.
pub(super) fn plan(report: &Report, items: &[Item], state: &State, now: u64) -> Plan {
    let mut out = Plan {
        next: state.clone(),
        actions: vec![],
        overdue: vec![],
        warnings: vec![],
        verified: false,
    };
    if !valid(report) {
        out.warnings.push("Некорректный отчёт CI-меток".into());
        return out;
    }
    out.verified = true;
    let items: BTreeMap<_, _> = items.iter().map(|i| (i.id.as_str(), i)).collect();
    let mut groups = BTreeMap::<String, Vec<Entry<'_>>>::new();
    let mut dirs = BTreeMap::<&str, (u64, u64, u64)>::new();
    let known: BTreeSet<_> = report.marks.iter().map(|m| m.id.as_str()).collect();
    let complete = report.marks.iter().all(|m| valid_mark(&report.repo, m));

    for mark in &report.marks {
        if !valid_mark(&report.repo, mark) {
            out.warnings
                .push(format!("Метка {} не прошла проверку", clean(&mark.id, 80)));
            continue;
        }
        let old = state.tracks.get(&mark.id);
        if old.is_some_and(|t| t.removed.is_some()) {
            out.warnings.push(format!(
                "Удалённая метка {} появилась снова; нужен новый ID",
                mark.id
            ));
            continue;
        }
        let wait = condition(report, mark, &items);
        let fired = old
            .filter(|t| t.mark.when == mark.when)
            .and_then(|t| t.fired)
            .or_else(|| matches!(wait, Wait::Ready).then_some(now));
        let track = Track {
            mark: mark.clone(),
            first: old.map_or(now, |t| t.first),
            fired,
            asked: old.is_some_and(|t| t.asked),
            removed: None,
            last_seen: report.commit.clone(),
            last_change: old
                .filter(|t| t.mark == *mark)
                .map_or_else(|| report.commit.clone(), |t| t.last_change.clone()),
        };
        let (urgent, late) = deadline(&track, now, &state.lead);
        out.next.tracks.insert(mark.id.clone(), track);
        out.next
            .metrics
            .moved_by_mark
            .insert(mark.id.clone(), mark.moved);
        let id = target(&report.repo, mark);
        if late && !items.get(id.as_str()).is_some_and(|i| closed(i)) {
            out.overdue.push(id.clone());
        }
        groups.entry(id).or_default().push(Entry {
            mark,
            wait,
            urgent,
            late,
        });
        if let Some(parent) = &mark.parent {
            let count = dirs.entry(parent).or_default();
            count.0 += 1;
            count.1 = count.1.saturating_add(mark.scope_lines);
            count.2 = count
                .2
                .saturating_add(mark.count.or(mark.uses_left).unwrap_or(0));
        }
    }

    // Only the exact first-parent transition proves which commit removed a mark.
    for (id, old) in &state.tracks {
        if known.contains(id.as_str()) || old.removed.is_some() {
            continue;
        }
        if !complete || report.parent.as_deref() != Some(old.last_seen.as_str()) {
            out.warnings
                .push(format!("Нет точного коммита удаления {id}"));
            continue;
        }
        if let Some(parent) = &old.mark.parent {
            dirs.entry(parent).or_default();
        }
        if let Some(track) = out.next.tracks.get_mut(id) {
            track.removed = Some(report.commit.clone());
        }
        if let (Some(size), Some(fired)) = (old.mark.size, old.fired) {
            out.next
                .metrics
                .days_to_gone
                .entry(size)
                .or_default()
                .insert(id.clone(), now.saturating_sub(fired) as f64 / DAY as f64);
        }
        groups.entry(target(&report.repo, &old.mark)).or_default();
    }

    // Keep retrying a receipted removal if the assignment prevented closure.
    for track in out.next.tracks.values().filter(|t| t.removed.is_some()) {
        let id = target(&report.repo, &track.mark);
        if items.contains_key(id.as_str()) {
            groups.entry(id).or_default();
        }
    }

    let mut fields_by_id = BTreeMap::<String, Map<String, Value>>::new();
    for (id, entries) in groups {
        let item = items.get(id.as_str()).copied();
        let related: Vec<_> = out
            .next
            .tracks
            .values()
            .filter(|t| target(&report.repo, &t.mark) == id)
            .collect();
        let adopted = related.iter().any(|t| t.mark.item.is_some());
        if (adopted || entries.is_empty()) && item.is_none() {
            if adopted && !entries.is_empty() {
                out.warnings.push(format!("Нет дела для метки: {id}"));
            }
            continue;
        }
        if !adopted && item.is_some_and(|i| i.from != NAME) {
            out.warnings.push(format!("ID занят другим делом: {id}"));
            continue;
        }
        let missing = related
            .iter()
            .filter(|t| t.removed.is_none())
            .count()
            .saturating_sub(entries.len());
        let managed = state.managed.get(&id).cloned().unwrap_or_default();
        let mut block = vec!["CI-метки (данные из main):".to_owned()];
        for e in &entries {
            let reading = facts(&out.next.tracks[&e.mark.id]);
            let status = match (&e.wait, e.mark.when.as_deref()) {
                (Wait::Ready, Some(w)) => format!("Условие выполнено: {}.", clean(w, 120)),
                (Wait::Ready, None) => "Открыта без условия.".into(),
                (_, Some(w)) => format!("Ожидание: {}.", clean(w, 120)),
                _ => String::new(),
            };
            let urgent = if e.late {
                " Срочно: срок прошёл."
            } else if e.urgent {
                " Срочно: срок близок."
            } else {
                ""
            };
            block.push(format!("{reading}\n{status}{urgent}"));
        }
        for t in &related {
            if let Some(commit) = &t.removed {
                block.push(format!("Метка {} удалена коммитом {commit}.", t.mark.id));
            }
        }
        block.push(format!("Меток осталось: {}.", entries.len() + missing));
        let block = block.join("\n");
        let fields = fields_by_id.entry(id.clone()).or_default();
        let mut applied = managed.clone();
        let replan = item.is_none_or(|i| i.state == "open");
        if let Some(first) = entries.first().filter(|_| !adopted) {
            let m = first.mark;
            if item.is_none_or(|i| i.state == "open" && i.assignee.is_none()) {
                if item.is_none() {
                    fields.insert("state".into(), json!("open"));
                    fields.insert("gain".into(), json!("upkeep"));
                }
                if item.is_none_or(|i| i.size != m.size) {
                    fields.insert("size".into(), json!(m.size));
                }
                let parent = m.parent.as_deref().filter(|p| *p != id);
                if item.and_then(|i| i.parent.as_deref()) != parent {
                    fields.insert("parent".into(), json!(parent.unwrap_or_default()));
                }
                let title = clean(&format!("{}: {}", label(m).unwrap_or("Метка"), m.text), 80);
                let text = facts(&out.next.tracks[&m.id]);
                let check = format!(
                    "Метка {} исчезла из main.{}",
                    m.id,
                    m.done
                        .as_ref()
                        .map_or_else(String::new, |d| format!(" Проверка: {}.", clean(d, 200)))
                );
                for (field, next, prior) in [
                    ("title", title, item.and_then(|i| i.title.as_ref())),
                    ("text", text, item.and_then(|i| i.text.as_ref())),
                    ("check", check, item.and_then(|i| i.check.as_ref())),
                ] {
                    if Some(&next) != prior {
                        fields.insert(field.into(), json!(next));
                    }
                }
            }
        }

        // Do not change an owner's outstanding direction instruction as a side effect of a note.
        let prior_note = item.and_then(|i| i.note.as_deref()).unwrap_or_default();
        if item.is_none_or(|i| i.owner_said.is_none()) {
            let next_note = note(prior_note, &managed.block, &block);
            if next_note != prior_note {
                fields.insert("note".into(), json!(next_note));
            }
            applied.block = block;
        }
        if entries.is_empty() && missing == 0 && !adopted && item.is_some_and(|i| !closed(i)) {
            fields.insert(
                "note".into(),
                json!(note(prior_note, &managed.block, &applied.block)),
            );
            fields.insert("state".into(), json!("done"));
        }
        if replan && missing == 0 {
            let after = item.map_or(&[][..], |i| i.after.as_slice());
            let mut external: Vec<_> = after
                .iter()
                .filter(|v| !managed.after.contains(v))
                .cloned()
                .collect();
            let until = item.and_then(|i| i.until.as_deref()).unwrap_or_default();
            let base_until = if until.starts_with(WAIT_PREFIX) {
                ""
            } else {
                until
                    .split_once(&format!("; {WAIT_PREFIX}"))
                    .map_or(until, |(base, _)| base)
            };
            let mut deps = BTreeSet::new();
            let mut reasons = Vec::new();
            if entries.iter().all(|e| !matches!(e.wait, Wait::Ready)) {
                for e in &entries {
                    match &e.wait {
                        Wait::After(dep) if !external.contains(dep) => {
                            deps.insert(dep.clone());
                        }
                        Wait::Until(w) => reasons.push(*w),
                        _ => (),
                    }
                }
            }
            applied.after = deps.into_iter().collect();
            external.extend(applied.after.iter().cloned());
            if external != after {
                fields.insert("after".into(), json!(external));
            }
            let mut next_until = base_until.to_owned();
            if !reasons.is_empty() && next_until.len() + WAIT_PREFIX.len() + 8 < 200 {
                if !next_until.is_empty() {
                    next_until.push_str("; ");
                }
                next_until.push_str(WAIT_PREFIX);
                let reasons = clean(&reasons.join(", "), 160);
                next_until
                    .push_str(&reasons[..reasons.floor_char_boundary(200 - next_until.len())]);
            }
            if next_until != until {
                fields.insert(
                    "untilExternal".into(),
                    json!(next_until.contains(WAIT_PREFIX)),
                );
                fields.insert("until".into(), json!(next_until));
            }
        }
        let urgent = entries.iter().any(|e| e.urgent);
        let was_urgent = item.is_some_and(|i| i.urgent);
        if !item.is_some_and(closed)
            && (urgent && !was_urgent || !urgent && was_urgent && managed.urgent && missing == 0)
        {
            fields.insert("urgent".into(), json!(urgent));
            applied.urgent = urgent;
        }

        for e in entries.iter().filter(|e| e.mark.moved >= 2) {
            let t = out.next.tracks.get_mut(&e.mark.id).expect("live track");
            if t.asked {
                continue;
            }
            let question = format!("Срок метки {} переносили дважды. Что сделать?", e.mark.id);
            let seen =
                |old: Option<&Value>| old.is_some_and(|q| q["by"] == NAME && q["text"] == question);
            if item.is_some_and(|i| seen(i.question.as_ref()) || seen(i.answered.as_ref())) {
                t.asked = true;
            } else if item
                .is_none_or(|i| i.state == "open" && i.question.is_none() && i.assignee.is_none())
                && !fields.contains_key("question")
            {
                fields.insert("question".into(), json!({"text":question,"options":["Сделать сейчас","Отложить ещё","Отказаться"]}));
                t.asked = true;
            }
        }
        out.next.managed.insert(id, applied);
    }

    if complete {
        for parent in state
            .tracks
            .values()
            .filter_map(|t| t.mark.parent.as_deref())
        {
            dirs.entry(parent).or_default();
        }
        for (parent, (marks, lines, uses)) in dirs {
            let measure = json!({"what":"Оставшаяся работа по CI-меткам","now":format!("Меток: {marks}; строк: {lines}; использований: {uses}")});
            if items.get(parent).is_some_and(|i| {
                i.measure
                    .as_ref()
                    .is_none_or(|m| m["what"] != measure["what"] || m["now"] != measure["now"])
            }) {
                fields_by_id
                    .entry(parent.into())
                    .or_default()
                    .insert("measure".into(), measure);
            }
            let day = now / DAY;
            out.next
                .metrics
                .direction_weeks
                .entry(parent.into())
                .or_default()
                .insert(day.saturating_sub((day + 3) % 7), marks);
        }
    }
    update_evidence(&mut out.next.metrics, &report.policy);
    out.next.latest = Some(report.clone());
    out.overdue.sort();
    out.overdue.dedup();
    out.actions = fields_by_id
        .into_iter()
        .filter(|(_, fields)| !fields.is_empty())
        .map(|(id, fields)| Action { id, fields })
        .collect();
    out
}
