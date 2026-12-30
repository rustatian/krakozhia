//! Shared LSP multiplexer, static diagnostic runner, and MCP server for Krakozhia.

mod ast_search;
pub mod config;
mod diagnostics;
mod error;
pub mod http;
mod lsp_client;
mod mcp;
pub mod metrics;
mod process;
pub mod workspace;
