//! Span edits for skill rules. CST append normalizes inline containers into multiline
//! ones; this editor shares its parser options but keeps all pre-existing trivia byte for byte.
use super::{EditError, parse_options};
use jsonc_parser::{
    CollectOptions,
    ast::{Object, Value as Ast},
    common::{Range, Ranged},
    parse_to_ast,
    tokens::{Token, TokenAndRange},
};
use serde_json::{Value, json};

/// Only these empty containers may be removed when the last managed rule is enabled.
/// In particular, an existing empty permission object can carry the owner's comments.
const CREATED: &str = "/* herder: skill switches */";

struct Document<'a> {
    text: &'a str,
    commas: Vec<Range>,
}

impl<'a> Document<'a> {
    fn new(text: &'a str, tokens: Vec<TokenAndRange<'a>>) -> Self {
        let commas = tokens
            .into_iter()
            .filter_map(|token| matches!(token.token, Token::Comma).then_some(token.range))
            .collect();
        Self { text, commas }
    }

    fn append(&self, parent: Range, members: &[Range], fragment: &str) -> String {
        let (at, comma) = members
            .last()
            .map_or((parent.start + 1, ""), |last| (last.end, ","));
        format!("{}{comma}{fragment}{}", &self.text[..at], &self.text[at..])
    }

    fn remove(&self, parent: Range, members: &[Range], index: usize) -> String {
        let member = members[index];
        let bounds = match (index.checked_sub(1), members.get(index + 1)) {
            (Some(previous), _) => Range::new(members[previous].end, member.start),
            (None, Some(next)) => Range::new(member.end, next.start),
            (None, None) => Range::new(member.end, parent.end),
        };
        let mut next = self.text.to_owned();
        let comma = self
            .commas
            .iter()
            .find(|comma| comma.start >= bounds.start && comma.end <= bounds.end);
        // Remove only the node and its separator, not comments in the gaps between nodes.
        if let Some(comma) = comma.filter(|comma| comma.start >= member.end) {
            next.replace_range(comma.start..comma.end, "");
        }
        next.replace_range(member.start..member.end, "");
        if let Some(comma) = comma.filter(|comma| comma.end <= member.start) {
            next.replace_range(comma.start..comma.end, "");
        }
        next
    }

    fn created(&self, object: &Object<'_>) -> bool {
        self.text[object.range.start + 1..object.range.end].starts_with(CREATED)
    }

    fn properties(&self, object: &Object<'_>) -> Vec<Range> {
        object.properties.iter().map(|prop| prop.range).collect()
    }

    fn remove_property(&self, object: &Object<'_>, name: &str) -> Result<String, EditError> {
        let index = object
            .properties
            .iter()
            .position(|prop| prop.name.as_str() == name)
            .ok_or(EditError::PermissionRuleUnoverridable)?;
        Ok(self.remove(object.range, &self.properties(object), index))
    }

    fn append_property(&self, object: &Object<'_>, fragment: &str) -> String {
        self.append(object.range, &self.properties(object), fragment)
    }
}

pub(super) fn edit(text: &str, name: &str, enabled: bool) -> Result<String, EditError> {
    let parsed = parse_to_ast(
        text,
        &CollectOptions {
            tokens: true,
            ..Default::default()
        },
        &parse_options(),
    )
    .map_err(|_| EditError::Unreadable)?;
    let doc = Document::new(text, parsed.tokens.unwrap_or_default());
    let root = parsed
        .value
        .as_ref()
        .and_then(Ast::as_object)
        .ok_or(EditError::Unreadable)?;
    let refuse = EditError::PermissionRuleUnoverridable;
    if let Some(property) = root.get("permissions") {
        let array = property.value.as_array().ok_or(refuse)?;
        let ranges: Vec<_> = array.elements.iter().map(Ranged::range).collect();
        if !enabled {
            let rule = json!({"action":"skill","resource":name,"effect":"deny"}).to_string();
            return Ok(doc.append(array.range, &ranges, &rule));
        }
        let index = array
            .elements
            .iter()
            .rposition(|entry| {
                let row = Value::from((*entry).clone());
                row.as_object().is_some_and(|row| row.len() == 3)
                    && row["action"] == "skill"
                    && row["resource"] == name
                    && row["effect"] == "deny"
            })
            .ok_or(refuse)?;
        return Ok(doc.remove(array.range, &ranges, index));
    }

    let fragment = format!(r#"{}:"deny""#, json!(name));
    let Some(permission) = root.get("permission") else {
        if enabled {
            return Err(refuse);
        }
        return Ok(doc.append_property(
            root,
            &format!(r#""permission":{{{CREATED}"skill":{{{CREATED}{fragment}}}}}"#),
        ));
    };
    let permission = permission.value.as_object().ok_or(refuse)?;
    let Some(skill) = permission.get("skill") else {
        if enabled {
            return Err(refuse);
        }
        return Ok(doc.append_property(permission, &format!(r#""skill":{{{CREATED}{fragment}}}"#)));
    };
    let skill = skill.value.as_object().ok_or(refuse)?;
    if !enabled {
        if skill.get(name).is_some() {
            return Err(refuse);
        }
        return Ok(doc.append_property(skill, &fragment));
    }
    if !skill
        .get_string(name)
        .is_some_and(|effect| effect.value == "deny")
    {
        return Err(refuse);
    }
    if skill.properties.len() == 1 && doc.created(skill) {
        if permission.properties.len() == 1 && doc.created(permission) {
            doc.remove_property(root, "permission")
        } else {
            doc.remove_property(permission, "skill")
        }
    } else {
        doc.remove_property(skill, name)
    }
}
