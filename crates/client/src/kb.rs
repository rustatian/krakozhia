//! Knowledge base HTTP endpoints.

use krakozhia_protocol::kb::{
    KbBenchmark, KbDocumentDetail, KbDocumentSummary, KbProject, KbSearchRequest, KbSearchResponse,
    ListKbDocsRequest, QueryKbBenchmarksRequest, QueryKbBenchmarksResponse,
    RecordKbBenchmarkRequest, SaveKbDocRequest, SaveKbDocResponse, UpsertKbProjectRequest,
};
use krakozhia_protocol::url::encode_path_segment;

use crate::error::ClientError;
use crate::http::{
    KrakozhiaClient, append_query_params, decode_bounded_json, ensure_success, push_non_empty,
};

impl KrakozhiaClient {
    /// Sends `GET /api/v1/kb/projects`.
    pub async fn list_kb_projects(
        &self,
        parent_slug: Option<&str>,
    ) -> Result<Vec<KbProject>, ClientError> {
        let mut query = Vec::new();
        push_non_empty(&mut query, "parent_slug", parent_slug);
        let url = append_query_params(&format!("{}/api/v1/kb/projects", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/kb/projects`.
    pub async fn upsert_kb_project(
        &self,
        req: &UpsertKbProjectRequest,
    ) -> Result<KbProject, ClientError> {
        let url = format!("{}/api/v1/kb/projects", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/kb/projects/{slug}`.
    pub async fn delete_kb_project(&self, slug: &str) -> Result<(), ClientError> {
        let url = format!(
            "{}/api/v1/kb/projects/{}",
            self.base_url,
            encode_path_segment(slug)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(())
    }

    /// Sends `POST /api/v1/kb/docs`.
    pub async fn save_kb_doc(
        &self,
        req: &SaveKbDocRequest,
    ) -> Result<SaveKbDocResponse, ClientError> {
        let url = format!("{}/api/v1/kb/docs", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/docs/{id}`.
    pub async fn get_kb_doc(&self, id: &str) -> Result<KbDocumentDetail, ClientError> {
        let url = format!(
            "{}/api/v1/kb/docs/{}",
            self.base_url,
            encode_path_segment(id)
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/docs`.
    pub async fn list_kb_docs(
        &self,
        req: &ListKbDocsRequest,
    ) -> Result<Vec<KbDocumentSummary>, ClientError> {
        let mut query = Vec::new();
        push_non_empty(&mut query, "project_slug", req.project_slug.as_deref());
        if req.include_parents {
            query.push(("include_parents", "true".to_string()));
        }
        if req.include_children {
            query.push(("include_children", "true".to_string()));
        }
        push_non_empty(&mut query, "source_ref", req.source_ref.as_deref());
        if let Some(kind) = req.kind {
            query.push(("kind", kind.as_str().to_string()));
        }
        let tags = join_non_empty_tags(&req.tags);
        if !tags.is_empty() {
            query.push(("tags", tags));
        }
        if let Some(limit) = req.limit {
            query.push(("limit", limit.to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/kb/docs", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/kb/docs/{id}`.
    pub async fn delete_kb_doc(&self, id: &str) -> Result<(), ClientError> {
        let url = format!(
            "{}/api/v1/kb/docs/{}",
            self.base_url,
            encode_path_segment(id)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(())
    }

    /// Sends `GET /api/v1/kb/search`.
    pub async fn search_kb(&self, req: &KbSearchRequest) -> Result<KbSearchResponse, ClientError> {
        let mut query = vec![("q", req.query.trim().to_string())];
        push_non_empty(&mut query, "project_slug", req.project_slug.as_deref());
        if req.include_parents {
            query.push(("include_parents", "true".to_string()));
        }
        if req.include_children {
            query.push(("include_children", "true".to_string()));
        }
        if let Some(kind) = req.kind {
            query.push(("kind", kind.as_str().to_string()));
        }
        let tags = join_non_empty_tags(&req.tags);
        if !tags.is_empty() {
            query.push(("tags", tags));
        }
        if let Some(limit) = req.limit {
            query.push(("limit", limit.to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/kb/search", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/kb/benchmarks`.
    pub async fn record_kb_benchmark(
        &self,
        req: &RecordKbBenchmarkRequest,
    ) -> Result<KbBenchmark, ClientError> {
        let url = format!("{}/api/v1/kb/benchmarks", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/benchmarks`.
    pub async fn list_kb_benchmarks(
        &self,
        req: &QueryKbBenchmarksRequest,
    ) -> Result<QueryKbBenchmarksResponse, ClientError> {
        let query = kb_benchmark_query_params(req);
        let url = append_query_params(&format!("{}/api/v1/kb/benchmarks", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/benchmarks/compare`.
    pub async fn compare_kb_benchmarks(
        &self,
        req: &QueryKbBenchmarksRequest,
    ) -> Result<QueryKbBenchmarksResponse, ClientError> {
        let query = kb_benchmark_query_params(req);
        let url = append_query_params(
            &format!("{}/api/v1/kb/benchmarks/compare", self.base_url),
            &query,
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }
}

fn join_non_empty_tags(tags: &[String]) -> String {
    tags.iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

fn kb_benchmark_query_params(req: &QueryKbBenchmarksRequest) -> Vec<(&'static str, String)> {
    let mut query = Vec::new();
    push_non_empty(&mut query, "project_slug", Some(req.project_slug.as_str()));
    push_non_empty(&mut query, "suite", req.suite.as_deref());
    push_non_empty(&mut query, "name", req.name.as_deref());
    push_non_empty(&mut query, "commit_sha", req.commit_sha.as_deref());
    push_non_empty(&mut query, "env_label", req.env_label.as_deref());
    push_non_empty(&mut query, "baseline_id", req.baseline_id.as_deref());
    push_non_empty(
        &mut query,
        "baseline_commit_sha",
        req.baseline_commit_sha.as_deref(),
    );
    if let Some(limit) = req.limit {
        query.push(("limit", limit.to_string()));
    }
    query
}
