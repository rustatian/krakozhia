//! Review skill HTTP endpoints.

use krakozhia_protocol::skill::{ReviewSkillDetail, ReviewSkillSummary, UpsertReviewSkillRequest};
use krakozhia_protocol::url::encode_path_segment;

use crate::error::ClientError;
use crate::http::{
    KrakozhiaClient, append_query_params, decode_bounded_json, ensure_success, push_non_empty,
};

/// Filter parameters for `GET /api/v1/skills`.
#[derive(Debug, Clone, Default)]
pub struct ListSkillsParams {
    /// Optional project scope filter.
    pub project: Option<String>,
    /// Include global skills alongside `project`.
    pub include_general: bool,
    /// Normalized language filter list.
    pub languages: Vec<String>,
    /// Optional specialist lens filter.
    pub lens: Option<String>,
    /// Include language-agnostic skills alongside `languages`.
    pub include_agnostic: bool,
    /// Return only language-agnostic skills.
    pub language_agnostic_only: bool,
    /// Include disabled skills.
    pub include_disabled: bool,
}

impl KrakozhiaClient {
    /// Sends `GET /api/v1/skills`.
    pub async fn list_skills(
        &self,
        params: &ListSkillsParams,
    ) -> Result<Vec<ReviewSkillSummary>, ClientError> {
        let mut query = Vec::new();
        push_non_empty(&mut query, "project", params.project.as_deref());
        if params.include_general {
            query.push(("include_general", "true".to_string()));
        }
        if params.language_agnostic_only {
            query.push(("language_agnostic_only", "true".to_string()));
        } else if !params.languages.is_empty() {
            query.push(("languages", params.languages.join(",")));
        }
        push_non_empty(&mut query, "lens", params.lens.as_deref());
        if params.include_agnostic {
            query.push(("include_agnostic", "true".to_string()));
        }
        if params.include_disabled {
            query.push(("include_disabled", "true".to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/skills", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/skills/{name}`.
    pub async fn get_skill(&self, name: &str) -> Result<ReviewSkillDetail, ClientError> {
        let url = format!(
            "{}/api/v1/skills/{}",
            self.base_url,
            encode_path_segment(name)
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `PUT /api/v1/skills/{name}`.
    pub async fn upsert_skill(
        &self,
        name: &str,
        req: &UpsertReviewSkillRequest,
    ) -> Result<ReviewSkillSummary, ClientError> {
        let url = format!(
            "{}/api/v1/skills/{}",
            self.base_url,
            encode_path_segment(name)
        );
        let resp = self.http.put(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/skills/{name}`.
    pub async fn delete_skill(&self, name: &str) -> Result<(), ClientError> {
        let url = format!(
            "{}/api/v1/skills/{}",
            self.base_url,
            encode_path_segment(name)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(())
    }
}
