//! Shared DTOs and route constants for the `krakozhia-lsp` service.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{ApiError, validate_review_id};
use crate::is_zero_i32;

/// Internal HTTP path on `krakozhia-lsp` for preparing or refreshing a workspace.
pub const LSP_PREPARE_WORKSPACE_PATH: &str = "/internal/workspaces/prepare";
/// Internal HTTP route pattern on `krakozhia-lsp` for deleting a workspace.
pub const LSP_WORKSPACE_DELETE_ROUTE: &str = "/internal/workspaces/{review_id}";
/// Streamable HTTP MCP route pattern on `krakozhia-lsp`.
pub const LSP_MCP_ROUTE: &str = "/mcp/{workspace_id}";
/// MCP server key written to `<job_dir>/.agents/mcp_config.json`.
pub const LSP_MCP_SERVER_NAME: &str = "krakozhia_lsp";
/// Read-only MCP tool names exposed by `krakozhia-lsp`.
pub const LSP_MCP_TOOL_NAMES: [&str; 9] = [
    "lsp_hover",
    "lsp_definition",
    "lsp_references",
    "lsp_implementations",
    "lsp_incoming_calls",
    "lsp_document_symbols",
    "lsp_expand_macro",
    "lsp_read_dependency_file",
    "ast_search",
];

/// Validates an HTTP or HTTPS `krakozhia-lsp` base URL and strips trailing slashes.
pub fn normalize_lsp_base_url(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(ApiError::invalid_argument(
            "LSP base URL must use http:// or https:// with a valid host",
        ));
    }
    let after_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .ok_or_else(|| {
            ApiError::invalid_argument("LSP base URL must use http:// or https:// scheme")
        })?;
    if after_scheme.starts_with('/') {
        return Err(ApiError::invalid_argument(
            "LSP base URL must include a valid host",
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|err| ApiError::invalid_argument(format!("invalid LSP base URL: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::invalid_argument(
            "LSP base URL must use http:// or https:// scheme",
        ));
    }
    if !parsed.has_host() {
        return Err(ApiError::invalid_argument(
            "LSP base URL must include a valid host",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ApiError::invalid_argument(
            "LSP base URL must not include userinfo",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ApiError::invalid_argument(
            "LSP base URL must not include query or fragment",
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Builds the Streamable HTTP MCP endpoint URL for one prepared workspace.
pub fn lsp_mcp_url(base_url: &str, workspace_id: &str) -> Result<String, ApiError> {
    let base = normalize_lsp_base_url(base_url)?;
    validate_review_id(workspace_id)?;
    Ok(format!("{base}/mcp/{workspace_id}"))
}

/// Builds the internal DELETE workspace URL for one review identifier.
pub fn lsp_delete_url(base_url: &str, review_id: &str) -> Result<String, ApiError> {
    let base = normalize_lsp_base_url(base_url)?;
    validate_review_id(review_id)?;
    Ok(format!("{base}/internal/workspaces/{review_id}"))
}

/// Severity level for a deterministic compiler or linter diagnostic.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum StaticDiagnosticSeverity {
    /// Compiler or linter error.
    Error,
    /// Compiler or linter warning.
    #[default]
    Warning,
    /// Informational diagnostic.
    Info,
}

impl_str_enum!(StaticDiagnosticSeverity, "static diagnostic severity", {
    Error => "error",
    Warning => "warning",
    Info => "info",
});

/// Single normalized compiler or linter diagnostic.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticDiagnostic {
    pub tool: String,
    pub severity: StaticDiagnosticSeverity,
    pub path: String,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub line: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub column: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    pub message: String,
}

/// Runtime state of one LSP server inside a workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LspServerState {
    /// Server initialized and completed initial indexing.
    Ready,
    /// Server started and is still indexing.
    #[default]
    Warming,
    /// Server binary or project configuration is unavailable.
    Unavailable,
    /// Server failed to start or crashed.
    Failed,
}

impl_str_enum!(LspServerState, "lsp server state", {
    Ready => "ready",
    Warming => "warming",
    Unavailable => "unavailable",
    Failed => "failed",
});

/// Status descriptor for one LSP server associated with a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerStatus {
    pub language: String,
    pub server: String,
    pub state: LspServerState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub root_rel_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// Request payload posted to `LSP_PREPARE_WORKSPACE_PATH`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspWorkspacePrepareRequest {
    pub review_id: String,
    pub revision: i32,
    pub snapshot_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

/// Response returned after syncing a workspace, running diagnostics, and warming LSPs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspWorkspacePrepareResponse {
    pub workspace_id: String,
    pub revision: i32,
    #[serde(default)]
    pub active_lsps: Vec<LspServerStatus>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub diagnostics: Vec<StaticDiagnostic>,
    #[serde(default)]
    pub total_diagnostics: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diagnostics_truncated: bool,
}

/// Response returned after deleting a workspace directory and stopping its LSP servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspWorkspaceDeleteResponse {
    pub workspace_id: String,
    pub removed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_enums_round_trip_and_reject_invalid_values() {
        let severities = [
            (StaticDiagnosticSeverity::Error, "error"),
            (StaticDiagnosticSeverity::Warning, "warning"),
            (StaticDiagnosticSeverity::Info, "info"),
        ];
        for (value, label) in severities {
            assert_eq!(value.as_str(), label);
            assert_eq!(value.to_string(), label);
            assert_eq!(label.parse::<StaticDiagnosticSeverity>().unwrap(), value);
        }
        assert!("fatal".parse::<StaticDiagnosticSeverity>().is_err());

        let states = [
            (LspServerState::Ready, "ready"),
            (LspServerState::Warming, "warming"),
            (LspServerState::Unavailable, "unavailable"),
            (LspServerState::Failed, "failed"),
        ];
        for (value, label) in states {
            assert_eq!(value.as_str(), label);
            assert_eq!(value.to_string(), label);
            assert_eq!(label.parse::<LspServerState>().unwrap(), value);
        }
        assert!("stopped".parse::<LspServerState>().is_err());
    }

    #[test]
    fn lsp_dtos_omit_defaults_and_round_trip() {
        let minimal_diag = StaticDiagnostic {
            tool: "oxlint".to_string(),
            severity: StaticDiagnosticSeverity::Warning,
            path: "src/app.ts".to_string(),
            message: "unused line and code text".to_string(),
            ..Default::default()
        };
        let encoded_diag = serde_json::to_value(&minimal_diag).unwrap();
        let diag_obj = encoded_diag.as_object().unwrap();
        for omitted in ["line", "column", "code"] {
            assert!(diag_obj.get(omitted).is_none(), "{encoded_diag}");
        }
        let decoded_diag: StaticDiagnostic = serde_json::from_value(encoded_diag).unwrap();
        assert_eq!(decoded_diag, minimal_diag);

        let minimal_status = LspServerStatus {
            language: "rust".to_string(),
            server: "rust-analyzer".to_string(),
            state: LspServerState::Ready,
            ..Default::default()
        };
        let encoded_status = serde_json::to_value(&minimal_status).unwrap();
        let status_obj = encoded_status.as_object().unwrap();
        for omitted in ["root_rel_path", "detail"] {
            assert!(status_obj.get(omitted).is_none(), "{encoded_status}");
        }
        let decoded_status: LspServerStatus = serde_json::from_value(encoded_status).unwrap();
        assert_eq!(decoded_status, minimal_status);

        let req = LspWorkspacePrepareRequest {
            review_id: "rev_123".to_string(),
            revision: 1,
            snapshot_key: "reviews/rev_123/rev-1-abc.tar.zst".to_string(),
            ..Default::default()
        };
        let encoded_req = serde_json::to_value(&req).unwrap();
        let req_obj = encoded_req.as_object().unwrap();
        assert!(req_obj.get("changed_files").is_none());
        assert!(req_obj.get("languages").is_none());
        let decoded_req: LspWorkspacePrepareRequest = serde_json::from_value(encoded_req).unwrap();
        assert_eq!(decoded_req, req);

        let minimal_resp: LspWorkspacePrepareResponse = serde_json::from_value(serde_json::json!({
            "workspace_id": "rev_123",
            "revision": 1,
        }))
        .unwrap();
        assert!(minimal_resp.active_lsps.is_empty());
        assert!(minimal_resp.warnings.is_empty());
        assert!(minimal_resp.diagnostics.is_empty());
        assert_eq!(minimal_resp.total_diagnostics, 0);
        assert!(!minimal_resp.diagnostics_truncated);

        let resp = LspWorkspacePrepareResponse {
            workspace_id: "rev_123".to_string(),
            revision: 2,
            active_lsps: vec![LspServerStatus {
                language: "go".to_string(),
                server: "gopls".to_string(),
                state: LspServerState::Ready,
                root_rel_path: "services/api".to_string(),
                detail: "indexed".to_string(),
            }],
            warnings: vec!["clang-tidy not installed".to_string()],
            diagnostics: vec![StaticDiagnostic {
                tool: "cargo-clippy".to_string(),
                severity: StaticDiagnosticSeverity::Error,
                path: "src/lib.rs".to_string(),
                line: 12,
                column: 5,
                code: "E0308".to_string(),
                message: "mismatched types".to_string(),
            }],
            total_diagnostics: 1,
            diagnostics_truncated: false,
        };
        let encoded_resp = serde_json::to_value(&resp).unwrap();
        assert!(
            encoded_resp
                .as_object()
                .unwrap()
                .get("diagnostics_truncated")
                .is_none()
        );
        let decoded_resp: LspWorkspacePrepareResponse =
            serde_json::from_value(encoded_resp).unwrap();
        assert_eq!(decoded_resp, resp);

        let delete_resp = LspWorkspaceDeleteResponse {
            workspace_id: "rev_123".to_string(),
            removed: true,
        };
        let encoded_del = serde_json::to_value(&delete_resp).unwrap();
        let decoded_del: LspWorkspaceDeleteResponse = serde_json::from_value(encoded_del).unwrap();
        assert_eq!(decoded_del, delete_resp);
    }

    #[test]
    fn lsp_url_helpers_validate_scheme_host_and_id() {
        let base_cases = [
            (
                "http_trim",
                " http://krakozhia-lsp:8090/// ",
                Ok("http://krakozhia-lsp:8090"),
            ),
            (
                "https_path",
                "https://lsp.example.com/prefix/",
                Ok("https://lsp.example.com/prefix"),
            ),
            ("empty", "", Err(())),
            ("ftp_scheme", "ftp://lsp.example.com", Err(())),
            ("missing_scheme", "krakozhia-lsp:8090", Err(())),
            ("empty_host", "http://", Err(())),
            ("empty_host_slash", "https:///mcp", Err(())),
            ("missing_host_port", "http://:8090", Err(())),
            ("userinfo", "http://user:token@krakozhia-lsp:8090", Err(())),
            ("userinfo_empty_host", "http://user:pass@", Err(())),
            ("bad_port", "http://krakozhia-lsp:badport", Err(())),
            ("overflow_port", "http://krakozhia-lsp:99999", Err(())),
            (
                "backslash",
                r"http://evil.example\@krakozhia-lsp:8090",
                Err(()),
            ),
            ("whitespace", "http://lsp host:8090", Err(())),
            ("control_char", "http://lsp\x00:8090", Err(())),
            ("query", "http://lsp:8090?a=1", Err(())),
            ("fragment", "http://lsp:8090#frag", Err(())),
        ];
        for (name, input, expected) in base_cases {
            let got = normalize_lsp_base_url(input);
            match expected {
                Ok(want) => assert_eq!(got.as_deref(), Ok(want), "case {name}"),
                Err(()) => assert!(got.is_err(), "case {name}: got {got:?}"),
            }
        }

        assert_eq!(
            lsp_mcp_url("http://krakozhia-lsp:8090/", "rev_123").unwrap(),
            "http://krakozhia-lsp:8090/mcp/rev_123"
        );
        assert_eq!(
            lsp_delete_url("http://krakozhia-lsp:8090/", "rev_123").unwrap(),
            "http://krakozhia-lsp:8090/internal/workspaces/rev_123"
        );
        assert!(lsp_mcp_url("http://krakozhia-lsp:8090", "../bad").is_err());
        assert!(lsp_delete_url("http://krakozhia-lsp:8090", "-bad").is_err());
        assert!(lsp_delete_url("ftp://krakozhia-lsp:8090", "rev_123").is_err());
    }
}
