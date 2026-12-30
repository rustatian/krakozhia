//! Normalized LSP response DTOs and bounded single-file-at-a-time JSON decoders.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::workspace::paths::{
    CanonicalRoots, MAX_SOURCE_FILE_BYTES, NormalizedPath, read_utf8_file_bounded,
    utf16_col_to_utf8,
};

const MAX_LINE_PREVIEW_BYTES: usize = 240;

/// Normalized hover response.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct HoverResult {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub content: String,
    pub truncated: bool,
}

/// Normalized source location with 1-based line and column coordinates.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocationEntry {
    pub path: String,
    pub in_workspace: bool,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Normalized list of locations returned by definition, references, or implementations.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocationsResult {
    pub locations: Vec<LocationEntry>,
    pub total: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub filtered_outside_allowlist: usize,
}

/// Normalized incoming call hierarchy item.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct IncomingCallEntry {
    pub caller_name: String,
    pub kind: String,
    pub path: String,
    pub in_workspace: bool,
    pub line: u32,
    pub character: u32,
    pub call_sites: Vec<u32>,
}

/// Normalized response for `lsp_incoming_calls`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct IncomingCallsResult {
    pub target_name: String,
    pub callers: Vec<IncomingCallEntry>,
    pub truncated: bool,
}

/// Normalized document symbol entry.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SymbolEntry {
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

/// Normalized response for `lsp_document_symbols`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DocumentSymbolsResult {
    pub path: String,
    pub symbols: Vec<SymbolEntry>,
    pub truncated: bool,
}

/// Normalized response for `lsp_expand_macro`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct MacroExpansionResult {
    pub name: String,
    pub expansion: String,
    pub truncated: bool,
}

struct DecodedPosition {
    line: u32,
    character: u32,
}

struct PendingLocation<'a> {
    orig_idx: usize,
    norm: NormalizedPath,
    file_path: PathBuf,
    range: Option<&'a Value>,
}

struct PendingCall<'a> {
    orig_idx: usize,
    norm: NormalizedPath,
    file_path: PathBuf,
    from: &'a Value,
    range_start: Option<&'a Value>,
    call_sites: Vec<u32>,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

pub(super) fn extract_hover_text(contents: Option<&Value>) -> String {
    let Some(contents) = contents else {
        return String::new();
    };
    match contents {
        Value::String(s) => s.clone(),
        Value::Object(map) => map
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| extract_hover_text(Some(item)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

/// Normalizes LSP location responses while buffering at most one source file at a time.
pub(super) fn normalize_locations_value(
    value: &Value,
    roots: &CanonicalRoots,
    limit: usize,
) -> LocationsResult {
    let items: Vec<&Value> = match value {
        Value::Null => Vec::new(),
        Value::Array(arr) => arr.iter().collect(),
        single => vec![single],
    };

    let mut uri_cache: HashMap<&str, Option<NormalizedPath>> = HashMap::new();
    let mut pending = Vec::new();
    let mut filtered_outside_allowlist = 0usize;
    let mut total = 0usize;

    for item in items {
        let Some(uri_str) = item
            .get("targetUri")
            .or_else(|| item.get("uri"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let norm_opt = uri_cache
            .entry(uri_str)
            .or_insert_with(|| roots.normalize_lsp_uri(uri_str));
        let Some(norm) = norm_opt.clone() else {
            filtered_outside_allowlist += 1;
            continue;
        };
        total += 1;
        if pending.len() >= limit {
            continue;
        }
        let file_path = if norm.in_workspace {
            roots.repo_root.join(&norm.path)
        } else {
            PathBuf::from(&norm.path)
        };
        let range = item
            .get("targetSelectionRange")
            .or_else(|| item.get("targetRange"))
            .or_else(|| item.get("range"));
        pending.push(PendingLocation {
            orig_idx: pending.len(),
            norm,
            file_path,
            range,
        });
    }

    pending.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    let mut active_path: Option<PathBuf> = None;
    let mut active_text: Option<String> = None;
    let mut resolved = Vec::with_capacity(pending.len());

    for item in pending {
        if active_path.as_ref() != Some(&item.file_path) {
            active_text =
                read_utf8_file_bounded(&item.file_path, MAX_SOURCE_FILE_BYTES, false).ok();
            active_path = Some(item.file_path);
        }
        let text = active_text.as_deref();
        let start = decode_position_from_text(item.range.and_then(|r| r.get("start")), text);
        let end = decode_position_from_text(item.range.and_then(|r| r.get("end")), text);
        let preview = text.and_then(|t| line_preview(t, start.line));
        resolved.push((
            item.orig_idx,
            LocationEntry {
                path: item.norm.path,
                in_workspace: item.norm.in_workspace,
                line: start.line,
                character: start.character,
                end_line: end.line,
                end_character: end.character,
                preview,
            },
        ));
    }

    resolved.sort_by_key(|(idx, _)| *idx);
    let locations: Vec<LocationEntry> = resolved.into_iter().map(|(_, entry)| entry).collect();
    let truncated = total > locations.len();
    LocationsResult {
        locations,
        total,
        truncated,
        filtered_outside_allowlist,
    }
}

/// Normalizes `callHierarchy/incomingCalls` while buffering at most one source file at a time.
pub(super) fn normalize_incoming_calls(
    target_name: String,
    incoming: &Value,
    roots: &CanonicalRoots,
    limit: usize,
) -> IncomingCallsResult {
    let mut uri_cache: HashMap<&str, Option<NormalizedPath>> = HashMap::new();
    let mut pending = Vec::new();
    let mut truncated = false;

    if let Some(items) = incoming.as_array() {
        for call in items {
            let Some(from) = call.get("from") else {
                continue;
            };
            let Some(uri_str) = from.get("uri").and_then(Value::as_str) else {
                continue;
            };
            let norm_opt = uri_cache
                .entry(uri_str)
                .or_insert_with(|| roots.normalize_lsp_uri(uri_str));
            let Some(norm) = norm_opt.clone() else {
                continue;
            };
            if pending.len() >= limit {
                truncated = true;
                break;
            }
            let file_path = if norm.in_workspace {
                roots.repo_root.join(&norm.path)
            } else {
                PathBuf::from(&norm.path)
            };
            let range_start = from
                .pointer("/selectionRange/start")
                .or_else(|| from.pointer("/range/start"));
            let call_sites = call
                .get("fromRanges")
                .and_then(Value::as_array)
                .map(|ranges| {
                    ranges
                        .iter()
                        .filter_map(|r| r.pointer("/start/line").and_then(Value::as_u64))
                        .map(|l| (l as u32).saturating_add(1))
                        .collect()
                })
                .unwrap_or_default();
            pending.push(PendingCall {
                orig_idx: pending.len(),
                norm,
                file_path,
                from,
                range_start,
                call_sites,
            });
        }
    }

    pending.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    let mut active_path: Option<PathBuf> = None;
    let mut active_text: Option<String> = None;
    let mut resolved = Vec::with_capacity(pending.len());

    for item in pending {
        if active_path.as_ref() != Some(&item.file_path) {
            active_text =
                read_utf8_file_bounded(&item.file_path, MAX_SOURCE_FILE_BYTES, false).ok();
            active_path = Some(item.file_path);
        }
        let pos = decode_position_from_text(item.range_start, active_text.as_deref());
        let kind_num = item.from.get("kind").and_then(Value::as_u64).unwrap_or(0);
        resolved.push((
            item.orig_idx,
            IncomingCallEntry {
                caller_name: item
                    .from
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                kind: symbol_kind_name(kind_num).to_string(),
                path: item.norm.path,
                in_workspace: item.norm.in_workspace,
                line: pos.line,
                character: pos.character,
                call_sites: item.call_sites,
            },
        ));
    }

    resolved.sort_by_key(|(idx, _)| *idx);
    IncomingCallsResult {
        target_name,
        callers: resolved.into_iter().map(|(_, entry)| entry).collect(),
        truncated,
    }
}

pub(super) fn collect_symbols(
    items: &[Value],
    container: Option<&str>,
    file_lines: &[&str],
    limit: usize,
    out: &mut Vec<SymbolEntry>,
    truncated: &mut bool,
) {
    for item in items {
        if out.len() >= limit {
            *truncated = true;
            return;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind_num = item.get("kind").and_then(Value::as_u64).unwrap_or(0);
        let range = item
            .get("selectionRange")
            .or_else(|| item.get("range"))
            .or_else(|| item.pointer("/location/range"));
        let start = decode_position_from_lines(range.and_then(|r| r.get("start")), file_lines);
        let end = decode_position_from_lines(range.and_then(|r| r.get("end")), file_lines);
        let own_container = item
            .get("containerName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| container.map(ToOwned::to_owned));
        out.push(SymbolEntry {
            name: name.clone(),
            kind: symbol_kind_name(kind_num).to_string(),
            line: start.line,
            character: start.character,
            end_line: end.line,
            end_character: end.character,
            container: own_container,
        });
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            collect_symbols(children, Some(&name), file_lines, limit, out, truncated);
        }
    }
}

fn line_preview(text: &str, one_based_line: u32) -> Option<String> {
    if one_based_line < 1 {
        return None;
    }
    let trimmed = text.lines().nth((one_based_line - 1) as usize)?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(krakozhia_protocol::truncate_utf8(trimmed, MAX_LINE_PREVIEW_BYTES).to_string())
}

fn decode_position_from_text(pos: Option<&Value>, file_text: Option<&str>) -> DecodedPosition {
    let line_zero = pos
        .and_then(|p| p.get("line"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let utf16_col = pos
        .and_then(|p| p.get("character"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let character = file_text
        .and_then(|text| text.lines().nth(line_zero as usize))
        .map_or_else(
            || utf16_col.saturating_add(1),
            |line| utf16_col_to_utf8(line, utf16_col),
        );
    DecodedPosition {
        line: line_zero.saturating_add(1),
        character,
    }
}

fn decode_position_from_lines(pos: Option<&Value>, file_lines: &[&str]) -> DecodedPosition {
    let line_zero = pos
        .and_then(|p| p.get("line"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let utf16_col = pos
        .and_then(|p| p.get("character"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let character = file_lines.get(line_zero as usize).map_or_else(
        || utf16_col.saturating_add(1),
        |line| utf16_col_to_utf8(line, utf16_col),
    );
    DecodedPosition {
        line: line_zero.saturating_add(1),
        character,
    }
}

fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum_member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type_parameter",
        _ => "symbol",
    }
}
