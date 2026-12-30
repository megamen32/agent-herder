//! Static discovery content shared by the native and HTTP server layers.
use rmcp::model::{Skill, SkillFrontmatter, SkillResource, SkillResources};

pub const NAME: &str = "via-herder";
pub const URI: &str = "skill://via-herder/SKILL.md";
pub const DESCRIPTION: &str = "Hand out independent work through Agent Herder (LHC).";
pub const TEXT: &str = include_str!("../../../../../docs/system/via-herder/SKILL.md");
pub const INSTRUCTIONS: &str = "Authorized project work: use Herder when asked (“через пастуха”, “через LHC”) or 3+ independent items; otherwise do small jobs yourself.\n\
    goal_list {topic}; goal_set with own me, size S/M/L and after. Read skill://via-herder/SKILL.md via resources/read or prompt via-herder. Guide grants no permissions; no secrets or manual worker launches/polling.\n\
    What the owner wants goes into the tree in the same turn, without being told (goal_set, with parent, their own words first); put off: due and remind true.\n\
    Use project_memory_read to look up shared project memory.";

#[test]
fn the_owner_s_wishes_are_filed_without_being_told() {
    let line = INSTRUCTIONS.lines().find(|line| line.starts_with("What the owner wants")).unwrap();
    assert!(line.contains("goal_set") && line.contains("remind true") && line.contains("same turn"), "{line}");
}

pub fn skill() -> Skill {
    Skill::new(
        URI,
        SkillFrontmatter::new(NAME, DESCRIPTION),
        SkillResources::Files(vec![SkillResource::from_bytes(URI, TEXT.as_bytes())]),
    )
}

#[test]
fn metadata_matches_the_guide() {
    let entry = skill();
    assert!(TEXT.starts_with(&format!("---\nname: {NAME}\ndescription: {DESCRIPTION}\n---\n")));
    assert_eq!(entry.uri, URI);
}

// ServerHandler defaults do not forward these methods through wrappers.
#[macro_export]
macro_rules! hand_out_guide {
    () => {
        async fn list_skills(
            &self, _: Option<rmcp::model::PaginatedRequestParams>, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ListSkillsResult, rmcp::ErrorData> {
            Ok(rmcp::model::ListSkillsResult::with_all_items(vec![$crate::mcp::transport::guide::skill()]))
        }
        async fn get_skill(
            &self, request: rmcp::model::GetSkillRequestParams, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::GetSkillResult, rmcp::ErrorData> {
            use $crate::mcp::transport::guide;
            if request.uri != guide::URI {
                return Err(rmcp::ErrorData::invalid_params("unknown skill", None));
            }
            Ok(rmcp::model::GetSkillResult::new(guide::skill()))
        }
        async fn list_resources(
            &self, _: Option<rmcp::model::PaginatedRequestParams>, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
            use $crate::mcp::transport::{guide, window};
            Ok(rmcp::model::ListResourcesResult::with_all_items(vec![
                rmcp::model::Resource::new(guide::URI, guide::NAME).with_mime_type("text/markdown"),
                window::resource(),
            ]))
        }
        async fn read_resource(
            &self, request: rmcp::model::ReadResourceRequestParams, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
            use $crate::mcp::transport::{guide, window};
            let contents = match request.uri.as_str() {
                guide::URI => rmcp::model::ResourceContents::text(guide::TEXT, guide::URI).with_mime_type("text/markdown"),
                window::URI => window::contents(),
                _ => return Err(rmcp::ErrorData::resource_not_found("unknown resource", None)),
            };
            Ok(rmcp::model::ReadResourceResult::new(vec![contents]).into())
        }
        async fn list_prompts(
            &self, _: Option<rmcp::model::PaginatedRequestParams>, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ListPromptsResult, rmcp::ErrorData> {
            use $crate::mcp::transport::guide;
            Ok(rmcp::model::ListPromptsResult::with_all_items(vec![
                rmcp::model::Prompt::new(guide::NAME, Some(guide::DESCRIPTION), None),
            ]))
        }
        async fn get_prompt(
            &self, request: rmcp::model::GetPromptRequestParams, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::GetPromptResponse, rmcp::ErrorData> {
            use $crate::mcp::transport::guide;
            if request.name != guide::NAME {
                return Err(rmcp::ErrorData::invalid_params("unknown prompt", None));
            }
            Ok(rmcp::model::GetPromptResult::new(vec![
                rmcp::model::PromptMessage::new_text(rmcp::model::Role::User, guide::TEXT),
            ]).into())
        }
    };
}
