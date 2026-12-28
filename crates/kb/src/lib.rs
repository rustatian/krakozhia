//! Krakozhia Knowledge Base service backed by PostgreSQL, `pgvector`, Gemini Embedding 2, and `/mcp`.

use std::collections::BTreeMap;

use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::kb::{
    KB_DEFAULT_SEARCH_LIMIT, KB_EMBEDDING_MODEL, KB_MAX_CHUNKS, KB_MAX_DOC_BYTES,
    KB_MAX_SEARCH_LIMIT, KbReviewSearchResponse, KbReviewSyncPayload, KbReviewSyncResponse,
    KbSearchRequest, KbSearchResponse, SaveKbDocRequest, SaveKbDocResponse, SearchKbReviewsRequest,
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
use self::store::reviews::build_finding_search_text;
use self::store::{
    FindingEmbeddingUpdate, KbChunkWrite, KbDocUpsertInput, KbReviewSearchParams, KbSearchParams,
    api_err,
};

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

/// Embeds new or changed review findings outside any database transaction and upserts review history.
pub async fn sync_review(
    store: &Store,
    embedder: &GeminiEmbedder,
    payload: &KbReviewSyncPayload,
) -> Result<KbReviewSyncResponse, StoreError> {
    let review_id = payload.review.id.trim();
    validate_review_id(review_id).map_err(api_err)?;
    require_non_empty("review.title", &payload.review.title)?;

    let existing = store.fetch_existing_finding_embeddings(review_id).await?;
    let mut to_embed_ids = Vec::new();
    let mut to_embed_texts = Vec::new();

    for audit in &payload.audits {
        for finding in &audit.findings {
            if finding.duplicate_of_id.is_some() {
                continue;
            }
            let prepared = build_finding_search_text(finding);
            let unchanged = existing.get(&finding.id).is_some_and(|prev| {
                prev.has_embedding
                    && prev.embedding_sha256 == prepared.sha256
                    && prev.embedding_model == KB_EMBEDDING_MODEL
            });
            if !unchanged {
                to_embed_ids.push(finding.id);
                to_embed_texts.push(prepared.text);
            }
        }
    }

    let (embeddings, embedded_findings, warning) = if to_embed_texts.is_empty() {
        (BTreeMap::new(), 0usize, None)
    } else {
        let batch = embedder.embed_texts(&to_embed_texts).await;
        let mut map = BTreeMap::new();
        for (finding_id, vec_opt) in to_embed_ids.into_iter().zip(batch.vectors) {
            if let Some(vector) = vec_opt {
                map.insert(
                    finding_id,
                    FindingEmbeddingUpdate {
                        vector,
                        embedding_model: KB_EMBEDDING_MODEL.to_string(),
                    },
                );
            }
        }
        (map, batch.embedded_count, batch.warning)
    };

    let sync = store.upsert_review_sync(payload, &embeddings).await?;
    Ok(KbReviewSyncResponse {
        review_id: review_id.to_string(),
        project_slug: sync.project_slug,
        revisions_synced: sync.revisions_synced,
        audits_synced: sync.audits_synced,
        findings_synced: sync.findings_synced,
        embedded_findings,
        warning,
    })
}

/// Runs hybrid, lexical, or pure SQL-filtered search over persisted review findings.
pub(crate) async fn search_reviews(
    store: &Store,
    embedder: &GeminiEmbedder,
    req: &SearchKbReviewsRequest,
) -> Result<KbReviewSearchResponse, StoreError> {
    let query = req.query.trim();
    let project_slug = normalize_optional_slug(req.project_slug.as_deref())?;
    let limit =
        clamp_limit(req.limit, KB_DEFAULT_SEARCH_LIMIT, KB_MAX_SEARCH_LIMIT).map_err(api_err)?;

    let mut query_embedding = None;
    let mut warning = None;
    if !query.is_empty() {
        match embedder.embed_query(query).await {
            QueryEmbedOutcome::Vector(vec) => query_embedding = Some(vec),
            QueryEmbedOutcome::Fallback { warning: message } => warning = Some(message),
        }
    }
    let used_embeddings = query_embedding.is_some();

    let hits = store
        .search_kb_reviews(KbReviewSearchParams {
            query,
            project_slug: project_slug.as_deref(),
            category: req.category,
            severity: req.severity,
            verification_status: req.verification_status,
            node_key: req.node_key.as_deref(),
            limit,
            query_embedding,
        })
        .await?;

    Ok(KbReviewSearchResponse {
        hits,
        used_embeddings,
        warning,
    })
}
