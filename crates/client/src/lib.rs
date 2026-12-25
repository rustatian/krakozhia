//! Shared HTTP/JSON and SSE client for `krakozhia` CLI and `ktui`.

pub mod audits;
pub mod error;
pub mod http;
pub mod kb;
pub mod reviews;
pub mod skills;
pub mod sse;

pub use audits::SubmitFixPlanParams;
pub use error::ClientError;
pub use http::{KrakozhiaClient, healthcheck, resolve_healthcheck_url};
pub use reviews::{
    GetReviewParams, ListReviewsParams, cmp_review_summary_desc, finding_effective_node_key,
    finding_matches_node_filter, run_display_label, run_effective_node_key,
};
pub use skills::ListSkillsParams;
pub use sse::{
    DEFAULT_INITIAL_BACKOFF, MAX_RECONNECT_BACKOFF, ReviewStreamItem, STREAM_HEALTHY_RESET_AFTER,
    StreamEvent, StreamSubscription, WorkspaceRequest, WorkspaceStreamItem, next_backoff,
};
