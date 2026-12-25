//! Knowledge base Markdown chunking, Gemini Embedding 2 client, and store orchestration.

use krakozhia_protocol::error::{ApiError, ErrorCode};
use krakozhia_protocol::kb::{
    KB_DEFAULT_SEARCH_LIMIT, KB_EMBEDDING_MODEL, KB_MAX_CHUNKS, KB_MAX_DOC_BYTES,
    KB_MAX_SEARCH_LIMIT, KbSearchRequest, KbSearchResponse, SaveKbDocRequest, SaveKbDocResponse,
    clamp_limit, normalize_kb_tags, validate_kb_project_slug,
};
use krakozhia_protocol::secrets::scan_secrets;
use krakozhia_store::kb::{KbChunkWrite, KbDocUpsertInput, KbSearchParams};
use krakozhia_store::{Store, StoreError};
use sha2::{Digest, Sha256};

pub mod chunker;
pub mod embedder;

use self::embedder::{GeminiEmbedder, QueryEmbedOutcome};

/// Validates, chunks, embeds outside any DB transaction, and persists a knowledge base document.
pub async fn save_document(
    store: &Store,
    embedder: &GeminiEmbedder,
    req: &SaveKbDocRequest,
) -> Result<SaveKbDocResponse, StoreError> {
    let project_slug = validate_kb_project_slug(&req.project_slug).map_err(api_err)?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(StoreError::InvalidArgument("title is required".to_string()));
    }
    if req.body_md.trim().is_empty() {
        return Err(StoreError::InvalidArgument(
            "body_md is required".to_string(),
        ));
    }
    if req.body_md.len() > KB_MAX_DOC_BYTES {
        return Err(StoreError::InvalidArgument(format!(
            "body_md exceeds {KB_MAX_DOC_BYTES} bytes"
        )));
    }
    let tags = normalize_kb_tags(&req.tags).map_err(api_err)?;
    let source_ref = req.source_ref.trim();

    scan_labeled_secrets("title", title)?;
    scan_labeled_secrets("source_ref", source_ref)?;
    for tag in &tags {
        scan_labeled_secrets("tags", tag)?;
    }
    scan_labeled_secrets("body_md", &req.body_md)?;

    store.ensure_kb_project_exists(&project_slug).await?;

    let content_sha256 = sha256_hex(req.body_md.as_bytes());
    if !source_ref.is_empty()
        && let Some(existing) = store
            .find_kb_document_for_reembed_check(&project_slug, source_ref)
            .await?
        && existing.content_sha256 == content_sha256
        && existing.title == title
        && existing.embedding_model == KB_EMBEDDING_MODEL
        && let Some(unchanged) = store
            .touch_unchanged_kb_document(&existing, req.kind, &tags)
            .await?
    {
        return Ok(SaveKbDocResponse {
            document: unchanged.document,
            chunk_count: unchanged.chunk_count,
            embedded_chunks: unchanged.embedded_chunks,
            warning: None,
        });
    }

    let chunks = chunker::chunk_markdown(&req.body_md);
    if chunks.len() > KB_MAX_CHUNKS {
        return Err(StoreError::InvalidArgument(format!(
            "document exceeds {KB_MAX_CHUNKS} chunks"
        )));
    }
    // Keep external embedding HTTP calls outside database transactions.
    let batch = embedder.embed_chunks(title, &chunks).await;
    let embedding_model = if !chunks.is_empty() && batch.embedded_count == chunks.len() {
        KB_EMBEDDING_MODEL.to_string()
    } else {
        String::new()
    };

    let chunk_writes: Vec<KbChunkWrite> = chunks
        .into_iter()
        .zip(batch.vectors)
        .map(|(chunk, embedding)| KbChunkWrite {
            chunk_index: chunk.chunk_index,
            heading: chunk.heading,
            content: chunk.content,
            embedding,
        })
        .collect();
    let chunk_count = chunk_writes.len();

    let document = store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug,
            kind: req.kind,
            title: title.to_string(),
            source_ref: source_ref.to_string(),
            body_md: &req.body_md,
            tags,
            content_sha256,
            embedding_model,
            chunks: chunk_writes,
        })
        .await?;

    Ok(SaveKbDocResponse {
        document,
        chunk_count,
        embedded_chunks: batch.embedded_count,
        warning: batch.warning,
    })
}

/// Embeds the query outside any DB transaction and executes hybrid or lexical knowledge base search.
pub async fn search_documents(
    store: &Store,
    embedder: &GeminiEmbedder,
    req: &KbSearchRequest,
) -> Result<KbSearchResponse, StoreError> {
    let query = req.query.trim();
    if query.is_empty() {
        return Err(StoreError::InvalidArgument("query is required".to_string()));
    }
    let project_slug = req
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_kb_project_slug)
        .transpose()
        .map_err(api_err)?;
    let tags = normalize_kb_tags(&req.tags).map_err(api_err)?;
    let limit =
        clamp_limit(req.limit, KB_DEFAULT_SEARCH_LIMIT, KB_MAX_SEARCH_LIMIT).map_err(api_err)?;

    let (query_embedding, used_embeddings, warning) = match embedder.embed_query(query).await {
        QueryEmbedOutcome::Vector(vec) => (Some(vec), true, None),
        QueryEmbedOutcome::Fallback { warning } => (None, false, Some(warning)),
    };

    let hits = store
        .search_kb(&KbSearchParams {
            query: query.to_string(),
            project_slug,
            include_parents: req.include_parents,
            include_children: req.include_children,
            kind: req.kind,
            tags,
            limit,
            query_embedding,
        })
        .await?;

    Ok(KbSearchResponse {
        hits,
        used_embeddings,
        warning,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn api_err(err: ApiError) -> StoreError {
    match err.code {
        ErrorCode::InvalidArgument => StoreError::InvalidArgument(err.message),
        ErrorCode::NotFound => StoreError::NotFound(err.message),
        ErrorCode::Conflict => StoreError::Conflict(err.message),
        _ => StoreError::Other(err.message),
    }
}

fn scan_labeled_secrets(label: &str, text: &str) -> Result<(), StoreError> {
    if let Some(found) = scan_secrets(text) {
        return Err(StoreError::InvalidArgument(format!(
            "{label} appears to contain a secret ({})",
            found.rule
        )));
    }
    Ok(())
}
