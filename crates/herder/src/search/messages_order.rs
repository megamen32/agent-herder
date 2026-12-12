//! Pure ordering decisions for a native ordered window over sparse saved rows.
use super::IndexedMessage;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Plan {
    pub(super) messages: Vec<IndexedMessage>,
    pub(super) shifts: Vec<(String, u64)>,
    pub(super) force_partial: bool,
}

pub(super) fn required(occupied: &[(String, u64)], messages: &[IndexedMessage]) -> bool {
    let observed: BTreeSet<_> = messages.iter().map(|message| message.message_id.as_str()).collect();
    occupied.iter().any(|(id, number)| {
        !observed.contains(id.as_str())
            && messages.iter().any(|message| message.message_no == *number)
    })
}

fn known_updates(saved: &[(String, u64)], messages: &[IndexedMessage]) -> Plan {
    let numbers: BTreeMap<_, _> = saved.iter().map(|(id, number)| (id.as_str(), *number)).collect();
    Plan {
        messages: messages.iter().filter_map(|message| {
            numbers.get(message.message_id.as_str()).map(|number| {
                let mut message = message.clone();
                message.message_no = *number;
                message
            })
        }).collect(),
        shifts: Vec::new(),
        force_partial: true,
    }
}

/// Preserve both the saved ID order and the observed window's known anchors.
/// New IDs go immediately before their following anchor (or after the last
/// anchor). Only the suffix that needs room receives larger ordinals.
pub(super) fn reconcile(saved: &[(String, u64)], messages: &[IndexedMessage]) -> Plan {
    let known: BTreeMap<_, _> = saved.iter().enumerate()
        .map(|(index, (id, number))| (id.as_str(), (index, *number))).collect();
    let mut before = vec![Vec::new(); saved.len() + 1];
    let mut pending = Vec::new();
    let mut previous_anchor = None;
    for message in messages {
        if let Some(&(index, _)) = known.get(message.message_id.as_str()) {
            if previous_anchor.is_some_and(|previous| previous >= index) {
                return known_updates(saved, messages);
            }
            before[index].append(&mut pending);
            previous_anchor = Some(index);
        } else {
            pending.push(message.message_id.as_str());
        }
    }
    let Some(last_anchor) = previous_anchor else {
        return known_updates(saved, messages);
    };
    before[last_anchor + 1].append(&mut pending);
    let mut ids = Vec::with_capacity(saved.len() + messages.len());
    for (index, (id, _)) in saved.iter().enumerate() {
        ids.extend(before[index].iter().copied());
        ids.push(id.as_str());
    }
    ids.extend(before[saved.len()].iter().copied());
    let mut positions = BTreeMap::new();
    let mut previous = 0_u64;
    for id in ids {
        let Some(next) = previous.checked_add(1) else {
            return known_updates(saved, messages);
        };
        let number = next.max(known.get(id).map_or(0, |(_, number)| *number));
        if number > i64::MAX as u64 {
            return known_updates(saved, messages);
        }
        positions.insert(id, number);
        previous = number;
    }
    let mut planned = Vec::with_capacity(messages.len());
    for message in messages {
        let Some(number) = positions.get(message.message_id.as_str()) else {
            return known_updates(saved, messages);
        };
        let mut message = message.clone();
        message.message_no = *number;
        planned.push(message);
    }
    let observed: BTreeSet<_> = messages.iter().map(|message| message.message_id.as_str()).collect();
    let shifts = saved.iter().filter_map(|(id, old)| {
        let number = positions.get(id.as_str())?;
        (!observed.contains(id.as_str()) && old != number).then(|| (id.clone(), *number))
    }).collect();
    Plan { messages: planned, shifts, force_partial: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(items: &[(&str, u64)]) -> Vec<IndexedMessage> {
        items.iter().map(|(id, number)| IndexedMessage {
            message_id: (*id).into(), message_no: *number, role: "assistant".into(),
            text: "synthetic body".into(), finished_at: None, timestamp_ms: None, is_final: true,
        }).collect()
    }

    fn saved(items: &[(&str, u64)]) -> Vec<(String, u64)> {
        items.iter().map(|(id, number)| ((*id).into(), *number)).collect()
    }

    #[test]
    fn reconciliation_is_needed_only_for_an_external_slot_collision() {
        for (occupied, incoming, expected) in [
            (vec![("a1", 100)], vec![("u2", 100), ("a2", 101)], true),
            (vec![("a1", 100)], vec![("a1", 100), ("a2", 101)], false),
            (vec![("a1", 100), ("a2", 101)], vec![("a1", 101), ("a2", 100)], false),
            (vec![("a1", 100)], vec![("u2", 101)], false),
            (Vec::new(), vec![("u2", 100)], false),
        ] {
            assert_eq!(required(&saved(&occupied), &rows(&incoming)), expected);
        }
    }

    #[test]
    fn anchored_windows_preserve_saved_order_and_minimize_suffix_shifts() {
        for (existing, incoming, expected, shifts, partial) in [
            (vec![("a1", 100), ("a2", 101)], vec![("u2", 100), ("a2", 101)],
                vec![("u2", 101), ("a2", 102)], vec![], false),
            (vec![("a1", 1), ("a2", 2), ("a3", 3)], vec![("u2", 1), ("a2", 2)],
                vec![("u2", 2), ("a2", 3)], vec![("a3", 4)], false),
            (vec![("a1", 1), ("other", 2), ("a2", 3), ("a3", 4)], vec![("a1", 1), ("u2", 2), ("a2", 3)],
                vec![("a1", 1), ("u2", 3), ("a2", 4)], vec![("a3", 5)], false),
            (vec![("a1", 1), ("a2", 2), ("a3", 3)], vec![("a1", 1), ("u2", 2)],
                vec![("a1", 1), ("u2", 2)], vec![("a2", 3), ("a3", 4)], false),
            (vec![("a1", 1), ("a2", 2)], vec![("a2", 1), ("u2", 2), ("a1", 3)],
                vec![("a2", 2), ("a1", 1)], vec![], true),
            (vec![("a1", 1)], vec![("u2", 1)], vec![], vec![], true),
            (vec![("a1", i64::MAX as u64 - 1), ("a2", i64::MAX as u64)],
                vec![("u2", i64::MAX as u64 - 1), ("a2", i64::MAX as u64)],
                vec![("a2", i64::MAX as u64)], vec![], true),
        ] {
            let plan = reconcile(&saved(&existing), &rows(&incoming));
            let numbers: Vec<_> = plan.messages.iter().map(|message| (message.message_id.clone(), message.message_no)).collect();
            assert_eq!(numbers, saved(&expected), "{incoming:?}");
            assert_eq!(plan.shifts, saved(&shifts), "{incoming:?}");
            assert_eq!(plan.force_partial, partial, "{incoming:?}");
        }
    }
}
