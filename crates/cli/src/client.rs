//! HTTP and SSE client for `krakozhia-server`.

use std::path::Path;
use std::time::Duration;

use eventsource_stream::Eventsource as _;
use futures_util::StreamExt as _;
use krakozhia_api::error::{ErrorCode, ErrorEnvelope};
use krakozhia_api::events::{ReviewEvent, ReviewInitialState};
use krakozhia_api::kb::{
    KbBenchmark, KbDocumentDetail, KbDocumentSummary, KbProject, KbSearchRequest, KbSearchResponse,
    ListKbDocsRequest, QueryKbBenchmarksRequest, QueryKbBenchmarksResponse,
    RecordKbBenchmarkRequest, SaveKbDocRequest, SaveKbDocResponse, UpsertKbProjectRequest,
};
use krakozhia_api::secrets::redact_error;
use krakozhia_api::types::{
    AddRevisionRequest, CreateReviewRequest, CreateReviewResponse, MAX_HTTP_BODY_BYTES,
    ReviewAuditDetailResponse, ReviewSkillDetail, ReviewSkillSummary, ReviewStatus, ReviewSummary,
    StartAuditRequest, UpsertReviewSkillRequest,
};
use krakozhia_api::url::{encode_path_segment, normalize_server_url, resolve_server_url};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode};
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::time::sleep;

const MAX_HEALTHCHECK_BODY_BYTES: usize = 4096;
const MAX_ERROR_CHARS: usize = 512;
const WATCH_BACKOFFS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Error returned by `CliClient` operations.
#[derive(Debug, Error)]
pub enum CliClientError {
    /// Server returned an HTTP error status.
    #[error("HTTP {status}: {message}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Optional structured API error code.
        code: Option<ErrorCode>,
        /// Redacted error message.
        message: String,
    },
    /// Response exceeded the 64 MiB limit.
    #[error("response body exceeds {MAX_HTTP_BODY_BYTES} bytes")]
    ResponseTooLarge,
    /// Invalid healthcheck URL input.
    #[error("{0}")]
    InvalidUrl(String),
    /// Network or TLS transport failure.
    #[error("{0}")]
    Transport(#[from] reqwest::Error),
    /// JSON decoding failure.
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    /// Server-sent event stream closed with an error.
    #[error("event stream error: {0}")]
    Stream(String),
}

impl CliClientError {
    fn is_permanent_watch_error(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 400 | 401 | 403 | 404 | 409,
                ..
            } | Self::Http {
                code: Some(ErrorCode::InvalidArgument | ErrorCode::NotFound | ErrorCode::Conflict),
                ..
            }
        )
    }
}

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

/// Filter parameters for `GET /api/v1/reviews`.
#[derive(Debug, Clone, Default)]
pub struct ListReviewsParams {
    /// Optional project scope filter.
    pub project: Option<String>,
    /// Optional review status filter.
    pub status: Option<String>,
    /// Maximum number of reviews to return.
    pub limit: i64,
}

/// Outcome of a single SSE watch connection attempt.
enum WatchAttempt {
    Matched(ReviewEvent),
    Retry { progressed: bool },
}

/// Mutable approval-suppression state carried across SSE reconnects.
struct WatchState {
    ignore_approved: bool,
    ignore_approved_rev: i32,
}

/// Async HTTP/JSON and SSE client for `krakozhia-server`.
#[derive(Clone)]
pub struct CliClient {
    base_url: String,
    http: Client,
    stream_http: Client,
}

impl CliClient {
    /// Creates a new `CliClient` targeting normalized `base_url`.
    pub fn new(base_url: String) -> Result<Self, CliClientError> {
        let http = Client::builder()
            .gzip(true)
            .timeout(Duration::from_secs(60))
            .build()?;
        let stream_http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
            stream_http,
        })
    }

    /// Sends `POST /api/v1/reviews`.
    pub async fn create_review(
        &self,
        req: &CreateReviewRequest,
    ) -> Result<CreateReviewResponse, CliClientError> {
        let url = format!("{}/api/v1/reviews", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/reviews/{id}/revisions`.
    pub async fn add_review_revision(
        &self,
        review_id: &str,
        req: &AddRevisionRequest,
    ) -> Result<CreateReviewResponse, CliClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/revisions",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/reviews`.
    pub async fn list_reviews(
        &self,
        params: &ListReviewsParams,
    ) -> Result<Vec<ReviewSummary>, CliClientError> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(project) = params
            .project
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            query.push(("project", project.to_string()));
        }
        if let Some(status) = params
            .status
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("all"))
        {
            query.push(("status", status.to_string()));
        }
        if params.limit > 0 {
            query.push(("limit", params.limit.to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/reviews", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/reviews/{id}`.
    pub async fn delete_review(&self, review_id: &str) -> Result<(), CliClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(())
    }

    /// Sends `POST /api/v1/reviews/{id}/audits`.
    pub async fn start_review_audit(
        &self,
        review_id: &str,
        req: &StartAuditRequest,
    ) -> Result<ReviewAuditDetailResponse, CliClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/audits",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Connects to `GET /api/v1/reviews/{id}/events?role=agent` and waits for a wakeup event.
    pub async fn watch_review(
        &self,
        review_id: &str,
        ignore_approved: bool,
    ) -> Result<ReviewEvent, CliClientError> {
        let mut state = WatchState {
            ignore_approved,
            ignore_approved_rev: 0,
        };
        let mut attempt = 0usize;

        loop {
            match self.watch_review_once(review_id, &mut state).await {
                Ok(WatchAttempt::Matched(ev)) => return Ok(ev),
                Ok(WatchAttempt::Retry { progressed }) => {
                    if progressed {
                        attempt = 0;
                    }
                    let delay = WATCH_BACKOFFS[attempt.min(WATCH_BACKOFFS.len() - 1)];
                    attempt = attempt.saturating_add(1);
                    sleep(delay).await;
                }
                Err(err) if err.is_permanent_watch_error() => return Err(err),
                Err(_) => {
                    let delay = WATCH_BACKOFFS[attempt.min(WATCH_BACKOFFS.len() - 1)];
                    attempt = attempt.saturating_add(1);
                    sleep(delay).await;
                }
            }
        }
    }

    async fn watch_review_once(
        &self,
        review_id: &str,
        state: &mut WatchState,
    ) -> Result<WatchAttempt, CliClientError> {
        let mut query = vec![("role", "agent".to_string())];
        if state.ignore_approved {
            query.push(("ignore_approved", "true".to_string()));
        }
        if state.ignore_approved_rev > 0 {
            query.push((
                "ignore_approved_revision",
                state.ignore_approved_rev.to_string(),
            ));
        }
        let url = append_query_params(
            &format!(
                "{}/api/v1/reviews/{}/events",
                self.base_url,
                encode_path_segment(review_id)
            ),
            &query,
        );

        let resp = self.stream_http.get(url).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(read_http_error(resp).await);
        }

        let mut events = resp.bytes_stream().eventsource();
        let mut progressed = false;

        while let Some(frame) = events.next().await {
            let event = match frame {
                Ok(ev) => ev,
                Err(err) => {
                    if progressed {
                        return Ok(WatchAttempt::Retry { progressed: true });
                    }
                    return Err(CliClientError::Stream(redact_error(
                        &err.to_string(),
                        MAX_ERROR_CHARS,
                    )));
                }
            };
            let data = event.data.trim();
            if data.is_empty() {
                continue;
            }
            if event.event == "initial_state" {
                if let Ok(init) = serde_json::from_str::<ReviewInitialState>(data) {
                    if init.review_status != ReviewStatus::Approved {
                        state.ignore_approved = false;
                        state.ignore_approved_rev = 0;
                    } else if state.ignore_approved
                        && state.ignore_approved_rev == 0
                        && init.current_revision > 0
                    {
                        state.ignore_approved_rev = init.current_revision;
                    }
                }
                continue;
            }

            let Ok(mut ev) = serde_json::from_str::<ReviewEvent>(data) else {
                continue;
            };
            if ev.event.is_empty() {
                ev.event = event.event;
            }
            progressed = true;

            match ev.event.as_str() {
                "revision.created" | "revision.ready" => {
                    state.ignore_approved = false;
                    state.ignore_approved_rev = 0;
                }
                "review.status"
                    if ev.status != "approved"
                        || (state.ignore_approved_rev > 0
                            && ev.revision > state.ignore_approved_rev) =>
                {
                    state.ignore_approved = false;
                    state.ignore_approved_rev = 0;
                }
                _ => {}
            }

            if is_agent_wakeup_event(&ev, state.ignore_approved) {
                return Ok(WatchAttempt::Matched(ev));
            }
        }

        Ok(WatchAttempt::Retry { progressed })
    }

    /// Sends `GET /api/v1/skills`.
    pub async fn list_skills(
        &self,
        params: &ListSkillsParams,
    ) -> Result<Vec<ReviewSkillSummary>, CliClientError> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(project) = params
            .project
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            query.push(("project", project.to_string()));
        }
        if params.include_general {
            query.push(("include_general", "true".to_string()));
        }
        if params.language_agnostic_only {
            query.push(("language_agnostic_only", "true".to_string()));
        } else if !params.languages.is_empty() {
            query.push(("languages", params.languages.join(",")));
        }
        if let Some(lens) = params
            .lens
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            query.push(("lens", lens.to_string()));
        }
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
    pub async fn get_skill(&self, name: &str) -> Result<ReviewSkillDetail, CliClientError> {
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
    ) -> Result<ReviewSkillSummary, CliClientError> {
        let url = format!(
            "{}/api/v1/skills/{}",
            self.base_url,
            encode_path_segment(name)
        );
        let resp = self.http.put(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/skills/{name}`.
    pub async fn delete_skill(&self, name: &str) -> Result<(), CliClientError> {
        let url = format!(
            "{}/api/v1/skills/{}",
            self.base_url,
            encode_path_segment(name)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(())
    }

    /// Sends `GET /api/v1/kb/projects`.
    pub async fn list_kb_projects(
        &self,
        parent_slug: Option<&str>,
    ) -> Result<Vec<KbProject>, CliClientError> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(parent) = parent_slug.map(str::trim).filter(|v| !v.is_empty()) {
            query.push(("parent_slug", parent.to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/kb/projects", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/kb/projects`.
    pub async fn upsert_kb_project(
        &self,
        req: &UpsertKbProjectRequest,
    ) -> Result<KbProject, CliClientError> {
        let url = format!("{}/api/v1/kb/projects", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/kb/projects/{slug}`.
    pub async fn delete_kb_project(&self, slug: &str) -> Result<(), CliClientError> {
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
    ) -> Result<SaveKbDocResponse, CliClientError> {
        let url = format!("{}/api/v1/kb/docs", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/docs/{id}`.
    pub async fn get_kb_doc(&self, id: &str) -> Result<KbDocumentDetail, CliClientError> {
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
    ) -> Result<Vec<KbDocumentSummary>, CliClientError> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(project) = req
            .project_slug
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            query.push(("project_slug", project.to_string()));
        }
        if req.include_parents {
            query.push(("include_parents", "true".to_string()));
        }
        if req.include_children {
            query.push(("include_children", "true".to_string()));
        }
        if let Some(source_ref) = req
            .source_ref
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            query.push(("source_ref", source_ref.to_string()));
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
        let url = append_query_params(&format!("{}/api/v1/kb/docs", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/kb/docs/{id}`.
    pub async fn delete_kb_doc(&self, id: &str) -> Result<(), CliClientError> {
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
    pub async fn search_kb(
        &self,
        req: &KbSearchRequest,
    ) -> Result<KbSearchResponse, CliClientError> {
        let mut query: Vec<(&str, String)> = vec![("q", req.query.trim().to_string())];
        if let Some(project) = req
            .project_slug
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            query.push(("project_slug", project.to_string()));
        }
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
    ) -> Result<KbBenchmark, CliClientError> {
        let url = format!("{}/api/v1/kb/benchmarks", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/benchmarks`.
    pub async fn list_kb_benchmarks(
        &self,
        req: &QueryKbBenchmarksRequest,
    ) -> Result<QueryKbBenchmarksResponse, CliClientError> {
        let query = kb_benchmark_query_params(req);
        let url = append_query_params(&format!("{}/api/v1/kb/benchmarks", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/kb/benchmarks/compare`.
    pub async fn compare_kb_benchmarks(
        &self,
        req: &QueryKbBenchmarksRequest,
    ) -> Result<QueryKbBenchmarksResponse, CliClientError> {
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
    let mut query: Vec<(&'static str, String)> = Vec::new();
    let project = req.project_slug.trim();
    if !project.is_empty() {
        query.push(("project_slug", project.to_string()));
    }
    if let Some(suite) = req
        .suite
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(("suite", suite.to_string()));
    }
    if let Some(name) = req.name.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        query.push(("name", name.to_string()));
    }
    if let Some(commit) = req
        .commit_sha
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(("commit_sha", commit.to_string()));
    }
    if let Some(env_label) = req
        .env_label
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(("env_label", env_label.to_string()));
    }
    if let Some(baseline_id) = req
        .baseline_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(("baseline_id", baseline_id.to_string()));
    }
    if let Some(baseline_commit) = req
        .baseline_commit_sha
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(("baseline_commit_sha", baseline_commit.to_string()));
    }
    if let Some(limit) = req.limit {
        query.push(("limit", limit.to_string()));
    }
    query
}

/// Resolves the target URL for `krakozhia healthcheck`.
///
/// Explicit `--url` accepts either a base URL (appends `/healthz`) or an explicit health path.
pub fn resolve_healthcheck_url(
    flag_url: Option<&str>,
    env_url: Option<&str>,
    config_path: Option<&Path>,
) -> Result<String, CliClientError> {
    let Some(raw) = flag_url.map(str::trim).filter(|v| !v.is_empty()) else {
        let base = resolve_server_url(None, env_url, config_path)
            .map_err(|err| CliClientError::InvalidUrl(err.message))?;
        return Ok(format!("{base}/healthz"));
    };

    if raw.contains('@')
        || raw.contains('?')
        || raw.contains('#')
        || raw.chars().any(char::is_whitespace)
    {
        return Err(CliClientError::InvalidUrl(
            "invalid --url: http or https URL without userinfo, query, fragment, or whitespace is required"
                .to_string(),
        ));
    }

    let Some((raw_scheme, after_scheme)) = raw.split_once("://") else {
        return Err(CliClientError::InvalidUrl(
            "invalid --url: http or https URL with host is required".to_string(),
        ));
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(CliClientError::InvalidUrl(
            "invalid --url: http or https URL with host is required".to_string(),
        ));
    }

    match after_scheme.split_once('/') {
        None => {
            let base =
                normalize_server_url(raw).map_err(|err| CliClientError::InvalidUrl(err.message))?;
            Ok(format!("{base}/healthz"))
        }
        Some((authority, "")) => {
            let base = normalize_server_url(&format!("{scheme}://{authority}"))
                .map_err(|err| CliClientError::InvalidUrl(err.message))?;
            Ok(format!("{base}/healthz"))
        }
        Some((authority, path)) => {
            let base = normalize_server_url(&format!("{scheme}://{authority}"))
                .map_err(|err| CliClientError::InvalidUrl(err.message))?;
            Ok(format!("{base}/{path}"))
        }
    }
}

/// Probes `target_url` without following redirects and requires HTTP 200.
pub async fn healthcheck(target_url: &str) -> Result<(), CliClientError> {
    let http = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;
    let mut resp = http.get(target_url).send().await?;
    let status = resp.status();

    let mut read_bytes = 0usize;
    while let Some(chunk) = resp.chunk().await? {
        read_bytes = read_bytes.saturating_add(chunk.len());
        if read_bytes >= MAX_HEALTHCHECK_BODY_BYTES {
            break;
        }
    }

    if status != StatusCode::OK {
        return Err(CliClientError::Http {
            status: status.as_u16(),
            code: None,
            message: format!("healthcheck returned status {}", status.as_u16()),
        });
    }
    Ok(())
}

fn is_agent_wakeup_event(ev: &ReviewEvent, ignore_approved: bool) -> bool {
    match ev.event.as_str() {
        "agent_review.ready_for_triage" | "findings.fix_approved" | "review.deleted" => true,
        "review.status" => match ev.status.as_str() {
            "approved" => !ignore_approved,
            "changes_requested" | "archived" => true,
            _ => false,
        },
        _ => false,
    }
}

async fn read_bounded_bytes(mut resp: Response) -> Result<(StatusCode, Vec<u8>), CliClientError> {
    let status = resp.status();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_HTTP_BODY_BYTES {
            return Err(CliClientError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

async fn read_http_error(resp: Response) -> CliClientError {
    let status = resp.status();
    match read_bounded_bytes(resp).await {
        Ok((status, body)) => http_error_from_body(status, &body),
        Err(err) if !status.is_success() => CliClientError::Http {
            status: status.as_u16(),
            code: None,
            message: redact_error(&err.to_string(), MAX_ERROR_CHARS),
        },
        Err(err) => err,
    }
}

fn http_error_from_body(status: StatusCode, body: &[u8]) -> CliClientError {
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(body) {
        return CliClientError::Http {
            status: status.as_u16(),
            code: Some(env.error.code),
            message: redact_error(&env.error.message, MAX_ERROR_CHARS),
        };
    }
    let fallback = String::from_utf8_lossy(body).trim().to_string();
    let message = if fallback.is_empty() {
        if status == StatusCode::NOT_FOUND {
            "not found".to_string()
        } else {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_string()
        }
    } else {
        redact_error(&fallback, MAX_ERROR_CHARS)
    };
    CliClientError::Http {
        status: status.as_u16(),
        code: None,
        message,
    }
}

async fn ensure_success(resp: Response) -> Result<Vec<u8>, CliClientError> {
    let (status, body) = read_bounded_bytes(resp).await?;
    if status.is_success() {
        return Ok(body);
    }
    Err(http_error_from_body(status, &body))
}

async fn decode_bounded_json<T: DeserializeOwned>(resp: Response) -> Result<T, CliClientError> {
    let body = ensure_success(resp).await?;
    Ok(serde_json::from_slice(&body)?)
}

fn append_query_params(base: &str, params: &[(&str, String)]) -> String {
    if params.is_empty() {
        return base.to_string();
    }
    let mut url = String::from(base);
    for (idx, (key, value)) in params.iter().enumerate() {
        url.push(if idx == 0 { '?' } else { '&' });
        url.push_str(&encode_path_segment(key));
        url.push('=');
        url.push_str(&encode_path_segment(value));
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_healthcheck_url_appends_healthz_for_base_urls_and_preserves_paths() {
        let cases = [
            (
                "base_without_slash",
                Some("http://127.0.0.1:8080"),
                Some("http://127.0.0.1:8080/healthz"),
            ),
            (
                "base_with_slash",
                Some("https://kb.lab.rustatian.me/"),
                Some("https://kb.lab.rustatian.me/healthz"),
            ),
            (
                "explicit_healthz",
                Some("http://127.0.0.1:8080/healthz"),
                Some("http://127.0.0.1:8080/healthz"),
            ),
            (
                "explicit_custom_path",
                Some("http://127.0.0.1:8080/readyz"),
                Some("http://127.0.0.1:8080/readyz"),
            ),
            ("rejects_userinfo", Some("https://u:p@example.com"), None),
            (
                "rejects_query",
                Some("http://127.0.0.1:8080/healthz?a=1"),
                None,
            ),
            ("rejects_ftp", Some("ftp://127.0.0.1:8080/healthz"), None),
        ];

        for (name, input, expected) in cases {
            let actual = resolve_healthcheck_url(input, None, None);
            match expected {
                Some(want) => assert_eq!(actual.unwrap(), want, "case {name}"),
                None => assert!(actual.is_err(), "case {name} expected err"),
            }
        }
    }

    #[tokio::test]
    async fn read_http_error_preserves_status_when_error_body_read_fails() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept conn");
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let raw = b"HTTP/1.1 404 Not Found\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial";
            let _ = stream.write_all(raw).await;
            let _ = stream.shutdown().await;
        });

        let client = Client::new();
        let resp = client
            .get(format!("http://{addr}/api/v1/reviews/rev_1/events"))
            .send()
            .await
            .expect("receive 404 headers");
        let err = read_http_error(resp).await;
        assert!(
            matches!(err, CliClientError::Http { status: 404, .. }),
            "expected Http 404, got {err:?}"
        );
        assert!(err.is_permanent_watch_error());
    }
}
