//! Accounts and harness instances the owner switched off on the site. Nothing
//! is deleted: a profile, its sign-in and its chats stay where they are; herder
//! only stops showing them, reading their limits and giving them work. The list
//! is the `off` section of the runtime settings, so a switch acts at once.
//! Pure; `load` is the only effect.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MAX_ID: usize = 128;

/// Accounts as the limits know them (`provider:name` or `provider:key`; a
/// Claude profile as `claude:<folder>`), and instances by their name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SwitchedOff {
    pub accounts: BTreeSet<String>,
    pub instances: BTreeSet<String>,
}

/// The section as a request body brings it, before it is checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    #[serde(default)]
    accounts: Vec<String>,
    #[serde(default)]
    instances: Vec<String>,
}

impl SwitchedOff {
    /// What of the section is usable; the rest is ignored.
    pub fn read(section: Option<&Value>) -> Self {
        let ids = |key: &str| {
            section
                .and_then(|section| section[key].as_array())
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| good(id))
                .map(str::to_owned)
                .collect()
        };
        Self { accounts: ids("accounts"), instances: ids("instances") }
    }

    /// The section as the site may write it: two lists of ids, each id good and
    /// once. Any other shape is refused.
    pub fn checked(value: &Value) -> Option<Self> {
        let written: Written = serde_json::from_value(value.clone()).ok()?;
        let once = |ids: &[String]| ids.iter().all(|id| good(id)) && ids.iter().collect::<BTreeSet<_>>().len() == ids.len();
        (once(&written.accounts) && once(&written.instances)).then_some(Self {
            accounts: written.accounts.into_iter().collect(),
            instances: written.instances.into_iter().collect(),
        })
    }

    pub fn to_value(&self) -> Value {
        json!({ "accounts": self.accounts, "instances": self.instances })
    }

    pub fn account(&self, id: &str) -> bool {
        self.accounts.contains(id)
            || match id {
                "claude:claude" => self.accounts.contains("claude:.claude"),
                "claude:.claude" => self.accounts.contains("claude:claude"),
                _ => false,
            }
    }

    /// Legacy inventory without an instance ID stays visible.
    pub fn shows_instance(&self, instance: Option<&str>) -> bool {
        instance.is_none_or(|id| !self.instance(id))
    }

    pub fn instance(&self, instance: &str) -> bool {
        self.instances.contains(instance)
    }
}

/// An id is a name the site shows: one short line without controls or blanks at its ends.
fn good(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID && id.trim() == id && !id.chars().any(char::is_control)
}

/// The `off` section of the runtime settings. A document that cannot be read switches nothing off.
pub fn load() -> SwitchedOff {
    use crate::workflows::autopilot::settings::{document_path, read_section};
    document_path()
        .and_then(|path| read_section(&path, "off").ok())
        .map_or_else(SwitchedOff::default, |section| SwitchedOff::read(Some(&section)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(section: Value) -> SwitchedOff {
        SwitchedOff::read(Some(&section))
    }

    #[test]
    fn the_section_is_read_as_far_as_it_is_usable() {
        let set = off(json!({"accounts": ["codex:maha", "claude:.claude-web", " codex:x ", "", "bad\nline"],
            "instances": ["claude-code-local", 7, null], "other": true}));
        assert_eq!(set.accounts, BTreeSet::from(["claude:.claude-web".to_owned(), "codex:maha".to_owned()]));
        assert_eq!(set.instances, BTreeSet::from(["claude-code-local".to_owned()]));
        assert_eq!(SwitchedOff::read(None), SwitchedOff::default());
        assert_eq!(SwitchedOff::read(Some(&json!("text"))), SwitchedOff::default());
    }

    #[test]
    fn only_two_lists_of_good_ids_are_written_and_they_round_trip() {
        let value = json!({"accounts": ["claude:.claude-web", "codex:maha"], "instances": []});
        assert_eq!(SwitchedOff::checked(&value), Some(off(value)));
        // A list left out is empty; the order is the file's, not the request's.
        assert_eq!(SwitchedOff::checked(&json!({"instances": ["claude-code-local"]})), Some(off(json!({"instances": ["claude-code-local"]}))));
        assert_eq!(SwitchedOff::checked(&json!({"accounts": ["b", "a"], "instances": []})), Some(off(json!({"accounts": ["a", "b"]}))));
        for wrong in [
            json!({"accounts": ["a", "a"], "instances": []}),
            json!({"accounts": ["a"], "instances": ["a"], "more": true}),
            json!({"accounts": "a", "instances": []}),
            json!({"accounts": [" padded"], "instances": []}),
            json!({"accounts": [""], "instances": []}),
            json!({"accounts": [7], "instances": []}),
            json!({"accounts": [], "instances": ["x".repeat(129)]}),
        ] {
            assert_eq!(SwitchedOff::checked(&wrong), None, "{wrong}");
        }
    }

    #[test]
    fn default_claude_limit_and_sign_in_refer_to_the_same_account() {
        for id in ["claude:.claude", "claude:claude"] {
            let set = off(json!({"accounts":[id]}));
            assert!(set.account("claude:claude"));
            assert!(set.account("claude:.claude"));
            assert!(!set.account("claude:.claude-work"));
        }
    }

    #[test]
    fn inventory_hides_only_exact_switched_instance_ids() {
        let set = off(json!({"instances": ["claude-code-local"], "accounts": ["codex:maha"]}));
        for (instance, visible) in [
            (Some("claude-code-local"), false),
            (Some("claude-code-local-2"), true),
            (Some("codex:maha"), true),
            (None, true),
        ] {
            assert_eq!(set.shows_instance(instance), visible);
        }
    }

    #[test]
    fn an_account_or_an_instance_is_found_by_its_id_only() {
        let set = off(json!({"accounts": ["glm:key-1"], "instances": ["claude-code-local"]}));
        assert!(set.account("glm:key-1") && set.instance("claude-code-local"));
        assert!(!set.account("key-1") && !set.account("glm:key-11") && !set.instance("claude-code") && !set.instance("claude-code-local-2"));
    }
}
