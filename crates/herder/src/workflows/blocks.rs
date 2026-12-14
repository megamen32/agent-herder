use super::*;
#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;

pub(super) fn validate_fragment(declaration: &str, source: &str) -> io::Result<()> {
    validate_source(&format!(
        "{}\n{}\nglobalThis.main = async () => undefined;",
        declaration, source
    ))
}

pub fn compose_source(blocks: &[BlockDefinition], source: &str) -> String {
    let declarations = blocks
        .iter()
        .filter_map(|block| block_declaration(&block.signature))
        .collect::<Vec<_>>()
        .join("\n");
    let mut composed = blocks
        .iter()
        .map(|block| block.source.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut prefix = declarations;
    if !prefix.is_empty() {
        prefix.push('\n');
    }
    prefix.push_str(&composed);
    composed = prefix;
    if !composed.is_empty() {
        composed.push('\n');
    }
    composed.push_str(source);
    composed
}

pub(super) fn block_declaration(signature: &str) -> Option<String> {
    let signature = signature.trim().trim_end_matches(';').trim();
    let (path, tail) = if let Some(open) = signature.find('(') {
        (&signature[..open], &signature[open..])
    } else {
        signature
            .split_once(':')
            .map(|(path, _)| (path, &signature[path.len()..]))?
    };
    let mut names = path.trim().split('.').collect::<Vec<_>>();
    let member = names.pop()?.trim();
    if names.is_empty()
        || member.is_empty()
        || names
            .iter()
            .any(|name| name.is_empty() || !is_identifier(name))
        || !is_identifier(member)
    {
        return None;
    }
    let namespace = names.join(".");
    if tail.starts_with('(') {
        let function_type = tail.replacen("):", ") =>", 1);
        Some(format!(
            "declare var {namespace}: {{ {member}: {function_type}; }}"
        ))
    } else {
        let ty = tail.strip_prefix(':')?.trim();
        if ty.is_empty() {
            return None;
        }
        Some(format!("declare var {namespace}: {{ {member}: {ty}; }}"))
    }
}

fn is_identifier(value: &str) -> bool {
    value.chars().enumerate().all(|(index, ch)| {
        if index == 0 {
            ch == '_' || ch == '$' || ch.is_ascii_alphabetic()
        } else {
            ch == '_' || ch == '$' || ch.is_ascii_alphanumeric()
        }
    })
}

pub fn github_wait_ci() -> BlockDefinition {
    BlockDefinition {
        name: "github.waitCI".into(),
        signature: "github.waitCI(owner: string, repo: string, runId: number): Promise<object>"
            .into(),
        source: r#"globalThis.github = globalThis.github || {};
github.waitCI = async (owner: string, repo: string, runId: number) => {
  const result = await mcp("github", "checks.get", { owner, repo, runId });
  if (result && (result.status === "completed" || result.conclusion)) return result;
  await wait({ kind: "timer", delayMs: 30000 });
  return github.waitCI(owner, repo, runId);
};"#
        .into(),
    }
}
pub fn resource_wait() -> BlockDefinition {
    BlockDefinition {
        name: "resource.wait".into(),
        signature: "resource.wait(target: string, uri: string): Promise<any>".into(),
        source: r#"globalThis.resource = globalThis.resource || {};
resource.wait = async (target: string, uri: string) => await wait({ kind: "mcpResource", target, uri });"#.into(),
    }
}
pub fn bezbrowser_wait_inbox() -> BlockDefinition {
    BlockDefinition {
        name: "bezbrowser.waitInbox".into(),
        signature: "bezbrowser.waitInbox(target: string, browserId: string): Promise<any>".into(),
        source: r#"globalThis.bezbrowser = globalThis.bezbrowser || {};
bezbrowser.waitInbox = async (target: string, browserId: string) => await wait({ kind: "mcpResource", target, uri: `bezbrowser://chat/inbox/${encodeURIComponent(browserId)}` });"#.into(),
    }
}
