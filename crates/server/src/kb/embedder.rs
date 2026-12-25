//! Gemini Embedding 2 REST client with bounded concurrency and lexical fallback.

use std::fmt;
use std::time::Duration;

use futures_util::stream::{self, StreamExt as _};
use krakozhia_protocol::kb::{KB_EMBEDDING_DIMENSIONS, KB_EMBEDDING_MODEL};
use krakozhia_protocol::secrets::redact_error;
use krakozhia_protocol::url::normalize_server_url;
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::chunker::MarkdownChunk;

/// Default Google Gemini API base URL.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
const EMBED_MAX_CONCURRENCY: usize = 8;
const EMBED_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_EMBED_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_WARNING_CHARS: usize = 256;
const MISSING_KEY_WARNING: &str = "GEMINI_API_KEY is not set; using lexical search fallback";

/// Error returned while constructing a [`GeminiEmbedder`].
#[derive(Debug, Error)]
pub enum EmbedderError {
    /// Configured Gemini base URL failed validation.
    #[error("invalid Gemini base URL: {0}")]
    InvalidBaseUrl(String),
    /// HTTP client construction failed.
    #[error("failed to build HTTP client: {0}")]
    ClientBuild(String),
}

/// Outcome of embedding a single search query.
#[derive(Debug, Clone, PartialEq)]
pub enum QueryEmbedOutcome {
    /// Validated query embedding vector.
    Vector(Vec<f32>),
    /// Query embedding could not be produced; caller should run lexical search.
    Fallback {
        /// Redacted warning explaining why embedding was skipped or failed.
        warning: String,
    },
}

/// Result of embedding a list of document chunks in input order.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkEmbedBatch {
    /// Embedding vector per input chunk, aligned with the input slice index.
    pub vectors: Vec<Option<Vec<f32>>>,
    /// Number of chunks that received a valid embedding vector.
    pub embedded_count: usize,
    /// Optional redacted warning when one or more chunks failed to embed.
    pub warning: Option<String>,
}

#[derive(Serialize)]
struct EmbedContentRequest<'a> {
    model: &'a str,
    content: EmbedContent<'a>,
    #[serde(rename = "outputDimensionality")]
    output_dimensionality: usize,
}

#[derive(Serialize)]
struct EmbedContent<'a> {
    parts: [EmbedPart<'a>; 1],
}

#[derive(Serialize)]
struct EmbedPart<'a> {
    text: &'a str,
}

#[derive(Deserialize)]
struct EmbedContentResponse {
    embedding: EmbeddingPayload,
}

#[derive(Deserialize)]
struct EmbeddingPayload {
    values: Vec<f32>,
}

#[derive(Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorDetail,
}

#[derive(Deserialize)]
struct ApiErrorDetail {
    message: String,
}

struct ChunkPrompt {
    idx: usize,
    text: String,
}

struct IndexedEmbedResult {
    idx: usize,
    outcome: Result<Vec<f32>, String>,
}

struct FirstEmbedError {
    idx: usize,
    message: String,
}

/// REST client for the Gemini Embedding 2 `embedContent` endpoint.
#[derive(Clone)]
pub struct GeminiEmbedder {
    http: Client,
    base_url: String,
    api_key: Option<String>,
}

impl fmt::Debug for GeminiEmbedder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiEmbedder")
            .field("base_url", &self.base_url)
            .field("api_key_configured", &self.api_key.is_some())
            .finish()
    }
}

impl GeminiEmbedder {
    /// Creates an embedder for `base_url` and optional `api_key`.
    pub fn new(base_url: &str, api_key: Option<String>) -> Result<Self, EmbedderError> {
        let normalized_url = normalize_server_url(base_url)
            .map_err(|err| EmbedderError::InvalidBaseUrl(err.message))?;
        let parsed = reqwest::Url::parse(&normalized_url)
            .map_err(|err| EmbedderError::InvalidBaseUrl(err.to_string()))?;
        if parsed.scheme() == "http" {
            let is_loopback = parsed
                .host_str()
                .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]"));
            if !is_loopback {
                return Err(EmbedderError::InvalidBaseUrl(
                    "http base URL is allowed only for loopback hosts".to_string(),
                ));
            }
        }
        let cleaned_key = api_key.and_then(|raw| {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        let http = Client::builder()
            .timeout(EMBED_TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|err| EmbedderError::ClientBuild(redact_warning(&err.to_string(), None)))?;
        Ok(Self {
            http,
            base_url: normalized_url,
            api_key: cleaned_key,
        })
    }

    /// Creates an embedder from `GEMINI_API_KEY` and optional `KRAKOZHIA_GEMINI_BASE_URL`.
    pub fn from_env() -> Result<Self, EmbedderError> {
        let base_url_env = std::env::var("KRAKOZHIA_GEMINI_BASE_URL").ok();
        let base_url = base_url_env
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_GEMINI_BASE_URL);
        let api_key = std::env::var("GEMINI_API_KEY").ok();
        Self::new(base_url, api_key)
    }

    /// Returns true when an API key is configured.
    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    /// Embeds a search query, returning a lexical fallback warning on failure or missing key.
    pub async fn embed_query(&self, query: &str) -> QueryEmbedOutcome {
        let Some(api_key) = self.api_key.as_deref() else {
            return QueryEmbedOutcome::Fallback {
                warning: MISSING_KEY_WARNING.to_string(),
            };
        };
        let prompt = format_query_prompt(query);
        match self.embed_text(api_key, &prompt).await {
            Ok(vector) => QueryEmbedOutcome::Vector(vector),
            Err(warning) => QueryEmbedOutcome::Fallback { warning },
        }
    }

    /// Embeds chunks individually with bounded concurrency while preserving input order.
    pub async fn embed_chunks(&self, doc_title: &str, chunks: &[MarkdownChunk]) -> ChunkEmbedBatch {
        if chunks.is_empty() {
            return ChunkEmbedBatch {
                vectors: Vec::new(),
                embedded_count: 0,
                warning: None,
            };
        }
        let Some(api_key) = self.api_key.as_deref() else {
            return ChunkEmbedBatch {
                vectors: vec![None; chunks.len()],
                embedded_count: 0,
                warning: Some(MISSING_KEY_WARNING.to_string()),
            };
        };

        let prompts: Vec<ChunkPrompt> = chunks
            .iter()
            .enumerate()
            .map(|(idx, chunk)| ChunkPrompt {
                idx,
                text: format_document_prompt(doc_title, &chunk.heading, &chunk.content),
            })
            .collect();
        let results: Vec<IndexedEmbedResult> = stream::iter(prompts)
            .map(|prompt| async move {
                let outcome = self.embed_text(api_key, &prompt.text).await;
                IndexedEmbedResult {
                    idx: prompt.idx,
                    outcome,
                }
            })
            .buffer_unordered(EMBED_MAX_CONCURRENCY)
            .collect()
            .await;

        let mut vectors = vec![None; chunks.len()];
        let mut embedded_count = 0usize;
        let mut failed_count = 0usize;
        let mut first_error: Option<FirstEmbedError> = None;

        for result in results {
            match result.outcome {
                Ok(vec) => {
                    vectors[result.idx] = Some(vec);
                    embedded_count += 1;
                }
                Err(message) => {
                    failed_count += 1;
                    let replace = first_error
                        .as_ref()
                        .is_none_or(|existing| result.idx < existing.idx);
                    if replace {
                        first_error = Some(FirstEmbedError {
                            idx: result.idx,
                            message,
                        });
                    }
                }
            }
        }

        let warning = first_error.map(|err| {
            let summary = format!(
                "{failed_count}/{} chunks failed to embed: {}",
                chunks.len(),
                err.message
            );
            redact_warning(&summary, Some(api_key))
        });

        ChunkEmbedBatch {
            vectors,
            embedded_count,
            warning,
        }
    }

    async fn embed_text(&self, api_key: &str, text: &str) -> Result<Vec<f32>, String> {
        let url = format!(
            "{}/v1beta/models/{KB_EMBEDDING_MODEL}:embedContent",
            self.base_url
        );
        let model = format!("models/{KB_EMBEDDING_MODEL}");
        let body = EmbedContentRequest {
            model: &model,
            content: EmbedContent {
                parts: [EmbedPart { text }],
            },
            output_dimensionality: KB_EMBEDDING_DIMENSIONS,
        };

        let resp = self
            .http
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&body)
            .send()
            .await
            .map_err(|err| redact_warning(&err.to_string(), Some(api_key)))?;

        let status = resp.status();
        let bytes = read_bounded_body(resp, api_key).await?;
        if !status.is_success() {
            return Err(format_http_error(status, &bytes, api_key));
        }

        let parsed: EmbedContentResponse = serde_json::from_slice(&bytes).map_err(|err| {
            redact_warning(&format!("invalid embedding JSON: {err}"), Some(api_key))
        })?;
        validate_embedding_values(parsed.embedding.values)
    }
}

/// Formats document text for Gemini Embedding 2 retrieval indexing.
pub fn format_document_prompt(doc_title: &str, heading: &str, content: &str) -> String {
    let heading = heading.trim();
    let doc_title = doc_title.trim();
    match (doc_title.is_empty(), heading.is_empty()) {
        (false, false) if !heading.eq_ignore_ascii_case(doc_title) => {
            format!("title: {doc_title} - {heading} | text: {content}")
        }
        (false, _) => format!("title: {doc_title} | text: {content}"),
        (true, false) => format!("title: {heading} | text: {content}"),
        (true, true) => format!("title: none | text: {content}"),
    }
}

/// Formats a search query for Gemini Embedding 2 retrieval search.
pub fn format_query_prompt(query: &str) -> String {
    format!("task: search result | query: {}", query.trim())
}

async fn read_bounded_body(mut resp: Response, api_key: &str) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length()
        && len > MAX_EMBED_RESPONSE_BYTES as u64
    {
        return Err(format!(
            "embedding response exceeds {MAX_EMBED_RESPONSE_BYTES} bytes"
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| redact_warning(&err.to_string(), Some(api_key)))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_EMBED_RESPONSE_BYTES {
            return Err(format!(
                "embedding response exceeds {MAX_EMBED_RESPONSE_BYTES} bytes"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn format_http_error(status: StatusCode, body: &[u8], api_key: &str) -> String {
    let detail = serde_json::from_slice::<ApiErrorEnvelope>(body)
        .ok()
        .map(|env| env.error.message.trim().to_string())
        .filter(|msg| !msg.is_empty())
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(body).trim().to_string();
            if text.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("request failed")
                    .to_string()
            } else {
                text
            }
        });
    let raw = format!("embedding HTTP {}: {detail}", status.as_u16());
    redact_warning(&raw, Some(api_key))
}

fn redact_warning(raw: &str, api_key: Option<&str>) -> String {
    let scrubbed = match api_key.filter(|key| !key.is_empty()) {
        Some(key) => raw.replace(key, "[REDACTED]"),
        None => raw.to_string(),
    };
    redact_error(&scrubbed, MAX_WARNING_CHARS)
}

fn validate_embedding_values(values: Vec<f32>) -> Result<Vec<f32>, String> {
    if values.len() != KB_EMBEDDING_DIMENSIONS {
        return Err(format!(
            "unexpected embedding dimension: got {}, expected {KB_EMBEDDING_DIMENSIONS}",
            values.len()
        ));
    }
    if values.iter().any(|v| !v.is_finite()) {
        return Err("embedding vector contains non-finite value".to_string());
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Mutex;

    use super::*;

    fn test_api_key() -> String {
        concat!("AIzaSy", "TestKey", "0123456789abcdef").to_string()
    }

    fn valid_embedding_json() -> String {
        let values = vec![0.25_f32; KB_EMBEDDING_DIMENSIONS];
        json!({ "embedding": { "values": values } }).to_string()
    }

    struct CapturedRequest {
        request_line: String,
        api_key_header: Option<String>,
        body: Value,
    }

    async fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.expect("read request");
            assert!(n > 0, "unexpected EOF before headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = header_text.split("\r\n");
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut content_length = 0usize;
        let mut api_key_header = None;
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().expect("content-length");
                } else if name.eq_ignore_ascii_case("x-goog-api-key") {
                    api_key_header = Some(value.trim().to_string());
                }
            }
        }
        while buf.len() < header_end + content_length {
            let n = stream.read(&mut tmp).await.expect("read request body");
            assert!(n > 0, "unexpected EOF before body");
            buf.extend_from_slice(&tmp[..n]);
        }
        let body: Value =
            serde_json::from_slice(&buf[header_end..header_end + content_length]).expect("json");
        CapturedRequest {
            request_line,
            api_key_header,
            body,
        }
    }

    async fn write_http_response(stream: &mut TcpStream, status: &str, body: &str) {
        let raw = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(raw.as_bytes()).await.expect("write resp");
        let _ = stream.shutdown().await;
    }

    #[test]
    fn prompt_formatters_follow_gemini_embedding_2_convention() {
        assert_eq!(
            format_document_prompt("Doc Title", " Section ", "chunk body"),
            "title: Doc Title - Section | text: chunk body"
        );
        assert_eq!(
            format_document_prompt("Doc Title", "doc title", "chunk body"),
            "title: Doc Title | text: chunk body"
        );
        assert_eq!(
            format_document_prompt(" Doc Title ", "   ", "chunk body"),
            "title: Doc Title | text: chunk body"
        );
        assert_eq!(
            format_document_prompt("   ", "Section", "chunk body"),
            "title: Section | text: chunk body"
        );
        assert_eq!(
            format_document_prompt("   ", "", "chunk body"),
            "title: none | text: chunk body"
        );
        assert_eq!(
            format_query_prompt("  rotate credentials  "),
            "task: search result | query: rotate credentials"
        );
    }

    #[test]
    fn new_rejects_invalid_base_urls() {
        let invalid = [
            "ftp://example.com",
            "http://example.com",
            "https://user:pass@example.com",
            "https://example.com/v1beta",
            "https://example.com?key=abc",
            "https://example.com#frag",
        ];
        for url in invalid {
            assert!(
                matches!(
                    GeminiEmbedder::new(url, None),
                    Err(EmbedderError::InvalidBaseUrl(_))
                ),
                "expected InvalidBaseUrl for {url}"
            );
        }

        let valid = [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
            "https://generativelanguage.googleapis.com",
        ];
        for url in valid {
            assert!(
                GeminiEmbedder::new(url, None).is_ok(),
                "expected Ok for {url}"
            );
        }
    }

    #[test]
    fn validate_embedding_values_rejects_wrong_dim_and_non_finite() {
        let ok = vec![0.1_f32; KB_EMBEDDING_DIMENSIONS];
        assert!(validate_embedding_values(ok).is_ok());

        let short = vec![0.1_f32; KB_EMBEDDING_DIMENSIONS - 1];
        assert!(validate_embedding_values(short).is_err());

        let mut with_nan = vec![0.1_f32; KB_EMBEDDING_DIMENSIONS];
        with_nan[10] = f32::NAN;
        assert!(validate_embedding_values(with_nan).is_err());

        let mut with_inf = vec![0.1_f32; KB_EMBEDDING_DIMENSIONS];
        with_inf[5] = f32::INFINITY;
        assert!(validate_embedding_values(with_inf).is_err());
    }

    #[test]
    fn debug_output_never_contains_api_key() {
        let secret = test_api_key();
        let embedder =
            GeminiEmbedder::new("http://127.0.0.1:9999", Some(secret.clone())).expect("embedder");
        let rendered = format!("{embedder:?}");
        assert!(!rendered.contains(&secret));
        assert!(rendered.contains("api_key_configured: true"));
    }

    #[tokio::test]
    async fn embed_query_sends_exact_rest_request_without_legacy_fields() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let secret = test_api_key();
        let captured = Arc::new(Mutex::new(None));
        let captured_clone = Arc::clone(&captured);

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let req = read_http_request(&mut stream).await;
            *captured_clone.lock().await = Some(req);
            write_http_response(&mut stream, "200 OK", &valid_embedding_json()).await;
        });

        let embedder =
            GeminiEmbedder::new(&format!("http://{addr}"), Some(secret.clone())).expect("embedder");
        let outcome = embedder.embed_query("pgvector indexing").await;
        server.await.expect("server");

        match outcome {
            QueryEmbedOutcome::Vector(vec) => assert_eq!(vec.len(), KB_EMBEDDING_DIMENSIONS),
            QueryEmbedOutcome::Fallback { warning } => panic!("unexpected fallback: {warning}"),
        }

        let req = captured.lock().await.take().expect("captured request");
        assert_eq!(
            req.request_line,
            "POST /v1beta/models/gemini-embedding-2:embedContent HTTP/1.1"
        );
        assert_eq!(req.api_key_header.as_deref(), Some(secret.as_str()));
        assert_eq!(req.body["model"], "models/gemini-embedding-2");
        assert_eq!(
            req.body["content"]["parts"][0]["text"],
            "task: search result | query: pgvector indexing"
        );
        assert_eq!(req.body["outputDimensionality"], KB_EMBEDDING_DIMENSIONS);
        assert!(req.body.get("taskType").is_none());
        assert!(req.body.get("title").is_none());
        assert!(req.body.get("embedContentConfig").is_none());
    }

    #[tokio::test]
    async fn embed_chunks_limits_concurrency_to_eight_and_preserves_order() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let current = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let current_clone = Arc::clone(&current);
        let peak_clone = Arc::clone(&peak);

        let server = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..16 {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let cur = Arc::clone(&current_clone);
                let pk = Arc::clone(&peak_clone);
                tasks.push(tokio::spawn(async move {
                    let req = read_http_request(&mut stream).await;
                    let active = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    pk.fetch_max(active, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let text = req.body["content"]["parts"][0]["text"]
                        .as_str()
                        .unwrap_or_default();
                    let marker: f32 = text
                        .rsplit("chunk-")
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(-1.0);
                    let values = vec![marker; KB_EMBEDDING_DIMENSIONS];
                    let body = json!({ "embedding": { "values": values } }).to_string();
                    cur.fetch_sub(1, Ordering::SeqCst);
                    write_http_response(&mut stream, "200 OK", &body).await;
                }));
            }
            for task in tasks {
                task.await.expect("handler");
            }
        });

        let chunks: Vec<MarkdownChunk> = (0..16)
            .map(|i| MarkdownChunk {
                chunk_index: i,
                heading: "Load".to_string(),
                content: format!("chunk-{i}"),
            })
            .collect();
        let embedder =
            GeminiEmbedder::new(&format!("http://{addr}"), Some(test_api_key())).expect("embedder");
        let batch = embedder.embed_chunks("Doc", &chunks).await;
        server.await.expect("server");

        assert_eq!(batch.embedded_count, 16);
        assert!(batch.warning.is_none());
        assert!(
            peak.load(Ordering::SeqCst) <= EMBED_MAX_CONCURRENCY,
            "peak concurrency exceeded limit: {}",
            peak.load(Ordering::SeqCst)
        );
        for (i, vec) in batch.vectors.iter().enumerate() {
            let v = vec.as_ref().expect("vector present");
            assert_eq!(v[0], f32::from(u8::try_from(i).expect("small index")));
        }
    }

    #[tokio::test]
    async fn embed_query_rejects_wrong_dimension_and_overflow_float() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.expect("accept 1");
            let _ = read_http_request(&mut s1).await;
            write_http_response(&mut s1, "200 OK", r#"{"embedding":{"values":[0.1,0.2]}}"#).await;

            let (mut s2, _) = listener.accept().await.expect("accept 2");
            let _ = read_http_request(&mut s2).await;
            let overflow_vals = vec!["1e39"; KB_EMBEDDING_DIMENSIONS].join(",");
            let body = format!(r#"{{"embedding":{{"values":[{overflow_vals}]}}}}"#);
            write_http_response(&mut s2, "200 OK", &body).await;
        });

        let embedder =
            GeminiEmbedder::new(&format!("http://{addr}"), Some(test_api_key())).expect("embedder");
        let dim_err = embedder.embed_query("dim").await;
        assert!(matches!(dim_err, QueryEmbedOutcome::Fallback { .. }));

        let inf_err = embedder.embed_query("inf").await;
        assert!(matches!(inf_err, QueryEmbedOutcome::Fallback { .. }));
        server.await.expect("server");
    }

    #[tokio::test]
    async fn embed_chunks_handles_partial_http_500_and_redacts_api_key() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let secret = test_api_key();
        let secret_clone = secret.clone();

        let server = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let sec = secret_clone.clone();
                tasks.push(tokio::spawn(async move {
                    let req = read_http_request(&mut stream).await;
                    let text = req.body["content"]["parts"][0]["text"]
                        .as_str()
                        .unwrap_or_default();
                    if text.contains("fail-me") {
                        let body = format!(r#"{{"error":{{"message":"boom {sec}"}}}}"#);
                        write_http_response(&mut stream, "500 Internal Server Error", &body).await;
                    } else {
                        write_http_response(&mut stream, "200 OK", &valid_embedding_json()).await;
                    }
                }));
            }
            for task in tasks {
                task.await.expect("handler");
            }
        });

        let chunks = vec![
            MarkdownChunk {
                chunk_index: 0,
                heading: "Ok".to_string(),
                content: "pass-me".to_string(),
            },
            MarkdownChunk {
                chunk_index: 1,
                heading: "Bad".to_string(),
                content: "fail-me".to_string(),
            },
        ];
        let embedder =
            GeminiEmbedder::new(&format!("http://{addr}"), Some(secret.clone())).expect("embedder");
        let batch = embedder.embed_chunks("Doc", &chunks).await;
        server.await.expect("server");

        assert_eq!(batch.embedded_count, 1);
        assert!(batch.vectors[0].is_some());
        assert!(batch.vectors[1].is_none());
        let warning = batch.warning.expect("warning present");
        assert!(!warning.contains(&secret), "warning leaked key: {warning}");
        assert!(warning.contains("1/2"));
    }

    #[tokio::test]
    async fn missing_api_key_falls_back_without_http_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_clone = Arc::clone(&accepted);

        let guard = tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .inspect(|res| {
                    if res.is_ok() {
                        accepted_clone.fetch_add(1, Ordering::SeqCst);
                    }
                });
        });

        let embedder = GeminiEmbedder::new(&format!("http://{addr}"), None).expect("embedder");
        assert!(!embedder.is_configured());
        let query_res = embedder.embed_query("anything").await;
        assert!(matches!(query_res, QueryEmbedOutcome::Fallback { .. }));

        let chunks = vec![MarkdownChunk {
            chunk_index: 0,
            heading: "H".to_string(),
            content: "body".to_string(),
        }];
        let batch = embedder.embed_chunks("Doc", &chunks).await;
        guard.await.expect("guard");

        assert_eq!(accepted.load(Ordering::SeqCst), 0);
        assert_eq!(batch.embedded_count, 0);
        assert_eq!(batch.vectors, vec![None]);
        assert!(batch.warning.is_some());
    }
}
