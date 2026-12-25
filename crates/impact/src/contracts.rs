//! Route, SQL table, CLI flag, and environment variable contract token extraction.

use std::collections::BTreeSet;

use crate::lang::SourceLang;
use crate::symbols::{extract_sql_symbols_on_lines, is_valid_symbol_name};
use crate::tree::ChangedLines;

const IGNORED_ROUTE_PREFIXES: &[&str] = &[
    "/dev/", "/usr/", "/tmp/", "/etc/", "/var/", "/bin/", "/opt/", "/lib/", "/proc/", "/sys/",
];

const KNOWN_API_ROOTS: &[&str] = &[
    "/api/", "/v1/", "/v2/", "/mcp", "/healthz", "/metrics", "/reviews",
];

const SQL_STOPWORDS: &[&str] = &[
    "the", "a", "an", "this", "that", "it", "our", "your", "its", "each", "all", "any", "some",
    "new", "old", "null", "true", "false", "select", "where", "values", "set",
];

const IGNORED_ENV_VARS: &[&str] = &[
    "UTF_8",
    "HTTP_OK",
    "HTTP_GET",
    "HTTP_POST",
    "HTTP_PUT",
    "HTTP_DELETE",
    "NO_COLOR",
    "CONTENT_TYPE",
    "USER_AGENT",
];

const SQL_CLAUSE_KEYWORDS: &[&str] = &[
    "CREATE", "ALTER", "DROP", "TABLE", "FROM", "INTO", "UPDATE", "JOIN",
];

/// Contract token extracted from changed lines (route, SQL table, CLI flag, or env var).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractToken {
    /// Literal token text matched in untouched files.
    pub text: String,
    /// Category label used for matching boundaries and rendered reasons.
    pub kind: ContractKind,
}

/// Category of contract token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContractKind {
    RoutePath,
    SqlTable,
    CliFlag,
    EnvVar,
}

impl ContractKind {
    /// Returns a concise human label for `IMPACT.md` reasons.
    pub fn label(self) -> &'static str {
        match self {
            Self::RoutePath => "route",
            Self::SqlTable => "sql table",
            Self::CliFlag => "flag",
            Self::EnvVar => "env",
        }
    }
}

/// Extracts route/API paths, SQL table names, CLI flags, and env var names from changed lines.
pub fn extract_contract_tokens(
    lang: Option<SourceLang>,
    before_content: &str,
    after_content: &str,
    changed: &ChangedLines,
) -> Vec<ContractToken> {
    let mut out = BTreeSet::new();
    collect_contract_tokens_side(lang, before_content, &changed.before, &mut out);
    collect_contract_tokens_side(lang, after_content, &changed.after, &mut out);
    out.into_iter().collect()
}

fn collect_contract_tokens_side(
    lang: Option<SourceLang>,
    source: &str,
    lines: &BTreeSet<usize>,
    out: &mut BTreeSet<ContractToken>,
) {
    if source.is_empty() || lines.is_empty() {
        return;
    }
    if lang == Some(SourceLang::Sql) {
        let mut syms = BTreeSet::new();
        extract_sql_symbols_on_lines(source, lines, &mut syms);
        for sym in syms {
            out.insert(ContractToken {
                text: sym.name,
                kind: ContractKind::SqlTable,
            });
        }
    }

    for (idx, line) in source.lines().enumerate() {
        if !lines.contains(&(idx + 1)) {
            continue;
        }
        extract_route_tokens(line, out);
        extract_sql_clause_tables(line, out);
        extract_cli_flags(line, out);
        extract_env_vars(line, out);
    }
}

fn extract_route_tokens(line: &str, out: &mut BTreeSet<ContractToken>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let quote = bytes[i];
        if !matches!(quote, b'"' | b'\'' | b'`') {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != quote {
            if bytes[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        if j < bytes.len()
            && let Some(raw) = line.get(start..j)
            && let Some(route) = normalize_route_literal(raw)
        {
            out.insert(ContractToken {
                text: route,
                kind: ContractKind::RoutePath,
            });
        }
        i = j + 1;
    }
}

fn normalize_route_literal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/')
        || trimmed.starts_with("//")
        || trimmed.len() < 4
        || trimmed.contains(char::is_whitespace)
        || IGNORED_ROUTE_PREFIXES
            .iter()
            .any(|p| trimmed.starts_with(p))
    {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let mut static_segs = Vec::new();
    for seg in without_query.split('/').skip(1) {
        if seg.is_empty() || seg.starts_with('{') || seg.starts_with(':') || seg.starts_with("${") {
            break;
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            break;
        }
        static_segs.push(seg);
    }
    if static_segs.is_empty() {
        return None;
    }
    let normalized = format!("/{}", static_segs.join("/"));
    let is_known_root = KNOWN_API_ROOTS
        .iter()
        .any(|root| normalized == root.trim_end_matches('/') || normalized.starts_with(root));
    (static_segs.len() >= 2 || is_known_root).then_some(normalized)
}

fn extract_sql_clause_tables(line: &str, out: &mut BTreeSet<ContractToken>) {
    let tokens: Vec<&str> = line
        .split(|c: char| {
            !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '"' | '`' | '[' | ']'))
        })
        .filter(|t| !t.is_empty())
        .collect();
    let mut i = 0usize;
    while i < tokens.len() {
        let upper = tokens[i].to_ascii_uppercase();
        if !SQL_CLAUSE_KEYWORDS.contains(&upper.as_str()) {
            i += 1;
            continue;
        }
        let is_ddl = matches!(upper.as_str(), "CREATE" | "ALTER" | "DROP");
        let table_idx = if is_ddl {
            let mut j = i + 1;
            if j < tokens.len() && tokens[j].eq_ignore_ascii_case("TABLE") {
                j += 1;
                if j + 2 < tokens.len()
                    && tokens[j].eq_ignore_ascii_case("IF")
                    && tokens[j + 1].eq_ignore_ascii_case("NOT")
                    && tokens[j + 2].eq_ignore_ascii_case("EXISTS")
                {
                    j += 3;
                } else if j + 1 < tokens.len()
                    && tokens[j].eq_ignore_ascii_case("IF")
                    && tokens[j + 1].eq_ignore_ascii_case("EXISTS")
                {
                    j += 2;
                }
                j
            } else {
                i += 1;
                continue;
            }
        } else if upper == "TABLE" {
            i += 1;
            continue;
        } else {
            i + 1
        };

        if let Some(raw) = tokens.get(table_idx) {
            let clean = raw
                .rsplit('.')
                .next()
                .unwrap_or(raw)
                .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
            let lower = clean.to_ascii_lowercase();
            let valid_table =
                is_valid_symbol_name(clean) && (is_ddl || !SQL_STOPWORDS.contains(&lower.as_str()));
            if valid_table {
                out.insert(ContractToken {
                    text: clean.to_string(),
                    kind: ContractKind::SqlTable,
                });
            }
        }
        i += 1;
    }
}

fn extract_cli_flags(line: &str, out: &mut BTreeSet<ContractToken>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' && bytes[i + 2].is_ascii_lowercase() {
            let prev_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'-' | b'_'));
            if prev_ok {
                let mut j = i + 2;
                while j < bytes.len()
                    && (bytes[j].is_ascii_lowercase()
                        || bytes[j].is_ascii_digit()
                        || bytes[j] == b'-')
                {
                    j += 1;
                }
                if j - (i + 2) >= 3 && !line[i..j].ends_with('-') {
                    out.insert(ContractToken {
                        text: line[i..j].to_string(),
                        kind: ContractKind::CliFlag,
                    });
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

fn extract_env_vars(line: &str, out: &mut BTreeSet<ContractToken>) {
    for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if token.len() < 6 || !token.contains('_') || IGNORED_ENV_VARS.contains(&token) {
            continue;
        }
        let bytes = token.as_bytes();
        if !bytes[0].is_ascii_uppercase() {
            continue;
        }
        if bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            && bytes.iter().filter(|b| b.is_ascii_uppercase()).count() >= 4
        {
            out.insert(ContractToken {
                text: token.to_string(),
                kind: ContractKind::EnvVar,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_contract_tokens_finds_routes_sql_flags_and_env_vars() {
        let src = "\
const endpoint = '/api/v1/orders/{id}';
const sql = 'ALTER TABLE billing_invoices ADD COLUMN total INT';
const flag = '--dry-run-mode';
const envKey = 'BILLING_WEBHOOK_URL';
";
        let mut changed = ChangedLines::default();
        changed.after.extend(1..=4);
        let tokens = extract_contract_tokens(Some(SourceLang::TypeScript), "", src, &changed);
        for want in [
            ContractToken {
                text: "/api/v1/orders".to_string(),
                kind: ContractKind::RoutePath,
            },
            ContractToken {
                text: "billing_invoices".to_string(),
                kind: ContractKind::SqlTable,
            },
            ContractToken {
                text: "--dry-run-mode".to_string(),
                kind: ContractKind::CliFlag,
            },
            ContractToken {
                text: "BILLING_WEBHOOK_URL".to_string(),
                kind: ContractKind::EnvVar,
            },
        ] {
            assert!(tokens.contains(&want), "missing {want:?} in {tokens:?}");
        }
    }
}
