//! Tree-sitter language detection, parsing, and shared AST path utilities.

use std::collections::BTreeSet;

use tree_sitter::{Node, Parser, Tree};

/// Source language supported by tree-sitter parsers in `krakozhia-impact`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceLang {
    Rust,
    Go,
    TypeScript,
    Tsx,
    JavaScript,
    Jsx,
    Python,
    Swift,
    Html,
    Sql,
}

/// Compatibility bucket for matching changed symbol declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SymbolLangGroup {
    Rust,
    Go,
    JsTs,
    Python,
    Swift,
    SqlAny,
}

impl SymbolLangGroup {
    /// Returns true when a symbol from `self` can match code inside `file_lang`.
    pub fn matches_lang(self, file_lang: Option<SourceLang>) -> bool {
        if self == Self::SqlAny {
            return true;
        }
        let Some(lang) = file_lang else {
            return false;
        };
        matches!(
            (self, lang),
            (Self::Rust, SourceLang::Rust)
                | (Self::Go, SourceLang::Go)
                | (
                    Self::JsTs,
                    SourceLang::TypeScript
                        | SourceLang::Tsx
                        | SourceLang::JavaScript
                        | SourceLang::Jsx,
                )
                | (Self::Python, SourceLang::Python)
                | (Self::Swift, SourceLang::Swift)
        )
    }
}

/// Detects the supported tree-sitter language from a file path extension.
pub fn detect_lang(path: &str) -> Option<SourceLang> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".rs") {
        Some(SourceLang::Rust)
    } else if lower.ends_with(".go") {
        Some(SourceLang::Go)
    } else if lower.ends_with(".tsx") {
        Some(SourceLang::Tsx)
    } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
        Some(SourceLang::TypeScript)
    } else if lower.ends_with(".jsx") {
        Some(SourceLang::Jsx)
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
        Some(SourceLang::JavaScript)
    } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
        Some(SourceLang::Python)
    } else if lower.ends_with(".swift") {
        Some(SourceLang::Swift)
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        Some(SourceLang::Html)
    } else if lower.ends_with(".sql") {
        Some(SourceLang::Sql)
    } else {
        None
    }
}

/// Returns true for UI template/component languages eligible for UI literal extraction.
pub fn is_ui_lang(lang: SourceLang) -> bool {
    matches!(lang, SourceLang::Tsx | SourceLang::Jsx | SourceLang::Html)
}

/// Parses `source` with the tree-sitter grammar for `lang`.
pub fn parse_tree(lang: SourceLang, source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    let ts_lang = match lang {
        SourceLang::Rust => tree_sitter_rust::LANGUAGE.into(),
        SourceLang::Go => tree_sitter_go::LANGUAGE.into(),
        SourceLang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        SourceLang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        SourceLang::JavaScript | SourceLang::Jsx => tree_sitter_javascript::LANGUAGE.into(),
        SourceLang::Python => tree_sitter_python::LANGUAGE.into(),
        SourceLang::Swift => tree_sitter_swift::LANGUAGE.into(),
        SourceLang::Html => tree_sitter_html::LANGUAGE.into(),
        SourceLang::Sql => tree_sitter_sequel::LANGUAGE.into(),
    };
    parser.set_language(&ts_lang).ok()?;
    parser.parse(source, None)
}

pub(crate) fn unquote_node_text(node: Node<'_>, src: &[u8]) -> Option<String> {
    let raw = node.utf8_text(src).ok()?.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\''))
            || (raw.starts_with('`') && raw.ends_with('`')))
    {
        let inner = &raw[1..raw.len() - 1];
        if inner.contains("${") {
            return None;
        }
        return Some(inner.to_string());
    }
    None
}

pub(crate) fn node_overlaps_lines(node: Node<'_>, lines: &BTreeSet<usize>) -> bool {
    let start = node.start_position().row + 1;
    let end = node.end_position().row + 1;
    lines.range(start..=end).next().is_some()
}

pub(crate) fn parent_dir(clean_path: &str) -> &str {
    clean_path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

pub(crate) fn join_rel_path(dir: &str, child: &str) -> String {
    if dir.is_empty() {
        child.trim_start_matches('/').to_string()
    } else if child.is_empty() {
        dir.to_string()
    } else {
        format!(
            "{}/{}",
            dir.trim_end_matches('/'),
            child.trim_start_matches('/')
        )
    }
}

pub(crate) fn normalize_joined_path(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}
