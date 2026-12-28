use super::*;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct History {
    older: Option<String>,
    // The API supplies only a descending continuation. Keep a separate cursor
    // for a burst of new events spanning more than one request.
    gap: Option<String>,
    high: Option<u64>,
    head: Option<u64>,
    records: BTreeMap<u64, Value>,
}

fn needs_base(h: &History, first: i64) -> bool {
    h.older.is_some()
        && !h
            .records
            .values()
            .any(|v| v["payload"]["type"] == "result" && at(v).is_some_and(|t| t < first * 86400))
}

pub(super) fn priority(c: Option<&Cursor>, first: i64) -> u8 {
    match c.and_then(|c| c.claude.history.as_ref()) {
        Some(h) if h.gap.is_some() || needs_base(h, first) => 0,
        None => 1,
        Some(_) => 2,
    }
}

// Whitelist accounting fields before any event enters persistent state.
fn record(v: &Value) -> Option<Value> {
    let timestamp = chrono::DateTime::from_timestamp(at(v)?, 0)?.to_rfc3339();
    let p = &v["payload"];
    let payload = match p["type"].as_str()? {
        "assistant" => {
            json!({"type":"assistant","isSidechain":p["isSidechain"]==true || !p["parent_tool_use_id"].is_null(),
            "message":{"id":p["message"]["id"].as_str()?,"model":p["message"]["model"].as_str()?}})
        }
        "result" => {
            let mut models = BTreeMap::new();
            for (name, usage) in p["modelUsage"].as_object()? {
                let mut fields = BTreeMap::new();
                for key in [
                    "inputTokens",
                    "outputTokens",
                    "cacheReadInputTokens",
                    "cacheCreationInputTokens",
                    "costUSD",
                ] {
                    if let Some(n) = usage[key].as_f64() {
                        fields.insert(key, n);
                    }
                }
                models.insert(name, fields);
            }
            if models.is_empty() {
                return None;
            }
            json!({"type":"result","modelUsage":models,"subagent_stats":{"spawned":p["subagent_stats"]["spawned"].as_u64()}})
        }
        _ => return None,
    };
    Some(json!({"created_at":timestamp,"payload":payload}))
}

fn apply(h: &mut History, page: &Value, backwards: bool) -> Option<usize> {
    let next = match &page["next_cursor"] {
        Value::String(s) => (!s.is_empty()).then(|| s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Null => None,
        _ => return None,
    };
    let data = page["data"]
        .as_array()?
        .iter()
        .map(|v| {
            let n = &v["sequence_num"];
            Some((n.as_u64().or_else(|| n.as_str()?.parse().ok())?, v))
        })
        .collect::<Option<BTreeMap<u64, _>>>()?;
    let mut overlap = false;
    let mut count = 0;
    for (seq, v) in data {
        if !backwards && h.high.is_some_and(|old| seq <= old) {
            overlap = true;
            continue;
        }
        h.head = h.head.max(Some(seq));
        if let Some(row) = record(v)
            && h.records.insert(seq, row).is_some()
        {
            continue;
        }
        count += 1;
    }
    if backwards {
        h.older = next;
    } else {
        h.gap = if overlap { None } else { next };
    }
    if h.gap.is_none() {
        h.high = h.head;
    }
    Some(count)
}

fn rebuild(c: &mut Cursor, mut h: History, start: i64) {
    let base =
        h.records.iter().rev().find_map(|(&seq, v)| {
            (v["payload"]["type"] == "result" && at(v)? < start).then_some(seq)
        });
    if let Some(seq) = base {
        h.records = h.records.split_off(&seq);
    }
    c.days.clear();
    c.claude = State::default();
    for v in h.records.values() {
        consume(c, v, start);
    }
    c.claude.history = Some(h);
}

pub(super) fn read(
    c: &mut Cursor,
    first: i64,
    today: i64,
    budget: &mut usize,
    count: &mut usize,
    mut fetch: impl FnMut(Option<&str>) -> Option<Value>,
) -> Option<&'static str> {
    let backwards = c
        .claude
        .history
        .as_ref()
        .is_none_or(|h| h.gap.is_none() && (h.head.is_none() || needs_base(h, first)));
    let initialized = c.claude.history.is_some();
    let before = *count;
    let mut h = c.claude.history.take().unwrap_or_default();
    let mut changed = false;
    let mut done = false;
    while *budget > 0 {
        *budget -= 1;
        let cursor = if backwards { &h.older } else { &h.gap };
        let Some(page) = fetch(cursor.as_deref()) else {
            break;
        };
        let Some(n) = apply(&mut h, &page, backwards) else {
            break;
        };
        changed = true;
        *count += n;
        done = if backwards {
            !needs_base(&h, first)
        } else {
            h.gap.is_none()
        };
        if done {
            break;
        }
    }
    let missing = if !changed && h.head.is_none() {
        Some("Claude: события ещё не прочитаны")
    } else if needs_base(&h, first) {
        Some("Claude: нет итога до начала периода, расход предварительный")
    } else if !done {
        Some("Claude: новые события прочитаны не полностью")
    } else {
        None
    };
    if *count != before || (changed && !initialized) {
        rebuild(c, h, (today - 7) * 86400);
    } else if changed || initialized {
        c.claude.history = Some(h);
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(seq: u64, usd: u64) -> Value {
        json!({"sequence_num":seq,"created_at":"2026-12-28T00:00:00Z","payload":{"type":"result","modelUsage":{"m":{"costUSD":usd}}}})
    }
    #[test]
    fn new_events_resume_without_moving_the_history_cursor() {
        let mut c = Cursor::default();
        let mut count = 0;
        let day = 1798416000 / 86400;
        for (cursor, page, total, partial) in [
            (
                None,
                json!({"data":[event(2,8)],"next_cursor":"old"}),
                8.,
                true,
            ),
            (Some("old"), json!({"data":[]}), 8., false),
            (
                None,
                json!({"data":[event(4,3)],"next_cursor":99}),
                11.,
                true,
            ),
            (
                Some("99"),
                json!({"data":[event(3,10),event(2,8)],"next_cursor":"unused"}),
                13.,
                false,
            ),
        ] {
            let missing = read(&mut c, day, day, &mut 1, &mut count, |got| {
                assert_eq!(got, cursor);
                Some(page.clone())
            });
            assert_eq!(missing.is_some(), partial);
            assert_eq!(c.days[&day]["claude/m"].usd, Some(total));
        }
        assert_eq!(count, 3);
    }
    #[test]
    fn reset_in_either_direction() {
        for order in [[1, 2, 3, 4], [4, 3, 2, 1]] {
            let mut h = History::default();
            for i in order {
                apply(
                    &mut h,
                    &json!({"data":[event(i,[0,10,14,2,5][i as usize])]}),
                    true,
                )
                .unwrap();
            }
            let mut c = Cursor::default();
            rebuild(&mut c, h, 0);
            assert_eq!(c.days[&(1798416000 / 86400)]["claude/m"].usd, Some(19.));
        }
    }
    #[test]
    fn finish_started_sessions_first() {
        const THREE_SESSIONS_MAX_REQUESTS: usize = 19;
        for (sessions, requests) in [(1, 7), (2, 13), (3, THREE_SESSIONS_MAX_REQUESTS)] {
            let mut cursors: Vec<_> = (0..sessions).map(|_| Cursor::default()).collect();
            let mut pages = vec![0; sessions];
            for _ in 0..requests {
                let mut budget = 4;
                let mut ids: Vec<_> = (0..sessions).collect();
                ids.sort_by_key(|&id| priority(Some(&cursors[id]), 0));
                for id in ids {
                    let day = 1798416000 / 86400;
                    let _ = read(&mut cursors[id], day, day, &mut budget, &mut 0, |cursor| {
                        let p = pages[id];
                        if p == 25 {
                            return Some(json!({"data":[]}));
                        }
                        assert_eq!(cursor.map(str::to_owned), (p > 0).then(|| p.to_string()));
                        let data=(0..100).map(|n|json!({"sequence_num":2500-p*100-n,"created_at":"2026-12-28T00:00:00Z"})).collect::<Vec<_>>();
                        pages[id] += 1;
                        Some(json!({"data":data,"next_cursor":(p<24).then_some(p+1)}))
                    });
                }
            }
            assert_eq!(pages, vec![25; sessions]);
        }
    }
}
