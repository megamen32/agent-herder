//! Entry-level edits for both native permission syntaxes. Wildcards and all
//! unrelated permissions stay in the current file, not in the journal.
use super::{input, parse, skill_denied, string_value};
use crate::adapters::skill_scope::{Editor, Entries, Patch, Rule};
use jsonc_parser::cst::{CstInputValue, CstNode, CstObject, CstObjectProp};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "skill_permission_unoverridable";

pub(in crate::adapters::opencode) const EDITOR: Editor = Editor { capture, render };

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Entry {
    Property { index: usize, value: Value },
    Element { index: usize, value: Value },
}

fn skill_object(root: &CstObject) -> Option<CstObject> {
    root.object_value("permission")?.object_value("skill")
}

fn create_skill_object(root: &CstObject) -> Result<CstObject> {
    let permission = root.object_value_or_create("permission").ok_or(INVALID)?;
    if let Some(prop) = permission.get("skill")
        && prop.object_value().is_none()
    {
        let default = string_value(&prop).ok_or(INVALID)?;
        prop.set_value(input(&json!({"*": default})));
    }
    permission.object_value_or_create("skill").ok_or(INVALID)
}

fn legacy(root: &CstObject, name: &str) -> Vec<CstObjectProp> {
    skill_object(root)
        .into_iter()
        .flat_map(|skill| skill.properties())
        .filter(|prop| prop.decoded_name().as_deref() == Some(name))
        .collect()
}

fn modern(root: &CstObject, name: &str) -> Vec<CstNode> {
    root.array_value("permissions")
        .into_iter()
        .flat_map(|rules| rules.elements())
        .filter(|entry| {
            entry
                .to_serde_value()
                .is_some_and(|value| value["action"] == "skill" && value["resource"] == name)
        })
        .collect()
}

fn entries(root: &CstObject, name: &str) -> Result<Vec<Entry>> {
    let mut result = Vec::new();
    for prop in legacy(root, name) {
        result.push(Entry::Property {
            index: prop.property_index(),
            value: prop.to_serde_value().ok_or(INVALID)?,
        });
    }
    for node in modern(root, name) {
        result.push(Entry::Element {
            index: node.element_index().ok_or(INVALID)?,
            value: node.to_serde_value().ok_or(INVALID)?,
        });
    }
    Ok(result)
}

fn capture(text: &str, name: &str, _: &Rule) -> Result<Entries> {
    let root = parse(text).map_err(|_| INVALID)?;
    let object = root.object_value_or_create().ok_or(INVALID)?;
    serde_json::to_value(entries(&object, name)?).map_err(|_| "skill_scope_journal_unwritable")
}

fn put(root: &CstObject, name: &str, effect: &str) -> Result<()> {
    if let Some(rules) = root.array_value("permissions") {
        let wanted = json!({"action":"skill", "resource":name, "effect":effect});
        let existing = modern(root, name);
        if matches!(existing.as_slice(), [node] if node.to_serde_value().as_ref() == Some(&wanted)
            && node.element_index().is_some_and(|index| index + 1 == rules.elements().len()))
        {
            return Ok(());
        }
        for node in existing.into_iter().rev() {
            node.remove();
        }
        rules.append(input(&wanted));
    } else {
        let skill = create_skill_object(root)?;
        let existing = legacy(root, name);
        if let [prop] = existing.as_slice()
            && prop.property_index() + 1 == skill.properties().len()
        {
            if string_value(prop).as_deref() != Some(effect) {
                prop.set_value(CstInputValue::String(effect.to_owned()));
            }
            return Ok(());
        }
        for prop in existing.into_iter().rev() {
            prop.remove();
        }
        skill.append(name, CstInputValue::String(effect.to_owned()));
    }
    Ok(())
}

fn restore(root: &CstObject, name: &str, saved: Vec<Entry>) -> Result<()> {
    if entries(root, name)? == saved {
        return Ok(());
    }
    for prop in legacy(root, name).into_iter().rev() {
        prop.remove();
    }
    for node in modern(root, name).into_iter().rev() {
        node.remove();
    }
    for entry in saved {
        match entry {
            Entry::Property { index, value } => {
                let skill = create_skill_object(root)?;
                skill.insert(index.min(skill.properties().len()), name, input(&value));
            }
            Entry::Element { index, value } => {
                let rules = root.array_value_or_create("permissions").ok_or(INVALID)?;
                rules.insert(index.min(rules.elements().len()), input(&value));
            }
        }
    }
    Ok(())
}

fn render(text: &str, name: &str, rule: &Rule, patch: Patch<'_>) -> Result<String> {
    let root = parse(text).map_err(|_| INVALID)?;
    let object = root.object_value_or_create().ok_or(INVALID)?;
    match patch {
        Patch::Apply => match rule {
            Rule::DenyName => put(&object, name, "deny")?,
            Rule::Allow => put(&object, name, "allow")?,
            Rule::DenyPaths { .. } => return Err(INVALID),
        },
        Patch::Restore(former) => {
            let saved = serde_json::from_value(former.clone())
                .map_err(|_| "skill_scope_journal_unreadable")?;
            if entries(&object, name)? == saved {
                return Ok(text.to_owned());
            }
            restore(&object, name, saved)?;
        }
        Patch::Enable => {
            let props = legacy(&object, name);
            let rules = modern(&object, name);
            let mut changed = false;
            for prop in props.into_iter().rev() {
                if string_value(&prop).as_deref() == Some("deny") {
                    prop.remove();
                    changed = true;
                }
            }
            for node in rules.into_iter().rev() {
                if node
                    .to_serde_value()
                    .is_some_and(|value| value["effect"] == "deny")
                {
                    node.remove();
                    changed = true;
                }
            }
            if skill_denied(&root.to_string(), name).map_err(|_| INVALID)? {
                put(&object, name, "allow")?;
            } else if !changed {
                return Ok(text.to_owned());
            }
        }
    }
    Ok(root.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_just_its_former_entry_with_unrelated_permissions_present() {
        let cases = [
            (
                r#"{"permission":{"skill":{"note":"ask","other":"deny"}}}"#,
                r#"{"permission":{"skill":{"note":"allow","other":"allow","new":"deny"}}}"#,
            ),
            (
                r#"{"permissions":[{"action":"skill","resource":"note","effect":"ask","reason":"old"}, {"action":"skill","resource":"other","effect":"deny"}]}"#,
                r#"{"permissions":[{"action":"skill","resource":"note","effect":"allow"}, {"action":"skill","resource":"other","effect":"allow"}, {"action":"skill","resource":"new","effect":"deny"}]}"#,
            ),
        ];
        for (original, current) in cases {
            let rule = Rule::Allow;
            let former = capture(original, "note", &rule).unwrap();
            let restored = render(current, "note", &rule, Patch::Restore(&former)).unwrap();
            assert_eq!(capture(&restored, "note", &rule).unwrap(), former);
            assert!(!skill_denied(&restored, "other").unwrap());
            assert!(skill_denied(&restored, "new").unwrap());
            assert_eq!(
                render(&restored, "note", &rule, Patch::Restore(&former)).unwrap(),
                restored
            );
        }
    }
}
