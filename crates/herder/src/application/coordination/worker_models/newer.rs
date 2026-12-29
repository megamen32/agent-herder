//! A settings file may come from a newer herder, for example after a rollback.
//! What this version cannot read is left out of the setting and put back when
//! the setting is written. The types themselves decide what is readable, so no
//! list of known fields has to be kept here.

use super::WorkerModels;
use serde_json::{Map, Value, json};

/// A place in the file and what stands there.
pub type Kept = Vec<(Vec<String>, Value)>;

fn fits(path: &[String], value: &Value) -> bool {
    let file = path.iter().rev().fold(value.clone(), |inner, key| json!({ key: inner }));
    // Both fields default during decoding, but a place still needs a destination.
    serde_json::from_value::<WorkerModels>(file).is_ok_and(|models| {
        models.places.values().all(|place| !place.instance.is_empty() || !place.members.is_empty())
    })
}

fn sift(path: &[String], value: Value, kept: &mut Kept) -> Option<Value> {
    if fits(path, &value) {
        return Some(value);
    }
    let Value::Object(entries) = value else {
        kept.push((path.to_vec(), value));
        return None;
    };
    // An entry may need its neighbour (a place needs its destination), so go
    // round until nothing more fits.
    let mut good = Map::new();
    let mut left = entries.clone();
    while let Some(key) = left.iter().find_map(|(key, value)| {
        let mut with = good.clone();
        with.insert(key.clone(), value.clone());
        fits(path, &Value::Object(with)).then(|| key.clone())
    }) {
        good.extend(left.remove(&key).map(|value| (key, value)));
    }
    if !fits(path, &Value::Object(good.clone())) {
        kept.push((path.to_vec(), Value::Object(entries)));
        return None;
    }
    for (key, value) in left {
        let inner = [path, &[key.clone()]].concat();
        good.extend(sift(&inner, value, kept).map(|value| (key, value)));
    }
    Some(Value::Object(good))
}

/// The readable part of the file, and the rest with its places. A file that is
/// no object at all comes back as it is: it is broken, not newer.
pub fn split(file: Value) -> (Value, Kept) {
    if !file.is_object() {
        return (file, vec![]);
    }
    let mut kept = Kept::new();
    let readable = sift(&[], file, &mut kept).unwrap_or_else(|| json!({}));
    (readable, kept)
}

fn at<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, key| value.get(key))
}

/// Puts the kept parts back into `next`. `before` is the setting as it was read:
/// an entry that somebody changed since then, or whose project or place was
/// taken away, stays as they left it.
pub fn put_back(before: &Value, mut next: Value, kept: Kept) -> Value {
    for (path, raw) in kept {
        let Some((last, parents)) = path.split_last() else { continue };
        let removed = (1..=parents.len())
            .any(|n| at(before, &parents[..n]).is_some() && at(&next, &parents[..n]).is_none());
        if removed || at(before, &path) != at(&next, &path) {
            continue;
        }
        let parent = parents.iter().try_fold(&mut next, |value, key| {
            value.as_object_mut().map(|map| map.entry(key.clone()).or_insert_with(|| json!({})))
        });
        if let Some(map) = parent.and_then(Value::as_object_mut) {
            map.insert(last.clone(), raw);
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_does_not_fit_is_left_out() {
        for (file, readable, places) in [
            (json!({"parallel":7}), json!({"parallel":7}), vec![]),
            (json!({"parallel":7,"new":{"x":1}}), json!({"parallel":7}), vec!["new"]),
            (json!({"parallel":"many","off":["a"]}), json!({"off":["a"]}), vec!["parallel"]),
            (json!({"sizes":{"S":["a"],"M":[[["b"]]],"XL":["c"]}}), json!({"sizes":{"S":["a"]}}), vec!["sizes.M", "sizes.XL"]),
            (
                json!({"projects":{"p":{"without":["GPT"],"new":1,"sizes":{"S":7}}}}),
                json!({"projects":{"p":{"without":["GPT"],"sizes":{}}}}),
                vec!["projects.p.new", "projects.p.sizes.S"],
            ),
            (
                json!({"places":{"a":{"account":"x","instance":"i","model":"m"},"b":{"model":"m"},"c":{"members":["dot"]}}}),
                json!({"places":{"a":{"instance":"i","model":"m"},"c":{"members":["dot"]}}}),
                vec!["places.a.account", "places.b"],
            ),
            (json!([1]), json!([1]), vec![]),
        ] {
            let (value, kept) = split(file.clone());
            assert_eq!(value, readable, "{file}");
            let mut found: Vec<_> = kept.iter().map(|(path, _)| path.join(".")).collect();
            found.sort();
            assert_eq!(found, places, "{file}");
        }
    }

    #[test]
    fn a_change_of_the_owner_wins_over_a_kept_entry() {
        let path = |text: &str| text.split('.').map(str::to_owned).collect::<Vec<_>>();
        for (name, before, next, place, expected) in [
            ("untouched", json!({"sizes":{"M":["usual"]}}), json!({"sizes":{"M":["usual"]}}), "sizes.M", json!({"sizes":{"M":"raw"}})),
            ("changed", json!({"sizes":{"M":["usual"]}}), json!({"sizes":{"M":["mine"]}}), "sizes.M", json!({"sizes":{"M":["mine"]}})),
            ("project removed", json!({"projects":{"p":{}}}), json!({"projects":{}}), "projects.p.new", json!({"projects":{}})),
            ("project of new fields only", json!({"projects":{}}), json!({"projects":{}}), "projects.p.new", json!({"projects":{"p":{"new":"raw"}}})),
        ] {
            assert_eq!(put_back(&before, next, vec![(path(place), json!("raw"))]), expected, "{name}");
        }
    }
}
