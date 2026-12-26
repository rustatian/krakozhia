//! Krakozhia Knowledge Base service backed by PostgreSQL, `pgvector`, Gemini Embedding 2, and `/mcp`.

use krakozhia_protocol::kb::{
    KB_DEFAULT_SEARCH_LIMIT, KB_EMBEDDING_MODEL, KB_MAX_CHUNKS, KB_MAX_DOC_BYTES,
    KB_MAX_SEARCH_LIMIT, KbSearchRequest, KbSearchResponse, SaveKbDocRequest, SaveKbDocResponse,
    clamp_limit, normalize_kb_tags, validate_kb_project_slug,
};
use sha2::{Digest, Sha256};

mod chunker;
pub mod config;
pub mod embedder;
pub mod http;
mod mcp;
pub mod metrics;
pub mod store;

pub use store::{Store, StoreError};

use self::embedder::{GeminiEmbedder, QueryEmbedOutcome};
use self::store::kb::{normalize_optional_slug, require_non_empty};
use self::store::{KbChunkWrite, KbDocUpsertInput, KbSearchParams, api_err};

/// Validates, chunks, embeds outside any database transaction, and saves a knowledge base document.
pub(crate) async fn save_document(
    store: &Store,
    embedder: &GeminiEmbedder,
    req: &SaveKbDocRequest,
) -> Result<SaveKbDocResponse, StoreError> {
    let project_slug = validate_kb_project_slug(&req.project_slug).map_err(api_err)?;
    let title = require_non_empty("title", &req.title)?;
    require_non_empty("body_md", &req.body_md)?;
    if req.body_md.len() > KB_MAX_DOC_BYTES {
        return Err(StoreError::InvalidArgument(format!(
            "body_md exceeds {KB_MAX_DOC_BYTES} bytes"
        )));
    }
    let tags = normalize_kb_tags(&req.tags).map_err(api_err)?;
    let source_ref = req.source_ref.trim();

    store.ensure_kb_project_exists(&project_slug).await?;

    let content_sha256 = hex::encode(Sha256::digest(req.body_md.as_bytes()));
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
    // Run external embedding HTTP calls outside database transactions.
    let batch = embedder.embed_chunks(title, &chunks).await;
    let embedding_model = if !chunks.is_empty() && batch.embedded_count == chunks.len() {
        KB_EMBEDDING_MODEL
    } else {
        ""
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
            project_slug: &project_slug,
            kind: req.kind,
            title,
            source_ref,
            body_md: &req.body_md,
            tags: &tags,
            content_sha256: &content_sha256,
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

/// Embeds the query outside any database transaction and runs hybrid or lexical search.
pub(crate) async fn search_documents(
    store: &Store,
    embedder: &GeminiEmbedder,
    req: &KbSearchRequest,
) -> Result<KbSearchResponse, StoreError> {
    let query = require_non_empty("query", &req.query)?;
    let project_slug = normalize_optional_slug(req.project_slug.as_deref())?;
    let tags = normalize_kb_tags(&req.tags).map_err(api_err)?;
    let limit =
        clamp_limit(req.limit, KB_DEFAULT_SEARCH_LIMIT, KB_MAX_SEARCH_LIMIT).map_err(api_err)?;

    let mut query_embedding = None;
    let mut warning = None;
    match embedder.embed_query(query).await {
        QueryEmbedOutcome::Vector(vec) => query_embedding = Some(vec),
        QueryEmbedOutcome::Fallback { warning: message } => warning = Some(message),
    }
    let used_embeddings = query_embedding.is_some();

    let hits = store
        .search_kb(KbSearchParams {
            query,
            project_slug: project_slug.as_deref(),
            include_parents: req.include_parents,
            include_children: req.include_children,
            kind: req.kind,
            tags: &tags,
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
