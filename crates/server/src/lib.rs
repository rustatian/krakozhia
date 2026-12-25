//! Knowledge base HTTP/MCP server and Temporal `ReviewWorkflow` host.

pub mod config;
pub mod http;
pub mod kb;
pub mod mcp;
pub mod metrics;
pub mod workflows;

pub(crate) use kb::store::parse_enum;
pub use kb::store::{Store, StoreError, api_err, scan_labeled_secrets};
