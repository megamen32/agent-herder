//! Read a single scheduling snapshot per topic, then explain its items without
//! fetching live API data or asking the planner. The inspector uses this too.
use super::{decide, Deferral, Facts, Kind, Why, MINUTE, QUIET_HOURS};
use crate::application::coordination::{
    channel::{
        blocked, parse_due, standing, task_key, tree, unmet, waited_for, waits_for_time, Channel,
        GoalState, Size, Standing, Task,
    },
    goal_brief,
    hand_out::{self, Slots},
    worker_models::{Place, WorkerModels},
};
use std::{cmp::Reverse, collections::{BTreeMap, BinaryHeap}};

pub(in crate::application::coordination) type Durations = BTreeMap<Size, i64>;

struct Candidate {
    kind: Kind,
    at: Option<i64>,
    route: Option<Vec<Place>>,
}

fn stopped(kind: Kind) -> Candidate {
    Candidate {
        kind,
        at: None,
        route: None,
    }
}

fn candidate(
    topic: &str,
    task: &Task,
    folder: Option<&str>,
    models: &WorkerModels,
    slots: &Slots,
) -> Candidate {
    if models.projects.get(topic).is_some_and(|p| !p.hand_out) {
        return stopped(Kind::Disabled);
    }
    let Some(folder) = folder else {
        return stopped(Kind::Folder);
    };
    let Some(size) = task.size else {
        return stopped(Kind::NoSize);
    };
    let steps = hand_out::steps(models, topic, task);
    let names = hand_out::every_name(models, &steps, hand_out::names(models, topic, task, size));
    let route = hand_out::in_folder(models, hand_out::route_for(models, topic, task, &names), folder);
    if route.is_empty() {
        return stopped(Kind::NoModel);
    }
    if let Some(ready) = slots.fitting(route.clone(), task.urgent)
        && (ready.iter().any(|place| place.members.is_empty()) || slots.by_member(&ready))
    {
        return Candidate {
            kind: Kind::Queue,
            at: None,
            route: Some(ready),
        };
    }
    let delay = slots.route_delay(&route, task.urgent);
    Candidate {
        kind: delay.kind,
        at: delay.at,
        route: None,
    }
}

fn checks_note(note: &str) -> bool {
    note.starts_with("GitHub compiles its draft PR:") || note.starts_with("PR checks are running")
}

fn actor(name: &str) -> String {
    if name.eq_ignore_ascii_case("owner") {
        "вы".into()
    } else if name == "herder" || hand_out::is_hands(name) {
        "пастух".into()
    } else if name == "coordinator" {
        "координатор проекта".into()
    } else if name.contains([':', '/']) {
        "исполнитель".into()
    } else {
        name.into()
    }
}

/// Only the owner's recorded words are quoted. Machine/agent notes are inputs,
/// not display copy: a retry interval must not expose an error or internal id.
fn deferral(task: &Task, now: i64) -> Option<Deferral> {
    if task.goal.state != GoalState::Open || (!waits_for_time(task, now) && task.until.is_none()) {
        return None;
    }
    let (writer, note) = task
        .deferral
        .as_ref()
        .map_or(("", None), |(who, note)| (who.as_str(), note.as_deref()));
    let who = if writer.is_empty() {
        "неизвестно кто".into()
    } else {
        actor(writer)
    };
    let condition = task.until.as_ref().map(|value| {
        if who == "вы" {
            value.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            String::new()
        }
    });
    let reason = match note {
        Some(note) if checks_note(note) => Some("идут проверки GitHub".into()),
        Some(note) if who == "вы" => Some(note.split_whitespace().collect::<Vec<_>>().join(" ")),
        Some(note) if who == "пастух" && note.starts_with("Not started, the place stayed busy") => {
            Some("место было занято".into())
        }
        _ if condition.is_none() => Some("причина не указана".into()),
        _ => None,
    };
    Some(Deferral {
        who,
        condition,
        reason,
        date: task
            .due
            .as_deref()
            .and_then(parse_due)
            .filter(|at| *at > now),
    })
}

fn named_item(task: &Task) -> String {
    let title = goal_brief::title(task);
    if title.is_empty()
        || (task.title.is_none() && !title.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)))
    {
        "Дело без названия".into()
    } else {
        title
    }
}

fn remaining(task: &Task, durations: &Durations, now: i64) -> Option<i64> {
    let elapsed = now.checked_sub(parse_due(task.holder_started_at.as_deref()?)?)?;
    let typical = *durations.get(&task.size?)?;
    (elapsed >= 0 && elapsed < typical).then_some(typical.saturating_sub(elapsed))
}

struct Observation {
    dependencies: Vec<(String, String)>,
    facts: Facts,
    duration: Option<i64>,
}

fn base_facts(
    channel: &Channel,
    topic: &str,
    task: &Task,
    state: Standing,
    slots: &Slots,
    now: i64,
) -> Facts {
    use blocked::Handler;
    let handler = blocked::handler(channel, topic, task, now);
    let owner = matches!(handler, Some(Handler::Owner))
        || (handler.is_none()
            && (task.needs_owner
                || (task.remind
                    && task.goal.state == GoalState::Open
                    && !waits_for_time(task, now))
                || (tree::branch(channel, task)
                    && tree::need(channel, task, now) == tree::Need::Owner)));
    let blocked = handler.and_then(|handler| match handler {
        Handler::Owner => None,
        Handler::Follower { name } | Handler::Planner { name } | Handler::Coordinator { name } => {
            Some(actor(name))
        }
    });
    // Workflows record that their worker already answered, while GitHub is
    // still being watched. A dependency may require the merge as well.
    let waiting_pr = task.goal.state == GoalState::Active && slots.only_waits(topic, task);
    let merge = waiting_pr && waited_for(channel, &task.id);
    let deferred = deferral(task, now);
    let checks = waiting_pr && !merge;
    let running =
        task.assignee.is_some() && task.goal.state == GoalState::Active && state != Standing::Free;
    let silent = running
        .then(|| {
            let holder = task.assignee.as_deref()?;
            let elapsed = now.saturating_sub(parse_due(task.holder_at.as_deref()?)?);
            let hours = elapsed / (60 * MINUTE);
            (hours >= QUIET_HOURS).then(|| (actor(holder), hours))
        })
        .flatten();
    let offered = (state == Standing::Asked)
        .then(|| task.assignee.as_deref().map(actor))
        .flatten();
    Facts {
        closed: state == Standing::Closed,
        owner,
        deferred,
        checks,
        merge,
        running,
        silent,
        blocked,
        offered,
        ..Facts::default()
    }
}

/// If the project is overbooked, early releases only make up the excess.
/// Unknown releases cannot count toward opening a place.
fn room_at(places: &[Option<i64>], limit: usize) -> Option<(usize, i64)> {
    if limit == 0 {
        return None;
    }
    let excess = places.len().saturating_sub(limit);
    let known = places
        .iter()
        .enumerate()
        .filter_map(|(i, at)| Some((i, (*at)?)));
    if excess == 0 {
        return known.min_by_key(|&(i, at)| (at, i));
    }
    let mut known: Vec<_> = known.collect();
    if excess >= known.len() {
        return None;
    }
    let (_, release, _) = known.select_nth_unstable_by_key(excess, |&(i, at)| (at, i));
    Some(*release)
}

fn through_queue(places: &mut [Option<i64>], limit: usize, duration: Option<i64>) -> Option<i64> {
    let (i, start) = room_at(places, limit)?;
    places[i] = duration.map(|ms| start.saturating_add(ms));
    Some(start)
}

fn reserve_urgent(places: &mut Vec<Option<i64>>, next: i64, duration: Option<i64>) {
    let release = duration.map(|ms| next.saturating_add(ms));
    if let Some(place) = places.iter_mut().find(|place| **place == Some(next)) {
        *place = release;
    } else {
        places.push(release);
    }
}

/// Forecast ordinary starts once both a project place and the account are
/// available. Account gates cannot reserve a place before opening; among
/// eligible items the original queue order still decides.
fn after_gates<'a>(
    places: &mut [Option<i64>],
    limit: usize,
    waiting: &[(i64, &'a str, Option<i64>)],
) -> Vec<(&'a str, i64)> {
    let mut gates: Vec<_> = (0..waiting.len()).collect();
    gates.sort_unstable_by_key(|&i| (waiting[i].0, i));
    let mut gates = gates.into_iter().peekable();
    let mut eligible = BinaryHeap::<Reverse<usize>>::new();
    let mut planned = Vec::new();
    let mut time = i64::MIN;
    while let Some((place, room)) = room_at(places, limit) {
        time = time.max(room);
        if eligible.is_empty() {
            let Some(&next) = gates.peek() else { break };
            time = time.max(waiting[next].0);
        }
        while let Some(&i) = gates.peek().filter(|&&i| waiting[i].0 <= time) {
            gates.next();
            eligible.push(Reverse(i));
        }
        let Some(Reverse(i)) = eligible.pop() else { break };
        let (_, key, duration) = waiting[i];
        places[place] = duration.map(|ms| time.saturating_add(ms));
        planned.push((key, time));
    }
    planned
}

fn annotate_queue(
    channel: &Channel,
    topic: &str,
    models: &WorkerModels,
    slots: &Slots,
    now: i64,
    observations: &mut BTreeMap<String, Observation>,
    candidates: &BTreeMap<String, Candidate>,
) {
    // The automatic workflow calls goal_list(start: 100). Count the same
    // holders and use the same ordering as that call.
    let limit = hand_out::limit(models, topic, false, 100);
    let mut places: Vec<_> = channel
        .tasks
        .values()
        .filter(|task| hand_out::occupied(channel, topic, models, slots, task, now))
        .map(|task| {
            let o = &observations[&task_key(&task.id)];
            (o.facts.silent.is_none() && o.facts.running)
                .then_some(o.duration)
                .flatten()
                .map(|ms| now.saturating_add(ms))
        })
        .collect();
    let busy = places.len();
    let next = now.saturating_add(MINUTE);
    let idle = limit.saturating_sub(busy).min(candidates.len());
    places.resize(busy.saturating_add(idle), Some(next));
    let initial = room_at(&places, limit).map(|(_, at)| at);
    let mut simulated = slots.clone();
    let mut future = Vec::new();
    for (key, task) in hand_out::queue_order(
        channel,
        candidates.keys().filter_map(|key| {
            let task = &channel.tasks[key];
            (standing(channel, task, now) == Standing::Free).then_some((key, task))
        }),
    ) {
        let o = observations.get_mut(key).expect("known task");
        let c = &candidates[key];
        let ready = c
            .route
            .as_ref()
            .and_then(|route| simulated.fitting(route.clone(), task.urgent));
        let by_member = ready
            .as_ref()
            .is_some_and(|route| simulated.by_member(route));
        let full = !task.urgent && !by_member && busy >= limit;
        if full
            && !matches!(
                c.kind,
                Kind::Disabled | Kind::Folder | Kind::NoModel | Kind::NoSize
            )
        {
            o.facts.admission = Some(Kind::Places);
        }
        if c.route.is_none() {
            if let Some(at) = c.at {
                let ready_at = at.saturating_add(MINUTE).max(next);
                if task.urgent {
                    o.facts.estimate = Some(ready_at);
                } else {
                    future.push((ready_at, key.as_str(), o.duration));
                }
            }
            continue;
        }
        // Account capacity/pacing may be consumed by an item earlier in the
        // queue. Do not promise the next minute after that happens.
        if let Some(route) = ready {
            if !by_member && !task.urgent
                && room_at(&places, limit).is_none_or(|(_, room)| room > next)
            {
                future.push((next, key.as_str(), o.duration));
                continue;
            }
            let start = if by_member {
                Some(next)
            } else if task.urgent {
                reserve_urgent(&mut places, next, o.duration);
                Some(next)
            } else {
                through_queue(&mut places, limit, o.duration)
            };
            o.facts.estimate = start;
            if start == Some(next) {
                simulated.take(&route);
            }
        }
        if o.facts.estimate.is_none() && !full {
            o.facts.admission = Some(Kind::Places);
        }
    }
    for (key, at) in after_gates(&mut places, limit, &future) {
        observations.get_mut(key).expect("known task").facts.estimate = Some(at);
    }
    for (_, key, _) in future {
        let o = observations.get_mut(key).expect("known task");
        if o.facts.estimate.is_none() && o.facts.admission == Some(Kind::Queue) {
            o.facts.admission = Some(Kind::Places);
        }
    }
    // A due/dependent item isn't in today's ready queue. Current known room
    // is a lower bound, not a reservation on that future date.
    for (key, c) in candidates {
        let o = observations.get_mut(key).expect("known task");
        if o.facts.deferred.is_some() || !o.dependencies.is_empty() {
            let at = c.at.or(c.route.as_ref().map(|_| next));
            let room = if channel.tasks[key].urgent {
                Some(next)
            } else {
                initial
            };
            o.facts.estimate = at.zip(room).map(|(at, room)| at.max(room));
        }
    }
}

fn fill(
    key: &str,
    all: &BTreeMap<String, Observation>,
    now: i64,
    cache: &mut BTreeMap<String, Option<i64>>,
) -> Option<i64> {
    if let Some(at) = cache.get(key) {
        return *at;
    }
    let o = all.get(key)?;
    // An in-flight marker also makes a malformed dependency cycle unknown.
    cache.insert(key.into(), None);
    let dependencies = o
        .dependencies
        .iter()
        .map(|(key, name)| (name.clone(), fill(key, all, now, cache)))
        .collect();
    let facts = Facts {
        dependencies,
        ..o.facts.clone()
    };
    let result = facts.finish(now, o.duration);
    cache.insert(key.into(), result);
    result
}

pub(in crate::application::coordination) struct Snapshot(BTreeMap<String, Why>);

impl Snapshot {
    pub(super) fn from_observations<'a>(
        channel: &Channel,
        topic: &str,
        models: &WorkerModels,
        slots: &Slots,
        durations: Option<&Durations>,
        now: i64,
        folder: impl Fn(&str) -> Option<&'a str>,
    ) -> Self {
        let mut observed = BTreeMap::new();
        let mut candidates = BTreeMap::new();
        for (key, task) in &channel.tasks {
            let state = standing(channel, task, now);
            if state == Standing::Closed {
                continue;
            }
            let mut facts = base_facts(channel, topic, task, state, slots, now);
            let dependencies: Vec<_> = unmet(channel, task)
                .iter()
                .map(|t| {
                    let name = named_item(t);
                    (task_key(&t.id), name)
                })
                .collect();
            if !facts.closed && !facts.running && !facts.owner && facts.blocked.is_none() {
                facts.admission = Some(match state {
                    Standing::Branch | Standing::Decide => Kind::Planning,
                    Standing::Asked => Kind::Offered,
                    _ => {
                        let c = candidate(topic, task, folder(key), models, slots);
                        let kind = c.kind;
                        candidates.insert(key.clone(), c);
                        kind
                    }
                });
            }
            let duration = durations.and_then(|durations| {
                if facts.running {
                    remaining(task, durations, now)
                } else {
                    durations.get(&task.size?).copied()
                }
            });
            observed.insert(
                key.clone(),
                Observation {
                    facts,
                    dependencies,
                    duration,
                },
            );
        }
        annotate_queue(
            channel,
            topic,
            models,
            slots,
            now,
            &mut observed,
            &candidates,
        );
        if durations.is_none() {
            for o in observed.values_mut() {
                o.facts.estimate = None;
            }
        }
        let mut cache = BTreeMap::new();
        Self(
            observed
                .iter()
                .filter_map(|(key, o)| {
                    let dependencies = o
                        .dependencies
                        .iter()
                        .map(|(key, name)| (name.clone(), fill(key, &observed, now, &mut cache)))
                        .collect();
                    let facts = Facts {
                        dependencies,
                        ..o.facts.clone()
                    };
                    decide(&facts, now).map(|why| (key.clone(), why))
                })
                .collect(),
        )
    }

    pub(in crate::application::coordination) fn annotate(
        &self,
        task: &Task,
        value: &mut serde_json::Value,
    ) {
        if let Some(why) = self.get(&task.id) {
            value["why"] = serde_json::json!(why);
        }
    }

    pub(in crate::application::coordination) fn get(&self, id: &str) -> Option<&Why> {
        self.0.get(&task_key(id))
    }
}

#[cfg(test)]
#[path = "observe_tests.rs"]
mod tests;
