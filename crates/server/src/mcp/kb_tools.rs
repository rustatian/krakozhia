//! Knowledge base MCP tool handlers.

use krakozhia_protocol::kb::{
    GetKbDocRequest, KbListDocsResponse, KbListProjectsResponse, KbSearchRequest,
    ListKbDocsRequest, ListKbProjectsRequest, QueryKbBenchmarksRequest, RecordKbBenchmarkRequest,
    SaveKbDocRequest, UpsertKbProjectRequest,
};
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;
use uuid::Uuid;

use super::{store_tool_error, structured_ok, tool_error};
use crate::http::AppState;

pub(super) async fn list_projects(
    state: &AppState,
    req: ListKbProjectsRequest,
) -> Result<CallToolResult, McpError> {
    match state
        .store
        .list_kb_projects(req.parent_slug.as_deref())
        .await
    {
        Ok(projects) => structured_ok(&KbListProjectsResponse { projects }),
        Err(err) => Ok(store_tool_error(err)),
    }
}

pub(super) async fn upsert_project(
    state: &AppState,
    req: UpsertKbProjectRequest,
) -> Result<CallToolResult, McpError> {
    match state.store.upsert_kb_project(&req).await {
        Ok(project) => structured_ok(&project),
        Err(err) => Ok(store_tool_error(err)),
    }
}

pub(super) async fn save_doc(
    state: &AppState,
    req: SaveKbDocRequest,
) -> Result<CallToolResult, McpError> {
    match crate::kb::save_document(&state.store, &state.embedder, &req).await {
        Ok(saved) => structured_ok(&saved),
        Err(err) => Ok(store_tool_error(err)),
    }
}

pub(super) async fn get_doc(
    state: &AppState,
    req: GetKbDocRequest,
) -> Result<CallToolResult, McpError> {
    let id = non_empty_opt(req.id.as_deref());
    let project_slug = non_empty_opt(req.project_slug.as_deref());
    let source_ref = non_empty_opt(req.source_ref.as_deref());

    let doc = if let Some(raw_id) = id {
        if source_ref.is_some() || project_slug.is_some() {
            return Ok(tool_error(
                "specify either id or project_slug with source_ref, not both",
            ));
        }
        let Ok(doc_id) = Uuid::parse_str(raw_id) else {
            return Ok(tool_error("invalid document id"));
        };
        match state.store.get_kb_document_by_id(doc_id).await {
            Ok(doc) => doc,
            Err(err) => return Ok(store_tool_error(err)),
        }
    } else if let Some(source_ref) = source_ref {
        let Some(project_slug) = project_slug else {
            return Ok(tool_error(
                "project_slug is required when fetching by source_ref",
            ));
        };
        match state
            .store
            .get_kb_document_by_source_ref(project_slug, source_ref)
            .await
        {
            Ok(doc) => doc,
            Err(err) => return Ok(store_tool_error(err)),
        }
    } else {
        return Ok(tool_error("provide id or project_slug with source_ref"));
    };
    structured_ok(&doc)
}

pub(super) async fn list_docs(
    state: &AppState,
    req: ListKbDocsRequest,
) -> Result<CallToolResult, McpError> {
    match state.store.list_kb_documents(&req).await {
        Ok(documents) => structured_ok(&KbListDocsResponse { documents }),
        Err(err) => Ok(store_tool_error(err)),
    }
}

pub(super) async fn search(
    state: &AppState,
    req: KbSearchRequest,
) -> Result<CallToolResult, McpError> {
    match crate::kb::search_documents(&state.store, &state.embedder, &req).await {
        Ok(response) => structured_ok(&response),
        Err(err) => Ok(store_tool_error(err)),
    }
}

pub(super) async fn record_benchmark(
    state: &AppState,
    req: RecordKbBenchmarkRequest,
) -> Result<CallToolResult, McpError> {
    match state.store.record_kb_benchmark(&req).await {
        Ok(saved) => structured_ok(&saved),
        Err(err) => Ok(store_tool_error(err)),
    }
}

pub(super) async fn query_benchmarks(
    state: &AppState,
    req: QueryKbBenchmarksRequest,
) -> Result<CallToolResult, McpError> {
    match state.store.query_kb_benchmarks(&req).await {
        Ok(response) => structured_ok(&response),
        Err(err) => Ok(store_tool_error(err)),
    }
}

fn non_empty_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|val| !val.is_empty())
}
