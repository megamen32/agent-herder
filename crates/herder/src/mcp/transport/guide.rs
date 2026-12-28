//! Static discovery content shared by the native and HTTP server layers.
use rmcp::model::{Skill, SkillFrontmatter, SkillResource, SkillResources};

pub const NAME: &str = "via-herder";
pub const URI: &str = "skill://via-herder/SKILL.md";
pub const DESCRIPTION: &str = "Hand out independent work through Agent Herder (LHC).";
pub const TEXT: &str = include_str!("../../../../../docs/system/via-herder/SKILL.md");
pub const INSTRUCTIONS: &str = "For ‘сделай через пастуха’, ‘через LHC’ or 3+ independent items, goal_list {topic} first. Do one 15-minute job yourself.\n\
    Join tiny jobs; goal_set per item (topic, id, state open, full text, check, size S/M/L). Use after for dependencies or shared files.\n\
    Last: assign yourself an unsized item after all for one wake. Never start workers, pick models or poll. See skill://via-herder/SKILL.md or prompt via-herder.";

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
            use $crate::mcp::transport::guide;
            Ok(rmcp::model::ListResourcesResult::with_all_items(vec![
                rmcp::model::Resource::new(guide::URI, guide::NAME).with_mime_type("text/markdown"),
            ]))
        }
        async fn read_resource(
            &self, request: rmcp::model::ReadResourceRequestParams, _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
            use $crate::mcp::transport::guide;
            if request.uri != guide::URI {
                return Err(rmcp::ErrorData::resource_not_found("unknown resource", None));
            }
            Ok(rmcp::model::ReadResourceResult::new(vec![
                rmcp::model::ResourceContents::text(guide::TEXT, guide::URI).with_mime_type("text/markdown"),
            ]).into())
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
