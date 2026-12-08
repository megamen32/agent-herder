use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use herder::pr_patch::oid;
pub(super) use herder::pr_patch::{Change, Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Serialize)]
pub(super) struct Receipt {
    pub oid: String,
    pub read_back: bool,
}

#[derive(Deserialize, Eq, PartialEq)]
struct TreeEntry {
    mode: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

type Tree = BTreeMap<String, TreeEntry>;

struct Target {
    ref_id: String,
    head: String,
    open: bool,
}

pub(super) struct Publisher {
    policy: Policy,
    token: String,
    api: String,
    client: reqwest::Client,
}

impl Publisher {
    pub fn new(policy: Policy, token: String, api: String) -> Result<Self> {
        if !policy.valid() || token.is_empty() {
            return Err("invalid owner publication policy or credential".into());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(12))
            .user_agent("agent-herder")
            .build()?;
        Ok(Self {
            policy,
            token,
            api,
            client,
        })
    }

    #[cfg(test)]
    pub async fn publish(&self, changes: Vec<Change>) -> Result<Receipt> {
        self.publish_with_permit(changes, std::future::ready(Ok(())))
            .await
    }

    pub async fn publish_with_permit(
        &self,
        mut changes: Vec<Change>,
        permit: impl Future<Output = Result<()>>,
    ) -> Result<Receipt> {
        changes.sort_by(|left, right| left.path.cmp(&right.path));
        if changes.is_empty() || !self.policy.accepts(&changes) {
            return Err("invalid or disallowed patch paths or contents".into());
        }

        let base = &self.policy.expected_head_oid;
        let target = self.target().await?;
        let old = self.tree(&self.git("commits", base).await?, base).await?;
        for change in &changes {
            let path = &change.path;
            if old
                .get(path)
                .is_some_and(|entry| entry.mode != "100644" || entry.kind != "blob")
                || (change.contents_base64.is_none() && !old.contains_key(path))
                || path.match_indices('/').any(|(index, _)| {
                    old.get(&path[..index])
                        .is_some_and(|entry| entry.mode != "040000" || entry.kind != "tree")
                })
            {
                return Err("patch crosses a non-directory or changes a non-regular file".into());
            }
        }
        let fingerprint = Sha256::digest(serde_json::to_vec(&json!([
            self.policy.repository_node_id,
            self.policy.pr,
            self.policy.head_ref,
            base,
            changes
        ]))?);
        let fingerprint = URL_SAFE_NO_PAD.encode(fingerprint);
        let message = format!("fix: CodeRabbit [herder:{fingerprint}]");
        if &target.head != base {
            return self
                .read_back(&target.head, &message, &old, &changes)
                .await?
                .ok_or_else(|| {
                    "PR head differs from the authorized SHA; no publication attempted".into()
                });
        }

        let additions: Vec<_> = changes
            .iter()
            .filter_map(|change| {
                change
                    .contents_base64
                    .as_ref()
                    .map(|data| json!({"path":change.path,"contents":data}))
            })
            .collect();
        let deletions: Vec<_> = changes
            .iter()
            .filter(|change| change.contents_base64.is_none())
            .map(|change| json!({"path":change.path}))
            .collect();

        // PR state is checked here; GitHub's mutation atomically checks only the branch head.
        let fresh = self.target().await?;
        if !fresh.open || !target.open || fresh.ref_id != target.ref_id {
            return Err("PR is no longer an authorized open, non-draft target".into());
        }
        if &fresh.head != base {
            return self
                .read_back(&fresh.head, &message, &old, &changes)
                .await?
                .ok_or_else(|| {
                    "PR head advanced before publication; no publication attempted".into()
                });
        }
        // Ask the owner only after all read-only target and path checks.
        permit.await?;
        let response = self.graphql(
            "mutation Publish($input: CreateCommitOnBranchInput!) { createCommitOnBranch(input: $input) { commit { oid } } }",
            json!({"input":{"branch":{"id":fresh.ref_id}, "expectedHeadOid":base,
                "message":{"headline":message}, "fileChanges":{"additions":additions,"deletions":deletions}}}),
        ).await;
        if let Ok(data) = response
            && let Some(commit) = data["createCommitOnBranch"]["commit"]["oid"]
                .as_str()
                .filter(|s| oid(s) && *s != base)
        {
            return Ok(Receipt {
                oid: commit.into(),
                read_back: false,
            });
        }
        if let Ok(current) = self.target().await
            && current.ref_id == target.ref_id
            && &current.head != base
            && let Ok(Some(receipt)) = self
                .read_back(&current.head, &message, &old, &changes)
                .await
        {
            return Ok(receipt);
        }
        Err("publication unconfirmed; original CAS was not repeated".into())
    }

    async fn target(&self) -> Result<Target> {
        let data = self.graphql(
            "query Target($repo: ID!, $pr: Int!, $reference: String!) { node(id: $repo) { ... on Repository { id nameWithOwner defaultBranchRef { name } pullRequest(number: $pr) { number state isDraft baseRefName headRefName headRefOid headRepository { id } } ref(qualifiedName: $reference) { id target { oid } } } } }",
            json!({"repo":self.policy.repository_node_id, "pr":self.policy.pr,
                "reference":format!("refs/heads/{}", self.policy.head_ref)}),
        ).await?;
        let repo = &data["node"];
        let pull = &repo["pullRequest"];
        let reference = &repo["ref"];
        let head = reference["target"]["oid"].as_str().filter(|s| oid(s));
        let Some((head, ref_id)) = head.zip(reference["id"].as_str().filter(|s| !s.is_empty()))
        else {
            return Err("authorized branch does not exist".into());
        };
        if repo["id"] != self.policy.repository_node_id
            || repo["nameWithOwner"] != self.policy.repository
            || pull["number"].as_u64() != Some(self.policy.pr)
            || pull["headRepository"]["id"] != self.policy.repository_node_id
            || pull["headRefName"] != self.policy.head_ref
            || pull["headRefOid"] != head
            || repo["defaultBranchRef"]["name"]
                .as_str()
                .is_none_or(|name| name == self.policy.head_ref)
            || pull["baseRefName"]
                .as_str()
                .is_none_or(|name| name == self.policy.head_ref)
        {
            return Err("GitHub repository, PR or head identity mismatch".into());
        }
        Ok(Target {
            ref_id: ref_id.into(),
            head: head.into(),
            open: pull["state"] == "OPEN" && pull["isDraft"] == false,
        })
    }

    async fn read_back(
        &self,
        head: &str,
        message: &str,
        old: &Tree,
        changes: &[Change],
    ) -> Result<Option<Receipt>> {
        let commit = self.git("commits", head).await?;
        if commit["message"] != message
            || commit["parents"].as_array().is_none_or(|parents| {
                parents.len() != 1 || parents[0]["sha"] != self.policy.expected_head_oid
            })
        {
            return Ok(None);
        }
        let new = self.tree(&commit, head).await?;
        let changed = |path: &str| changes.iter().any(|change| change.path == path);
        if old.iter().chain(&new).any(|(path, entry)| {
            entry.kind != "tree" && !changed(path) && old.get(path) != new.get(path)
        }) {
            return Ok(None);
        }
        for change in changes {
            match (new.get(&change.path), &change.contents_base64) {
                (None, None) => (),
                (Some(entry), Some(expected)) if entry.kind == "blob" && entry.mode == "100644" => {
                    let blob = self.git("blobs", &entry.sha).await?;
                    let Some(contents) = blob["content"].as_str() else {
                        return Ok(None);
                    };
                    if blob["encoding"] != "base64"
                        || blob["sha"] != entry.sha
                        || contents.replace('\n', "") != *expected
                    {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(Receipt {
            oid: head.into(),
            read_back: true,
        }))
    }

    async fn tree(&self, commit: &Value, head: &str) -> Result<Tree> {
        let tree_oid = commit["tree"]["sha"]
            .as_str()
            .filter(|s| oid(s))
            .ok_or("missing commit tree")?;
        let tree = self.git("trees", tree_oid).await?;
        if commit["sha"] != head || tree["sha"] != tree_oid || tree["truncated"] != false {
            return Err("GitHub did not return a complete immutable tree".into());
        }
        let mut entries = BTreeMap::new();
        for entry in tree["tree"].as_array().ok_or("missing tree entries")? {
            let path = entry["path"].as_str().ok_or("missing tree path")?;
            if entries
                .insert(path.to_owned(), serde_json::from_value(entry.clone())?)
                .is_some()
            {
                return Err("duplicate tree path".into());
            }
        }
        Ok(entries)
    }

    async fn git(&self, kind: &str, sha: &str) -> Result<Value> {
        if !oid(sha) {
            return Err("invalid Git object SHA".into());
        }
        let url = format!(
            "{}/repos/{}/git/{kind}/{sha}",
            self.api, self.policy.repository
        );
        let mut request = self.client.get(url).bearer_auth(&self.token);
        if kind == "trees" {
            request = request.query(&[("recursive", "1")]);
        }
        Ok(request
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let response: Value = self
            .client
            .post(format!("{}/graphql", self.api))
            .bearer_auth(&self.token)
            .json(&json!({"query":query,"variables":variables}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if response.get("errors").is_some() || !response["data"].is_object() {
            return Err("GitHub GraphQL request rejected".into());
        }
        Ok(response["data"].clone())
    }
}
