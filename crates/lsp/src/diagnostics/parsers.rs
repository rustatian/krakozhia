//! Structured, zero-regex diagnostic parsers for compiler and linter outputs.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use krakozhia_artifacts::validate_relative_path;
use krakozhia_protocol::lsp::{StaticDiagnostic, StaticDiagnosticSeverity};
use serde::Deserialize;

use crate::workspace::paths::to_repo_relative_posix_with_canon;

struct ParsedLocation<'a> {
    path: &'a str,
    line: i32,
    column: i32,
}

struct SplitDiagnosticBody<'a> {
    code: &'a str,
    message: &'a str,
}

struct PathNormalizer<'a> {
    base_dir: &'a Path,
    repo_dir: &'a Path,
    canon_repo: Option<&'a Path>,
    cache: HashMap<String, Option<String>>,
}

impl<'a> PathNormalizer<'a> {
    fn new(base_dir: &'a Path, repo_dir: &'a Path, canon_repo: Option<&'a Path>) -> Self {
        Self {
            base_dir,
            repo_dir,
            canon_repo,
            cache: HashMap::new(),
        }
    }

    fn repo_only(repo_dir: &'a Path, canon_repo: Option<&'a Path>) -> Self {
        Self::new(repo_dir, repo_dir, canon_repo)
    }

    fn normalize(&mut self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(cached) = self.cache.get(trimmed) {
            return cached.clone();
        }
        let resolved = self.resolve_uncached(trimmed);
        self.cache.insert(trimmed.to_string(), resolved.clone());
        resolved
    }

    fn resolve_uncached(&self, trimmed: &str) -> Option<String> {
        let path = Path::new(trimmed);
        if path.is_absolute() {
            return to_repo_relative_posix_with_canon(self.repo_dir, self.canon_repo, path);
        }
        let normalized: Cow<'_, str> = if trimmed.contains('\\') {
            Cow::Owned(trimmed.replace('\\', "/"))
        } else {
            Cow::Borrowed(trimmed)
        };
        let mut rel = normalized.as_ref();
        while let Some(rest) = rel.strip_prefix("./") {
            rel = rest;
        }
        let clean = validate_relative_path(rel).ok()?;
        if self.base_dir == self.repo_dir {
            return Some(clean);
        }
        to_repo_relative_posix_with_canon(
            self.repo_dir,
            self.canon_repo,
            &self.base_dir.join(clean),
        )
    }
}

fn clean_msg(raw: &str) -> String {
    krakozhia_protocol::sanitize_inline(raw, Some(600))
}

/// Parses `cargo clippy --message-format=json` NDJSON output.
pub(crate) fn parse_cargo_clippy_json(
    stdout: &str,
    base_dir: &Path,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct CargoEvent {
        reason: String,
        #[serde(default)]
        message: Option<CargoMessage>,
    }
    #[derive(Deserialize)]
    struct CargoMessage {
        level: String,
        message: String,
        #[serde(default)]
        code: Option<CargoCode>,
        #[serde(default)]
        spans: Vec<CargoSpan>,
    }
    #[derive(Deserialize)]
    struct CargoCode {
        code: String,
    }
    #[derive(Deserialize)]
    struct CargoSpan {
        file_name: String,
        line_start: i32,
        column_start: i32,
        #[serde(default)]
        is_primary: bool,
    }

    let mut norm = PathNormalizer::new(base_dir, repo_dir, canon_repo);
    let mut out = Vec::new();
    for line in stdout.lines() {
        let Ok(event) = serde_json::from_str::<CargoEvent>(line) else {
            continue;
        };
        if event.reason != "compiler-message" {
            continue;
        }
        let Some(msg) = event.message else {
            continue;
        };
        let severity = match msg.level.as_str() {
            "error" | "error: internal compiler error" => StaticDiagnosticSeverity::Error,
            "warning" => StaticDiagnosticSeverity::Warning,
            _ => continue,
        };
        let span = msg
            .spans
            .iter()
            .find(|s| s.is_primary)
            .or_else(|| msg.spans.first());
        let Some(span) = span else {
            continue;
        };
        let Some(path) = norm.normalize(&span.file_name) else {
            continue;
        };
        out.push(StaticDiagnostic {
            tool: "cargo-clippy".to_string(),
            severity,
            path,
            line: span.line_start,
            column: span.column_start,
            code: msg.code.map_or_else(String::new, |c| c.code),
            message: clean_msg(&msg.message),
        });
    }
    out
}

/// Parses `golangci-lint run --output.json.path <file> --output.text.path= --show-stats=false` v2 JSON output.
pub(crate) fn parse_golangci_lint_json(
    stdout: &str,
    base_dir: &Path,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Result<Vec<StaticDiagnostic>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Report {
        #[serde(rename = "Issues", default)]
        issues: Option<Vec<Issue>>,
    }
    #[derive(Deserialize)]
    struct Issue {
        #[serde(rename = "FromLinter", default)]
        from_linter: String,
        #[serde(rename = "Text", default)]
        text: String,
        #[serde(rename = "Severity", default)]
        severity: String,
        #[serde(rename = "Pos")]
        pos: Pos,
    }
    #[derive(Deserialize)]
    struct Pos {
        #[serde(rename = "Filename", default)]
        filename: String,
        #[serde(rename = "Line", default)]
        line: i32,
        #[serde(rename = "Column", default)]
        column: i32,
    }

    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let report: Report = serde_json::from_str(trimmed)?;
    let mut norm = PathNormalizer::new(base_dir, repo_dir, canon_repo);
    Ok(report
        .issues
        .unwrap_or_default()
        .into_iter()
        .filter_map(|issue| {
            let path = norm.normalize(&issue.pos.filename)?;
            let severity = match issue.severity.as_str() {
                s if s.eq_ignore_ascii_case("error") => StaticDiagnosticSeverity::Error,
                s if s.eq_ignore_ascii_case("info") => StaticDiagnosticSeverity::Info,
                _ if issue.from_linter.eq_ignore_ascii_case("typecheck") => {
                    StaticDiagnosticSeverity::Error
                }
                _ => StaticDiagnosticSeverity::Warning,
            };
            Some(StaticDiagnostic {
                tool: "golangci-lint".to_string(),
                severity,
                path,
                line: issue.pos.line,
                column: issue.pos.column,
                code: issue.from_linter,
                message: clean_msg(&issue.text),
            })
        })
        .collect())
}

/// Parses `go vet -json` JSON output from stdout (Go 1.26+ writes JSON diagnostics to stdout).
pub(crate) fn parse_go_vet_json(
    stdout: &str,
    base_dir: &Path,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct VetIssue {
        posn: String,
        message: String,
    }

    let mut norm = PathNormalizer::new(base_dir, repo_dir, canon_repo);
    let mut out = Vec::new();
    let mut rest = stdout;
    while let Some(brace_idx) = rest.find('{') {
        let candidate = &rest[brace_idx..];
        let mut stream = serde_json::Deserializer::from_str(candidate)
            .into_iter::<BTreeMap<String, BTreeMap<String, Vec<VetIssue>>>>();
        match stream.next() {
            Some(Ok(item)) => {
                let consumed = stream.byte_offset().max(1);
                for analyzers in item.into_values() {
                    for (analyzer, issues) in analyzers {
                        for issue in issues {
                            let loc = split_path_line_col(&issue.posn);
                            let Some(path) = norm.normalize(loc.path) else {
                                continue;
                            };
                            out.push(StaticDiagnostic {
                                tool: "go-vet".to_string(),
                                severity: StaticDiagnosticSeverity::Warning,
                                path,
                                line: loc.line,
                                column: loc.column,
                                code: analyzer.clone(),
                                message: clean_msg(&issue.message),
                            });
                        }
                    }
                }
                rest = &candidate[consumed..];
            }
            _ => {
                rest = &candidate[1..];
            }
        }
    }
    out
}

/// Parses `tsc --noEmit --pretty false` diagnostics (`path(line,col): error TS1234: msg`).
pub(crate) fn parse_tsc_output(
    stdout: &str,
    base_dir: &Path,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    let mut norm = PathNormalizer::new(base_dir, repo_dir, canon_repo);
    let mut out = Vec::new();
    for line in stdout.lines() {
        let Some((head, rest)) = line.split_once("): ") else {
            continue;
        };
        let Some((raw_path, coords)) = head.rsplit_once('(') else {
            continue;
        };
        let Some((line_str, col_str)) = coords.split_once(',') else {
            continue;
        };
        let (Ok(line_no), Ok(col_no)) = (line_str.parse::<i32>(), col_str.parse::<i32>()) else {
            continue;
        };
        let (severity, after_level) = if let Some(s) = rest.strip_prefix("error ") {
            (StaticDiagnosticSeverity::Error, s)
        } else if let Some(s) = rest.strip_prefix("warning ") {
            (StaticDiagnosticSeverity::Warning, s)
        } else {
            continue;
        };
        let Some(path) = norm.normalize(raw_path) else {
            continue;
        };
        let (code, message) = after_level
            .split_once(": ")
            .map_or(("", after_level), |(c, m)| (c.trim(), m));
        out.push(StaticDiagnostic {
            tool: "tsc".to_string(),
            severity,
            path,
            line: line_no,
            column: col_no,
            code: code.to_string(),
            message: clean_msg(message),
        });
    }
    out
}

/// Parses `oxlint --format json` output.
pub(crate) fn parse_oxlint_json(
    stdout: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct Report {
        #[serde(default)]
        diagnostics: Vec<Diag>,
    }
    #[derive(Deserialize)]
    struct Diag {
        message: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        severity: String,
        #[serde(default)]
        filename: String,
        #[serde(default)]
        labels: Vec<Label>,
    }
    #[derive(Deserialize)]
    struct Label {
        span: Span,
    }
    #[derive(Deserialize)]
    struct Span {
        #[serde(default)]
        line: i32,
        #[serde(default)]
        column: i32,
    }

    let Ok(report) = serde_json::from_str::<Report>(stdout.trim()) else {
        return Vec::new();
    };
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    report
        .diagnostics
        .into_iter()
        .filter_map(|d| {
            let path = norm.normalize(&d.filename)?;
            let severity = match d.severity.as_str() {
                s if s.eq_ignore_ascii_case("error") => StaticDiagnosticSeverity::Error,
                s if s.eq_ignore_ascii_case("info") || s.eq_ignore_ascii_case("advice") => {
                    StaticDiagnosticSeverity::Info
                }
                _ => StaticDiagnosticSeverity::Warning,
            };
            let (line, column) = d
                .labels
                .first()
                .map_or((0, 0), |l| (l.span.line, l.span.column));
            Some(StaticDiagnostic {
                tool: "oxlint".to_string(),
                severity,
                path,
                line,
                column,
                code: d.code,
                message: clean_msg(&d.message),
            })
        })
        .collect()
}

/// Parses `clang-tidy` text lines (`path:line:col: error|warning: msg [check]`).
pub(crate) fn parse_clang_tidy_output(
    output: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    parse_colon_diagnostics(output, "clang-tidy", repo_dir, canon_repo, true)
}

/// Parses `swift format lint --strict` stderr lines (`path:line:col: warning|error: [Rule] msg`).
pub(crate) fn parse_swift_format_output(
    stderr: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    parse_colon_diagnostics(stderr, "swift-format", repo_dir, canon_repo, false)
}

fn parse_colon_diagnostics(
    output: &str,
    tool: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
    trailing_bracket_code: bool,
) -> Vec<StaticDiagnostic> {
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    let mut out = Vec::new();
    for line in output.lines() {
        let (severity, marker) = if line.contains(": error: ") {
            (StaticDiagnosticSeverity::Error, ": error: ")
        } else if line.contains(": warning: ") {
            (StaticDiagnosticSeverity::Warning, ": warning: ")
        } else {
            continue;
        };
        let Some((location, body)) = line.split_once(marker) else {
            continue;
        };
        let loc = split_path_line_col(location);
        if loc.line <= 0 {
            continue;
        }
        let Some(path) = norm.normalize(loc.path) else {
            continue;
        };
        let split = if trailing_bracket_code {
            split_trailing_bracket_code(body)
        } else {
            split_leading_bracket_code(body)
        };
        out.push(StaticDiagnostic {
            tool: tool.to_string(),
            severity,
            path,
            line: loc.line,
            column: loc.column,
            code: split.code.to_string(),
            message: clean_msg(split.message),
        });
    }
    out
}

/// Parses `ruff check --output-format json` output.
pub(crate) fn parse_ruff_json(
    stdout: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct RuffIssue {
        #[serde(default)]
        code: Option<String>,
        message: String,
        filename: String,
        #[serde(default)]
        severity: String,
        location: RuffLoc,
    }
    #[derive(Deserialize)]
    struct RuffLoc {
        row: i32,
        column: i32,
    }

    let Ok(items) = serde_json::from_str::<Vec<RuffIssue>>(stdout.trim()) else {
        return Vec::new();
    };
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    items
        .into_iter()
        .filter_map(|item| {
            let path = norm.normalize(&item.filename)?;
            let severity = match item.severity.as_str() {
                s if s.eq_ignore_ascii_case("error") => StaticDiagnosticSeverity::Error,
                s if s.eq_ignore_ascii_case("info") => StaticDiagnosticSeverity::Info,
                _ => StaticDiagnosticSeverity::Warning,
            };
            Some(StaticDiagnostic {
                tool: "ruff".to_string(),
                severity,
                path,
                line: item.location.row,
                column: item.location.column,
                code: item.code.unwrap_or_default(),
                message: clean_msg(&item.message),
            })
        })
        .collect()
}

/// Parses `shellcheck --format=json1` output.
pub(crate) fn parse_shellcheck_json(
    stdout: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct Report {
        #[serde(default)]
        comments: Vec<Comment>,
    }
    #[derive(Deserialize)]
    struct Comment {
        file: String,
        line: i32,
        column: i32,
        level: String,
        code: i64,
        message: String,
    }

    let Ok(report) = serde_json::from_str::<Report>(stdout.trim()) else {
        return Vec::new();
    };
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    report
        .comments
        .into_iter()
        .filter_map(|c| {
            let path = norm.normalize(&c.file)?;
            let severity = match c.level.as_str() {
                "error" => StaticDiagnosticSeverity::Error,
                "info" | "style" => StaticDiagnosticSeverity::Info,
                _ => StaticDiagnosticSeverity::Warning,
            };
            Some(StaticDiagnostic {
                tool: "shellcheck".to_string(),
                severity,
                path,
                line: c.line,
                column: c.column,
                code: format!("SC{}", c.code),
                message: clean_msg(&c.message),
            })
        })
        .collect()
}

/// Parses `actionlint -format '{{json .}}'` output.
pub(crate) fn parse_actionlint_json(
    stdout: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct Item {
        filepath: String,
        line: i32,
        column: i32,
        message: String,
        #[serde(default)]
        kind: String,
    }

    let Ok(items) = serde_json::from_str::<Vec<Item>>(stdout.trim()) else {
        return Vec::new();
    };
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    items
        .into_iter()
        .filter_map(|item| {
            let path = norm.normalize(&item.filepath)?;
            Some(StaticDiagnostic {
                tool: "actionlint".to_string(),
                severity: StaticDiagnosticSeverity::Warning,
                path,
                line: item.line,
                column: item.column,
                code: item.kind,
                message: clean_msg(&item.message),
            })
        })
        .collect()
}

/// Parses `kubeconform -output json` output.
pub(crate) fn parse_kubeconform_json(
    stdout: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct Report {
        #[serde(default)]
        resources: Vec<Resource>,
    }
    #[derive(Deserialize)]
    struct Resource {
        filename: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        name: String,
        status: String,
        #[serde(default)]
        msg: String,
    }

    let Ok(report) = serde_json::from_str::<Report>(stdout.trim()) else {
        return Vec::new();
    };
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    report
        .resources
        .into_iter()
        .filter(|r| {
            matches!(
                r.status.as_str(),
                s if s.eq_ignore_ascii_case("invalid")
                    || s.eq_ignore_ascii_case("statusinvalid")
                    || s.eq_ignore_ascii_case("error")
                    || s.eq_ignore_ascii_case("statuserror")
            )
        })
        .filter_map(|r| {
            let path = norm.normalize(&r.filename)?;
            let code = if !r.kind.is_empty() && !r.name.is_empty() {
                format!("{}/{}", r.kind, r.name)
            } else {
                r.kind
            };
            Some(StaticDiagnostic {
                tool: "kubeconform".to_string(),
                severity: StaticDiagnosticSeverity::Error,
                path,
                line: 0,
                column: 0,
                code,
                message: clean_msg(&r.msg),
            })
        })
        .collect()
}

/// Parses `hadolint --format json` output.
pub(crate) fn parse_hadolint_json(
    stdout: &str,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
) -> Vec<StaticDiagnostic> {
    #[derive(Deserialize)]
    struct Item {
        file: String,
        line: i32,
        column: i32,
        level: String,
        code: String,
        message: String,
    }

    let Ok(items) = serde_json::from_str::<Vec<Item>>(stdout.trim()) else {
        return Vec::new();
    };
    let mut norm = PathNormalizer::repo_only(repo_dir, canon_repo);
    items
        .into_iter()
        .filter_map(|item| {
            let path = norm.normalize(&item.file)?;
            let severity = match item.level.as_str() {
                "error" => StaticDiagnosticSeverity::Error,
                "info" | "style" => StaticDiagnosticSeverity::Info,
                _ => StaticDiagnosticSeverity::Warning,
            };
            Some(StaticDiagnostic {
                tool: "hadolint".to_string(),
                severity,
                path,
                line: item.line,
                column: item.column,
                code: item.code,
                message: clean_msg(&item.message),
            })
        })
        .collect()
}

fn split_path_line_col(raw: &str) -> ParsedLocation<'_> {
    let Some((prefix, last)) = raw.rsplit_once(':') else {
        return ParsedLocation {
            path: raw,
            line: 0,
            column: 0,
        };
    };
    let Ok(last_num) = last.parse::<i32>() else {
        return ParsedLocation {
            path: raw,
            line: 0,
            column: 0,
        };
    };
    if let Some((path, mid)) = prefix.rsplit_once(':')
        && let Ok(mid_num) = mid.parse::<i32>()
    {
        return ParsedLocation {
            path,
            line: mid_num,
            column: last_num,
        };
    }
    ParsedLocation {
        path: prefix,
        line: last_num,
        column: 0,
    }
}

fn split_trailing_bracket_code(body: &str) -> SplitDiagnosticBody<'_> {
    let trimmed = body.trim();
    if let Some(without_close) = trimmed.strip_suffix(']')
        && let Some((message, code)) = without_close.rsplit_once(" [")
    {
        return SplitDiagnosticBody {
            code: code.trim(),
            message: message.trim(),
        };
    }
    SplitDiagnosticBody {
        code: "",
        message: trimmed,
    }
}

fn split_leading_bracket_code(body: &str) -> SplitDiagnosticBody<'_> {
    let trimmed = body.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((code, message)) = rest.split_once("] ")
    {
        return SplitDiagnosticBody {
            code: code.trim(),
            message: message.trim(),
        };
    }
    SplitDiagnosticBody {
        code: "",
        message: trimmed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_diagnostic_parsers_handle_dot_slash_and_subproject_paths() {
        let root = Path::new("/work/repo");
        let sub = Path::new("/work/repo/services/api");

        let clippy = concat!(
            r#"{"reason":"compiler-message","message":{"level":"error","message":"equal expressions","code":{"code":"clippy::eq_op"},"spans":[{"file_name":"./src/main.rs","line_start":3,"column_start":8,"is_primary":true}]}}"#,
            "\n",
            r#"{"reason":"compiler-message","message":{"level":"error","message":"outside","spans":[{"file_name":"/etc/passwd","line_start":1,"column_start":1,"is_primary":true}]}}"#,
            "\n",
            r#"{"reason":"build-finished","success":false}"#,
        );
        let c = parse_cargo_clippy_json(clippy, sub, root, None);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].path, "services/api/src/main.rs");
        assert_eq!(c[0].severity, StaticDiagnosticSeverity::Error);
        assert_eq!(c[0].code, "clippy::eq_op");

        let golangci = r#"{"Issues":[{"FromLinter":"govet","Text":"bad format","Severity":"","Pos":{"Filename":"./main.go","Line":7,"Column":14}}]}"#;
        let g = parse_golangci_lint_json(golangci, sub, root, None).unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].path, "services/api/main.go");
        assert_eq!(g[0].severity, StaticDiagnosticSeverity::Warning);

        let vet = "noise preamble\n{\"example.com/probe\":{\"printf\":[{\"posn\":\"/work/repo/main.go:7:14\",\"message\":\"bad printf\"}]}}";
        let v = parse_go_vet_json(vet, root, root, None);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].path, "main.go");

        let tsc = "./app.ts(12,5): error TS2322: Type 'string' is not assignable to 'number'.\n";
        let t = parse_tsc_output(tsc, Path::new("/work/repo/web"), root, None);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].path, "web/app.ts");
        assert_eq!(t[0].code, "TS2322");

        let oxlint = r#"{"diagnostics":[{"message":"no debugger","code":"eslint(no-debugger)","severity":"ERROR","filename":"./web/a.js","labels":[{"span":{"line":5,"column":1}}]}]}"#;
        let o = parse_oxlint_json(oxlint, root, None);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].path, "web/a.js");
        assert_eq!(o[0].severity, StaticDiagnosticSeverity::Error);

        let tidy = "./src/ext.c:10:4: warning: unused parameter 'x' [clang-diagnostic-unused-parameter]\n./src/ext.c:10:4: note: ignored\n";
        let ct = parse_clang_tidy_output(tidy, root, None);
        assert_eq!(ct.len(), 1);
        assert_eq!(ct[0].path, "src/ext.c");
        assert_eq!(ct[0].code, "clang-diagnostic-unused-parameter");

        let swift = "./Sources/App.swift:4:1: warning: [Indent] indent by 2 spaces\n";
        let sf = parse_swift_format_output(swift, root, None);
        assert_eq!(sf.len(), 1);
        assert_eq!(sf[0].path, "Sources/App.swift");
        assert_eq!(sf[0].code, "Indent");

        let ruff = r#"[{"code":"F401","message":"unused import","filename":"./a.py","severity":"ERROR","location":{"row":1,"column":8}}]"#;
        let r = parse_ruff_json(ruff, root, None);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].path, "a.py");
        assert_eq!(r[0].severity, StaticDiagnosticSeverity::Error);

        let sc = r#"{"comments":[{"file":"./scripts/a.sh","line":2,"column":6,"level":"warning","code":2154,"message":"unassigned"}]}"#;
        let s = parse_shellcheck_json(sc, root, None);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].path, "scripts/a.sh");
        assert_eq!(s[0].code, "SC2154");

        let al = r#"[{"filepath":"./.github/workflows/ci.yml","line":9,"column":3,"message":"unknown key","kind":"syntax-check"}]"#;
        let a = parse_actionlint_json(al, root, None);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].path, ".github/workflows/ci.yml");

        let kc = r#"{"resources":[{"filename":"./k8s/a.yaml","kind":"Deployment","name":"web","status":"INVALID","msg":"bad field"},{"filename":"./k8s/b.yaml","kind":"Service","name":"web","status":"VALID","msg":""}]}"#;
        let k = parse_kubeconform_json(kc, root, None);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].path, "k8s/a.yaml");
        assert_eq!(k[0].code, "Deployment/web");

        let hl = r#"[{"file":"./Dockerfile","line":1,"column":1,"level":"warning","code":"DL3006","message":"pin tag"}]"#;
        let h = parse_hadolint_json(hl, root, None);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].path, "Dockerfile");

        let mut norm = PathNormalizer::repo_only(root, None);
        assert_eq!(
            norm.normalize("././src\\lib.rs"),
            Some("src/lib.rs".to_string())
        );
        assert_eq!(
            norm.normalize("/work/repo/src/lib.rs"),
            Some("src/lib.rs".to_string())
        );
        assert_eq!(
            norm.normalize("/work/repo/src/lib.rs"),
            Some("src/lib.rs".to_string())
        );
        assert_eq!(norm.cache.len(), 2);
    }

    #[test]
    fn parse_golangci_lint_json_distinguishes_valid_empty_and_mixed_output() {
        let root = Path::new("/work/repo");
        let sub = Path::new("/work/repo/services/api");
        let cases = [
            (
                "valid report with issue",
                r#"{"Issues":[{"FromLinter":"govet","Text":"bad format","Severity":"error","Pos":{"Filename":"./main.go","Line":7,"Column":14}}]}"#,
                Ok(vec![StaticDiagnostic {
                    tool: "golangci-lint".to_string(),
                    severity: StaticDiagnosticSeverity::Error,
                    path: "services/api/main.go".to_string(),
                    line: 7,
                    column: 14,
                    code: "govet".to_string(),
                    message: "bad format".to_string(),
                }]),
            ),
            ("empty stdout", "", Ok(Vec::new())),
            ("whitespace stdout", "   \n\t  ", Ok(Vec::new())),
            (
                "null issues field",
                r#"{"Issues":null,"Report":{}}"#,
                Ok(Vec::new()),
            ),
            (
                "mixed text and json stdout",
                "main.go:7:14: bad format (govet)\n{\"Issues\":[]}\n",
                Err(()),
            ),
        ];
        for (name, input, expected) in cases {
            let actual = parse_golangci_lint_json(input, sub, root, None);
            match expected {
                Ok(diags) => {
                    assert_eq!(actual.unwrap(), diags, "case {name}");
                }
                Err(()) => {
                    assert!(actual.is_err(), "expected parse error for case {name}");
                }
            }
        }
    }
}
