//! Keep native permission order before deserializing the config to a sorted JSON map.
use super::{
    super::extension_edit::{decision, skill_matches},
    ExtensionReadError,
};
use jsonc_parser::{ast::Value as Ast, parse_to_ast};

#[derive(Clone, Default)]
pub(super) struct SkillPermissions(Vec<(String, bool)>);

impl SkillPermissions {
    pub(super) fn from_json(text: &str) -> Result<Self, ExtensionReadError> {
        let doc = parse_to_ast(text, &Default::default(), &Default::default())
            .map_err(|_| ExtensionReadError::Unavailable)?;
        let mut rules = Self::default();
        if let Some(value) = &doc.value {
            rules.collect(value);
        }
        Ok(rules)
    }

    fn legacy(&mut self, permission: &Ast<'_>) {
        let skill = match permission.as_object() {
            Some(object) => match object.get("skill") {
                Some(skill) => &skill.value,
                None => return,
            },
            None => permission,
        };
        if let Some(rules) = skill.as_object() {
            self.0.extend(rules.properties.iter().filter_map(|rule| {
                let denied = decision(&rule.value.as_string_lit()?.value)?;
                Some((rule.name.as_str().to_owned(), denied))
            }));
        } else if let Some(denied) = skill.as_string_lit().and_then(|rule| decision(&rule.value)) {
            self.0.push(("*".into(), denied));
        }
    }

    fn collect(&mut self, value: &Ast<'_>) {
        if let Some(object) = value.as_object() {
            if let Some(permission) = object.get("permission") {
                self.legacy(&permission.value);
            }
            if let Some(array) = object
                .get("permissions")
                .and_then(|prop| prop.value.as_array())
            {
                for rule in &array.elements {
                    if let Some(rule) = array_rule(rule) {
                        self.0.push(rule);
                    }
                }
            }
            for child in &object.properties {
                if !matches!(child.name.as_str(), "permission" | "permissions") {
                    self.collect(&child.value);
                }
            }
        } else if let Some(array) = value.as_array() {
            for child in &array.elements {
                self.collect(child);
            }
        }
    }

    pub(super) fn denies(&self, name: &str) -> bool {
        self.0
            .iter()
            .rev()
            .find(|(pattern, _)| skill_matches(pattern, name))
            .is_some_and(|(_, denied)| *denied)
    }
}

fn array_rule(value: &Ast<'_>) -> Option<(String, bool)> {
    let rule = value.as_object()?;
    let field = |key| {
        rule.get(key)?
            .value
            .as_string_lit()
            .map(|lit| lit.value.as_ref())
    };
    if !matches!(field("action"), Some("skill" | "*")) {
        return None;
    }
    Some((field("resource")?.to_owned(), decision(field("effect")?)?))
}

#[cfg(test)]
#[test]
fn permissions_use_document_order_and_only_matching_skill_rules() {
    for (text, name, denied) in [
        (
            r#"[{"info":{"permission":{"skill":{"z*":"allow","*":"deny"}}}}]"#,
            "zoom",
            true,
        ),
        (
            r#"[{"info":{"permission":{"skill":{"*":"deny","z*":"allow"}}}}]"#,
            "zoom",
            false,
        ),
        (
            r#"[{"info":{"permissions":[{"action":"skill","resource":"*","effect":"deny"},{"action":"read","resource":"*","effect":"allow"},{"action":"skill","resource":"z*","effect":"ask"}]}}]"#,
            "zoom",
            false,
        ),
        (
            r#"[{"info":{"permissions":[{"action":"*","resource":"*","effect":"deny"},{"action":"read","resource":"*","effect":"allow"}]}}]"#,
            "zoom",
            true,
        ),
        (
            r#"[{"info":{"permission":{"skill":"deny"}}},{"info":{"permission":{"skill":{"x":"allow"}}}}]"#,
            "x",
            false,
        ),
        (
            r#"[{"info":{"permission":{"skill":"deny"}}},{"info":{"permission":{"skill":{"x":"allow"}}}}]"#,
            "y",
            true,
        ),
        (r#"{"permission":"deny"}"#, "any", true),
        ("[]", "any", false),
    ] {
        assert_eq!(
            SkillPermissions::from_json(text).unwrap().denies(name),
            denied,
            "{text}"
        );
    }
    assert!(SkillPermissions::from_json("[").is_err());
}
