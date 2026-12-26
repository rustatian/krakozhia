//! Typed JSONL stream parser for reviewer CLI `stream-json` output plus structured JSON extraction.

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::subprocess::RunnerError;

const MAX_RAW_FALLBACK_LINES: usize = 32;

/// Parsed result produced after consuming a reviewer stdout stream.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ParsedStreamResult {
    pub final_text: String,
    pub stream_error: String,
}

#[derive(Default)]
struct RawFallbackBuffer {
    saw_event: bool,
    lines: Vec<String>,
}

impl RawFallbackBuffer {
    fn push(&mut self, line: &str) {
        if !self.saw_event && self.lines.len() < MAX_RAW_FALLBACK_LINES {
            self.lines.push(line.to_string());
        }
    }

    fn mark_event(&mut self) {
        self.saw_event = true;
        self.lines.clear();
    }

    fn take_fallback(&mut self) -> Option<String> {
        (!self.saw_event && !self.lines.is_empty()).then(|| self.lines.join("\n"))
    }
}

/// Typed JSONL parser for reviewer `--output-format stream-json` stdout.
#[derive(Default)]
pub(super) struct ReviewerStreamParser {
    last_text: String,
    stream_error: String,
    fallback: RawFallbackBuffer,
}

#[derive(Deserialize)]
struct StreamResultObject {
    #[serde(default)]
    status: String,
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    error: Option<serde_json::Value>,
    #[serde(default)]
    message: Option<serde_json::Value>,
    #[serde(default)]
    response: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    structured_output: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ReviewerStreamEvent {
    #[serde(rename = "type", default)]
    event_type: String,
    #[serde(default)]
    event: String,
    #[serde(default)]
    step_type: String,
    #[serde(flatten)]
    common: StreamResultObject,
    #[serde(default)]
    result: Option<serde_json::Value>,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    name: String,
}

impl ReviewerStreamParser {
    /// Processes one UTF-8 line from stdout and emits optional stage updates.
    pub fn process_line(&mut self, raw_line: &str, on_progress: &mut dyn FnMut(&str)) {
        let line = raw_line.trim();
        if line.is_empty() {
            return;
        }
        self.fallback.push(line);
        if !line.starts_with('{') {
            return;
        }
        let Ok(ev) = serde_json::from_str::<ReviewerStreamEvent>(line) else {
            return;
        };
        let kind = first_non_empty(&[ev.event_type.trim(), ev.event.trim()]);
        if !kind.is_empty() {
            self.fallback.mark_event();
        }
        let parsed_res = parse_result_value(ev.result.as_ref());

        if !matches!(kind, "step_update" | "tool_use" | "tool_call") {
            let ev_err = extract_error_value(ev.common.error.as_ref());
            if !parsed_res.stream_error.is_empty()
                || ev.common.is_error
                || !ev_err.is_empty()
                || is_error_status(&ev.common.status)
                || kind == "error"
            {
                let msg = extract_error_value(ev.common.message.as_ref());
                self.stream_error = first_non_empty(&[
                    &parsed_res.stream_error,
                    &ev_err,
                    &msg,
                    &parsed_res.final_text,
                    ev.common.response.trim(),
                    ev.common.text.trim(),
                    ev.content.trim(),
                    "reviewer stream reported error",
                ])
                .to_string();
                self.last_text.clear();
                return;
            }
        }

        match kind {
            "init" | "session.started" => on_progress("Started review session"),
            "step_update" => {
                let tool = first_non_empty(&[ev.tool_name.trim(), ev.name.trim()]);
                let step_type = ev.step_type.trim();
                if !tool.is_empty() {
                    on_progress(&format!("Calling tool: {tool}"));
                } else if !step_type.is_empty() {
                    on_progress(&format!("Running step: {step_type}"));
                } else {
                    on_progress("Reasoning over code paths");
                }
            }
            "tool_use" | "tool_call" => {
                let tool = first_non_empty(&[ev.tool_name.trim(), ev.name.trim()]);
                if tool.is_empty() {
                    on_progress("Running tool");
                } else {
                    on_progress(&format!("Calling tool: {tool}"));
                }
            }
            "result" => on_progress("Formatting final response"),
            _ => {}
        }

        if let Some(so) = ev
            .common
            .structured_output
            .as_ref()
            .filter(|v| v.is_object())
        {
            self.last_text = so.to_string();
        } else if !parsed_res.final_text.is_empty() {
            self.last_text = parsed_res.final_text;
        } else {
            let fallback = first_non_empty(&[
                ev.common.response.trim(),
                ev.common.text.trim(),
                ev.content.trim(),
            ]);
            if !fallback.is_empty() {
                self.last_text = fallback.to_string();
            }
        }
        if kind == "result" && !self.last_text.is_empty() {
            self.stream_error.clear();
        }
    }

    /// Finalizes stream parsing and returns extracted text and stream error.
    pub fn finish(mut self) -> ParsedStreamResult {
        if self.last_text.is_empty()
            && self.stream_error.is_empty()
            && let Some(raw) = self.fallback.take_fallback()
        {
            self.last_text = raw;
        }
        ParsedStreamResult {
            final_text: self.last_text,
            stream_error: self.stream_error,
        }
    }
}

/// Decodes raw, markdown-fenced, or prose-wrapped structured JSON output.
pub(crate) fn decode_structured_json<T: DeserializeOwned>(raw: &str) -> Result<T, RunnerError> {
    let mut cleaned = raw.trim();
    if cleaned.is_empty() {
        return Err(RunnerError::Json(
            "reviewer returned empty output".to_string(),
        ));
    }
    if cleaned.starts_with("```") {
        if let Some(idx) = cleaned.find('\n') {
            cleaned = &cleaned[idx + 1..];
        }
        cleaned = cleaned.trim().strip_suffix("```").unwrap_or(cleaned).trim();
    }
    if let Ok(parsed) = serde_json::from_str::<T>(cleaned) {
        return Ok(parsed);
    }
    if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}'))
        && end > start
        && let Ok(parsed) = serde_json::from_str::<T>(&cleaned[start..=end])
    {
        return Ok(parsed);
    }
    Err(RunnerError::Json(
        "failed to parse structured JSON output".to_string(),
    ))
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .copied()
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn is_error_status(status: &str) -> bool {
    let clean = status.trim();
    clean.eq_ignore_ascii_case("error") || clean.eq_ignore_ascii_case("failed")
}

fn extract_error_value(raw: Option<&serde_json::Value>) -> String {
    let Some(val) = raw else {
        return String::new();
    };
    match val {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.trim().to_string(),
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return String::new();
            }
            let msg = map
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let err = map
                .get("error")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let chosen = first_non_empty(&[msg, err]);
            if chosen.is_empty() {
                val.to_string()
            } else {
                chosen.to_string()
            }
        }
        other => other.to_string(),
    }
}

fn parse_result_value(raw: Option<&serde_json::Value>) -> ParsedStreamResult {
    let Some(val) = raw else {
        return ParsedStreamResult::default();
    };
    match val {
        serde_json::Value::String(s) => ParsedStreamResult {
            final_text: s.trim().to_string(),
            ..ParsedStreamResult::default()
        },
        serde_json::Value::Object(_) => {
            let Ok(obj) = StreamResultObject::deserialize(val) else {
                return ParsedStreamResult::default();
            };
            let obj_err = extract_error_value(obj.error.as_ref());
            if obj.is_error || is_error_status(&obj.status) || !obj_err.is_empty() {
                let status = first_non_empty(&[obj.status.trim(), "error"]);
                let fallback = format!("reviewer reported {}", status.to_ascii_lowercase());
                let msg = extract_error_value(obj.message.as_ref());
                let stream_error = first_non_empty(&[
                    &obj_err,
                    &msg,
                    obj.response.trim(),
                    obj.text.trim(),
                    &fallback,
                ])
                .to_string();
                return ParsedStreamResult {
                    final_text: String::new(),
                    stream_error,
                };
            }
            if let Some(so) = obj.structured_output.as_ref().filter(|v| v.is_object()) {
                return ParsedStreamResult {
                    final_text: so.to_string(),
                    stream_error: String::new(),
                };
            }
            let final_text = first_non_empty(&[obj.response.trim(), obj.text.trim()]).to_string();
            ParsedStreamResult {
                final_text,
                stream_error: String::new(),
            }
        }
        _ => ParsedStreamResult::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_parser_extracts_structured_output_and_errors() {
        let mut parser = ReviewerStreamParser::default();
        let mut stages = Vec::new();
        parser.process_line(r#"{"type":"init"}"#, &mut |st| stages.push(st.to_string()));
        parser.process_line(
            r#"{"type":"result","result":{"structured_output":{"summary_md":"ok","findings":[]}}}"#,
            &mut |st| stages.push(st.to_string()),
        );
        let out = parser.finish();
        assert!(out.final_text.contains(r#""summary_md":"ok""#));
        assert!(out.stream_error.is_empty());
        assert_eq!(stages.len(), 2);

        let mut err_parser = ReviewerStreamParser::default();
        err_parser.process_line(
            r#"{"type":"error","error":{"message":"boom"}}"#,
            &mut |_| {},
        );
        let err_out = err_parser.finish();
        assert_eq!(err_out.stream_error, "boom");
        assert!(err_out.final_text.is_empty());
    }
}
