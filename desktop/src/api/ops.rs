use crate::pb::{
    BuiltinInjectedSkill, GetPromptsRequest, GetPromptsResponse, PromptTemplate, ReviewSkillSummary,
};

use super::client::{GrpcClient, RpcCall, ops_client, rpc_request};

/// Agent prompt template returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptTemplateItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub body_md: String,
    pub category: String,
}

impl From<PromptTemplate> for PromptTemplateItem {
    fn from(t: PromptTemplate) -> Self {
        Self {
            id: t.id,
            title: t.title,
            description: t.description,
            body_md: t.body_md,
            category: t.category,
        }
    }
}

/// Bundled agent skill returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuiltinSkillItem {
    pub name: String,
    pub description: String,
    pub content_md: String,
}

impl From<BuiltinInjectedSkill> for BuiltinSkillItem {
    fn from(s: BuiltinInjectedSkill) -> Self {
        Self {
            name: s.name,
            description: s.description,
            content_md: s.content_md,
        }
    }
}

/// Database-backed review skill summary returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewSkillSummaryItem {
    pub name: String,
    pub description: String,
    pub project: String,
    pub languages: Vec<String>,
    pub path_patterns: Vec<String>,
    pub lenses: Vec<String>,
    pub enabled: bool,
    pub has_overlay: bool,
    pub file_count: i32,
    pub total_bytes: i64,
}

impl From<ReviewSkillSummary> for ReviewSkillSummaryItem {
    fn from(s: ReviewSkillSummary) -> Self {
        Self {
            name: s.name,
            description: s.description,
            project: s.project,
            languages: s.languages,
            path_patterns: s.path_patterns,
            lenses: s.lenses,
            enabled: s.enabled,
            has_overlay: s.has_overlay,
            file_count: s.file_count,
            total_bytes: s.total_bytes,
        }
    }
}

/// Agent prompt templates, bundled skills, and database review skills from `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptsCatalog {
    pub templates: Vec<PromptTemplateItem>,
    pub skills: Vec<BuiltinSkillItem>,
    pub review_skills: Vec<ReviewSkillSummaryItem>,
}

impl From<GetPromptsResponse> for PromptsCatalog {
    fn from(resp: GetPromptsResponse) -> Self {
        Self {
            templates: resp.templates.into_iter().map(Into::into).collect(),
            skills: resp.skills.into_iter().map(Into::into).collect(),
            review_skills: resp.review_skills.into_iter().map(Into::into).collect(),
        }
    }
}

impl GrpcClient {
    /// Fetches base review audit prompt templates and bundled agent skills via `OpsService.GetPrompts`.
    pub fn get_prompts(&self) -> RpcCall<PromptsCatalog> {
        self.spawn_unary(|conn| async move {
            let mut client = ops_client(&conn);
            let resp = client
                .get_prompts(rpc_request(GetPromptsRequest {}))
                .await?
                .into_inner();
            Ok(PromptsCatalog::from(resp))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_catalog_maps_category_and_review_skills() {
        let catalog = PromptsCatalog::from(GetPromptsResponse {
            templates: vec![PromptTemplate {
                id: "review-lens".to_string(),
                title: "Review Lens".to_string(),
                description: "Guides code review audits".to_string(),
                body_md: "Reply via MCP.".to_string(),
                category: "review".to_string(),
            }],
            skills: vec![BuiltinInjectedSkill {
                name: "krakozhia".to_string(),
                description: "Review access".to_string(),
                content_md: "# Krakozhia".to_string(),
            }],
            review_skills: vec![ReviewSkillSummary {
                name: "use-modern-go".to_string(),
                description: "Modern Go rules".to_string(),
                project: "krakozhia".to_string(),
                languages: vec!["go".to_string()],
                path_patterns: vec!["**/*.go".to_string()],
                lenses: vec!["codex".to_string()],
                enabled: true,
                has_overlay: true,
                file_count: 3,
                total_bytes: 4096,
            }],
        });

        assert_eq!(catalog.templates.len(), 1);
        assert_eq!(catalog.templates[0].category, "review");
        assert_eq!(catalog.skills.len(), 1);
        assert_eq!(catalog.review_skills.len(), 1);
        let sk = &catalog.review_skills[0];
        assert_eq!(sk.name, "use-modern-go");
        assert_eq!(sk.project, "krakozhia");
        assert_eq!(sk.languages, vec!["go"]);
        assert_eq!(sk.path_patterns, vec!["**/*.go"]);
        assert_eq!(sk.lenses, vec!["codex"]);
        assert!(sk.enabled);
        assert!(sk.has_overlay);
        assert_eq!(sk.file_count, 3);
        assert_eq!(sk.total_bytes, 4096);
    }
}
