pub mod client;
pub mod error;
pub mod url;

pub use client::{
    ConnectionConfig, ConnectionState, GrpcClient, JobWatchSnapshot, JobWatchSubscription, RpcCall,
    SearchKind, SearchQuery, SearchResult, SearchResultItem, ServerMeta, StoreSummary, StreamEvent,
};
pub use error::ApiError;
pub use url::{NormalizedTarget, normalize_grpc_url};
