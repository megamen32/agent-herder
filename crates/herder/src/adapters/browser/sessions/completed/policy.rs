use super::*;

pub(super) fn replacement<'a>(
    entries: &BTreeMap<String, u64>,
    drafts: &'a [Draft],
    reader: &str,
) -> Option<(u64, &'a str)> {
    let current = reader.strip_prefix("bezbrowser-tab-")?.parse().ok()?;
    let home = *entries.get("anchor")?;
    if current == home {
        return None;
    }
    let route = |tab| {
        let remote = drafts
            .iter()
            .find(|d| entries.get(&d.id) == Some(&tab))?
            .remote_id
            .as_deref()?;
        binding(drafts, remote, tab, Some(entries))?;
        Some(remote)
    };
    let remote = route(current)?;
    let prefix = format!("idle:{remote}:");
    if !entries.keys().any(|key| key.starts_with(&prefix)) {
        return None;
    }
    Some((home, route(home)?))
}

#[derive(Debug, PartialEq)]
pub(super) enum Publication {
    Published,
    Elsewhere,
    Unknown,
}

pub(super) fn publication(observed: Option<&str>, target: &str) -> Publication {
    match observed {
        Some(id) if id == target => Publication::Published,
        Some(_) => Publication::Elsewhere,
        None => Publication::Unknown,
    }
}

pub(super) fn binding<'a>(
    drafts: &'a [Draft],
    remote: &str,
    tab: u64,
    memory: Option<&BTreeMap<String, u64>>,
) -> Option<&'a Draft> {
    let target = format!("bezbrowser-tab-{tab}");
    let mut matches = drafts
        .iter()
        .filter(|d| d.state == DraftState::Admitted && d.remote_id.as_deref() == Some(remote));
    let draft = matches.next()?;
    (matches.next().is_none()
        && draft.target_id.as_deref() == Some(&target)
        && memory.is_none_or(|m| m.get(&draft.id) == Some(&tab)))
    .then_some(draft)
}

pub(super) fn absent(listing: &Value, browser: Option<&str>, tab: u64, remote: &str) -> bool {
    let url = format!("https://chatgpt.com/c/{remote}");
    browser.is_some()
        && listing["browserId"]
            .as_str()
            .is_none_or(|b| Some(b) == browser)
        && listing["tabs"].as_array().is_some_and(|tabs| {
            tabs.iter()
                .all(|t| t["tabId"] != tab && t["id"] != tab && t["url"] != url)
        })
}

#[derive(Debug, PartialEq)]
pub(super) enum Release {
    Writer,
    Swap,
    Keep,
}
pub(super) fn release(writing: bool, same: bool, reader: bool, home: bool) -> Release {
    if writing {
        Release::Writer
    } else if same && reader && home {
        Release::Swap
    } else {
        Release::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_is_safe_only_after_a_proven_different_target() {
        for (observed, expected) in [
            (Some("new"), Publication::Published),
            (Some("old"), Publication::Elsewhere),
            (None, Publication::Unknown),
        ] {
            assert_eq!(publication(observed, "new"), expected);
        }
    }
    #[test]
    fn matching_requires_one_admitted_binding_in_this_profile() {
        let d = Draft {
            id: "draft:a".into(),
            title: String::new(),
            state: DraftState::Admitted,
            remote_id: Some("chat".into()),
            target_id: Some("bezbrowser-tab-7".into()),
            first_message: Some("input".into()),
            zai_attempt: None,
            chatgpt_attempt: None,
        };
        let ds = [d.clone()];
        for (saved, anchor, browser, owner, leased, expected) in [
            (Some(7), 6, "b", None, true, 7),
            (None, 6, "b", None, true, 0),
            (Some(8), 6, "b", None, true, 0),
            (Some(7), 7, "b", None, true, 0),
            (Some(7), 6, "other", None, true, 0),
            (Some(7), 6, "b", Some("other"), true, 0),
            (Some(7), 6, "b", None, false, 0),
        ] {
            let mut entries =
                BTreeMap::from([("anchor".into(), anchor), ("idle:chat:answer".into(), 1)]);
            if let Some(id) = saved {
                entries.insert(d.id.clone(), id);
            }
            let tabs = [TabFact {
                id: 7,
                browser,
                origin: "https://chatgpt.com",
                path: "/c/chat",
                owner,
                leased,
            }];
            assert_eq!(leased_idle(&entries, &tabs, "b", &ds)[0], expected);
        }
        for (remote, tab, remembered, ok) in [
            ("chat", 7, 7, true),
            ("other", 7, 7, false),
            ("chat", 8, 8, false),
            ("chat", 7, 8, false),
        ] {
            let map = BTreeMap::from([(d.id.clone(), remembered)]);
            assert_eq!(binding(&ds, remote, tab, Some(&map)).is_some(), ok);
        }
        assert!(binding(&[d.clone(), d.clone()], "chat", 7, None).is_none());
        let home = Draft {
            id: "draft:b".into(),
            remote_id: Some("home".into()),
            target_id: Some("bezbrowser-tab-6".into()),
            ..d.clone()
        };
        let pair = [d.clone(), home];
        for (reader, anchor, idle, expected) in [
            (7, 6, true, Some((6, "home"))),
            (7, 6, false, None),
            (7, 7, true, None),
            (7, 5, true, None),
            (9, 6, true, None),
        ] {
            let mut entries = BTreeMap::from([
                ("anchor".into(), anchor),
                ("draft:a".into(), 7),
                ("draft:b".into(), 6),
            ]);
            if idle {
                entries.insert("idle:chat:answer".into(), 1);
            }
            assert_eq!(
                replacement(&entries, &pair, &format!("bezbrowser-tab-{reader}")),
                expected
            );
        }
        assert!(
            binding(
                &[Draft {
                    state: DraftState::Uncertain,
                    ..d
                }],
                "chat",
                7,
                None
            )
            .is_none()
        );
    }
    #[test]
    fn restore_requires_a_verified_absence() {
        for (listing, ok) in [
            (json!({"browserId":"b","tabs":[]}), true),
            (json!({"browserId":"other","tabs":[]}), false),
            (json!({}), false),
            (json!({"tabs":[{"tabId":7}]}), false),
            (
                json!({"tabs":[{"url":"https://chatgpt.com/c/chat"}]}),
                false,
            ),
        ] {
            assert_eq!(absent(&listing, Some("b"), 7, "chat"), ok);
        }
    }
    #[test]
    fn lifecycle_preserves_other_anchors() {
        for (writer, same, reader, home, expected) in [
            (true, false, false, false, Release::Writer),
            (false, true, true, true, Release::Swap),
            (false, false, true, true, Release::Keep),
            (false, true, false, true, Release::Keep),
            (false, true, true, false, Release::Keep),
        ] {
            assert_eq!(release(writer, same, reader, home), expected);
        }
    }
}
